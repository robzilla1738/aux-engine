//! Tier 2 integer lowering, differentially checked against Tier 0.
//!
//! The guarded region plans `int32` add, subtract, multiply, division,
//! remainder, comparisons, and forward conditional branches (if-converted into
//! selects). Every case is evaluated twice on the same source: once in the
//! Tier 0 interpreter, once through [`ae_js_vm::Realm::eval_tier1`] with the
//! region installed. The completions must be identical, including `type_of`,
//! or the case is a divergence.
//!
//! To keep the sweep practical, one evaluation carries a whole batch of pairs:
//! the source calls the shape's function once per pair and concatenates every
//! result into the completion string. The string comparison merges signed
//! zeros, so dedicated cases also check zero signs via reciprocals.
//! A mismatch re-evaluates that batch one pair at a time to name the divergence.
//!
//! Three outcomes are counted separately:
//!
//! * **emitted** — a call completed in the compiled region;
//! * **bailout** — the leaf was published but an `int32` guard rejected the
//!   call's value at runtime;
//! * **unsupported** — planning refused the region with a typed
//!   [`UnsupportedReason`] (a *named* deopt, never an approximation).
//!
//! The sweep covers 10,000+ randomized `int32` pairs plus an edge matrix of
//! `int32` boundaries, `-0`, `NaN`, `Infinity`, and integers just outside the
//! guard domain. Divergence must be zero.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use ae_jit::{Tier1Path, Tier1Run, UnsupportedReason};
use ae_js_vm::jit::{BailoutReason, Tier1Options};
use ae_js_vm::{EvalOutcome, Realm};

type Test = Result<(), Box<dyn std::error::Error>>;

/// Deterministic `SplitMix64`: the sweep must reproduce case for case.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn int32(&mut self) -> i32 {
        // Every 32-bit pattern, including i32::MIN and i32::MAX.
        let bits = u32::try_from(self.next() & u64::from(u32::MAX)).unwrap_or(0);
        i32::from_ne_bytes(bits.to_ne_bytes())
    }
}

/// One source shape the sweep feeds value pairs to.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Shape {
    Add,
    Sub,
    Mul,
    AddChain,
    SubMul,
    CompareAdd,
    CompareReturn,
    MulAdd,
    MulConstAdd,
    BranchScript,
    BranchFunction,
    EarlyReturn,
    Div,
    DivNegOne,
    Rem,
}

impl Shape {
    const ALL: [Self; 15] = [
        Self::Add,
        Self::Sub,
        Self::Mul,
        Self::AddChain,
        Self::SubMul,
        Self::CompareAdd,
        Self::CompareReturn,
        Self::MulAdd,
        Self::MulConstAdd,
        Self::BranchScript,
        Self::BranchFunction,
        Self::EarlyReturn,
        Self::Div,
        Self::DivNegOne,
        Self::Rem,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Sub => "sub",
            Self::Mul => "mul",
            Self::AddChain => "add-chain",
            Self::SubMul => "sub-mul",
            Self::CompareAdd => "compare-add",
            Self::CompareReturn => "compare-return",
            Self::MulAdd => "mul-add",
            Self::MulConstAdd => "mul-const-add",
            Self::BranchScript => "branch-script",
            Self::BranchFunction => "branch-function",
            Self::EarlyReturn => "early-return",
            Self::Div => "div",
            Self::DivNegOne => "div-neg-one",
            Self::Rem => "rem",
        }
    }

    /// `function f(a, b) { BODY }`. The script shape's body is the script's
    /// trailing expression instead; its region targets the entry function.
    const fn body(self) -> &'static str {
        match self {
            Self::Add => "return a + b",
            Self::Sub => "return a - b",
            Self::Mul => "return a * b",
            Self::AddChain => "return a + b + 1",
            Self::SubMul => "return (a - b) * 3",
            Self::CompareAdd => "return (a < b) + 1",
            Self::CompareReturn => "return a < b",
            Self::MulAdd => "return a * b + 1",
            Self::MulConstAdd => "return a * 1000000007 + 1",
            Self::BranchScript | Self::BranchFunction => "return a < b ? 11 : 22",
            Self::EarlyReturn => "if (a < b) { return 1 } return 2",
            Self::Div => "return a / b",
            Self::DivNegOne => "return a / -1",
            Self::Rem => "return a % b",
        }
    }

    /// The region's function index in the evaluated source.
    const fn function(self) -> u32 {
        match self {
            Self::BranchScript => 0,
            _ => 1,
        }
    }

    /// The shape is a script whose region is the entry function, so it cannot
    /// batch calls: each pair needs its own evaluation.
    const fn is_script(self) -> bool {
        matches!(self, Self::BranchScript)
    }
}

fn batch_source(shape: Shape, pairs: &[(String, String)]) -> String {
    let mut source = format!("function f(a, b) {{ {} }}\n", shape.body());
    source.push_str("\"\"");
    for (left, right) in pairs {
        let _ = write!(source, " + \"|\" + f({left}, {right})");
    }
    source
}

fn single_source(shape: Shape, left: &str, right: &str) -> String {
    if shape.is_script() {
        format!("var a = {left}; var b = {right}; a < b ? 11 : 22")
    } else {
        format!("function f(a, b) {{ {} }} f({left}, {right})", shape.body())
    }
}

#[derive(Default)]
struct Report {
    cases: u32,
    emitted: u32,
    bailout: u32,
    unsupported: u32,
    reasons: BTreeMap<String, u32>,
    divergences: Vec<String>,
    plan: Option<String>,
}

fn record_divergence(
    report: &mut Report,
    source: &str,
    expected: &EvalOutcome,
    actual: &EvalOutcome,
) {
    if report.divergences.len() >= 5 {
        return;
    }
    report.divergences.push(format!(
        "{source} => tier0 {}/{} compiled {}/{}",
        expected.value, expected.type_of, actual.value, actual.type_of
    ));
}

struct Harness {
    tier0: Realm,
    tier1: Realm,
    evaluations: u32,
}

/// Recreate the realms periodically: every evaluation links a new program and
/// leaves globals behind, and an unbounded realm makes the sweep quadratic.
const REALM_EPOCH: u32 = 192;

impl Harness {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        Ok(Self {
            tier0: Realm::new()?,
            tier1: Realm::new()?,
            evaluations: 0,
        })
    }

    fn maybe_recycle(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if self.evaluations >= REALM_EPOCH {
            self.tier0 = Realm::new()?;
            self.tier1 = Realm::new()?;
            self.evaluations = 0;
        }
        self.evaluations += 1;
        Ok(())
    }

    fn plan_summary(plan: &ae_js_vm::jit::Tier1Region) -> Option<String> {
        if plan.guards.is_empty() {
            return None;
        }
        Some(format!(
            "start={} return={} args={} guards={}",
            plan.start_pc,
            plan.return_pc,
            plan.args,
            plan.guards.len()
        ))
    }

    /// Runs one batch of calls. Returns `true` when the completions matched.
    fn batch(
        &mut self,
        shape: Shape,
        pairs: &[(String, String)],
        report: &mut Report,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        self.maybe_recycle()?;
        let source = batch_source(shape, pairs);
        let expected = self.tier0.eval(&source)?;
        let matched = match ae_jit::tier1_function(&source, shape.function())? {
            Ok(program) => {
                let plan = program.plan().clone();
                if report.plan.is_none() {
                    report.plan = Self::plan_summary(&plan);
                }
                let execution = self.tier1.eval_tier1(
                    &source,
                    &plan,
                    Box::new(program),
                    Tier1Options::default(),
                )?;
                report.emitted += execution.completed;
                report.bailout += u32::try_from(execution.bailouts.len())?;
                execution.outcome == expected
            }
            Err(reason) => {
                let outcome = self.tier1.eval(&source)?;
                report.unsupported += u32::try_from(pairs.len())?;
                *report.reasons.entry(reason.to_string()).or_default() += 1;
                outcome == expected
            }
        };
        report.cases += u32::try_from(pairs.len())?;
        if !matched {
            bisect(shape, pairs, report)?;
        }
        Ok(matched)
    }

    /// Runs exactly one pair, so its guard outcome is not masked by a previous
    /// bailout disabling the site for the rest of a batch.
    fn single(
        &mut self,
        shape: Shape,
        left: &str,
        right: &str,
        report: &mut Report,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        self.maybe_recycle()?;
        let source = single_source(shape, left, right);
        let expected = self.tier0.eval(&source)?;
        let actual = match ae_jit::tier1_function(&source, shape.function())? {
            Ok(program) => {
                let plan = program.plan().clone();
                if report.plan.is_none() {
                    report.plan = Self::plan_summary(&plan);
                }
                let execution = self.tier1.eval_tier1(
                    &source,
                    &plan,
                    Box::new(program),
                    Tier1Options::default(),
                )?;
                report.emitted += execution.completed;
                report.bailout += u32::try_from(execution.bailouts.len())?;
                execution.outcome
            }
            Err(reason) => {
                report.unsupported += 1;
                *report.reasons.entry(reason.to_string()).or_default() += 1;
                self.tier1.eval(&source)?
            }
        };
        report.cases += 1;
        let matched = actual == expected;
        if !matched {
            record_divergence(report, &source, &expected, &actual);
        }
        Ok(matched)
    }
}

/// Names the first divergent pairs of a failed batch.
fn bisect(shape: Shape, pairs: &[(String, String)], report: &mut Report) -> Test {
    let mut tier0 = Realm::new()?;
    let mut tier1 = Realm::new()?;
    for (left, right) in pairs {
        let source = single_source(shape, left, right);
        let expected = tier0.eval(&source)?;
        let actual = match ae_jit::tier1_function(&source, shape.function())? {
            Ok(program) => {
                let plan = program.plan().clone();
                tier1
                    .eval_tier1(&source, &plan, Box::new(program), Tier1Options::default())?
                    .outcome
            }
            Err(_) => tier1.eval(&source)?,
        };
        if actual != expected {
            record_divergence(report, &source, &expected, &actual);
        }
    }
    Ok(())
}

/// The fixed edge matrix: `int32` boundaries, signed zero, non-numbers, and
/// integers the guard rejects.
const EDGE: [&str; 24] = [
    "0",
    "-0",
    "1",
    "-1",
    "2",
    "-2",
    "255",
    "256",
    "65535",
    "65536",
    "2147483647",
    "-2147483648",
    "2147483648",
    "-2147483649",
    "4294967295",
    "-4294967296",
    "9007199254740991",
    "-9007199254740992",
    "1.5",
    "-1.5",
    "0/0",
    "1/0",
    "-1/0",
    "3037000500",
];

const BATCH: usize = 100;

/// Every shape can execute arbitrary int32 pairs in native code.
const RANDOM_PAIRS: usize = 900;

#[test]
#[allow(clippy::print_stdout)]
fn randomized_sweep_matches_tier0() -> Test {
    let mut harness = Harness::new()?;
    let mut rng = Rng(0x5EED_0000_0000_0001);
    let mut reports: BTreeMap<&'static str, Report> = BTreeMap::new();

    for shape in Shape::ALL {
        let report = reports.entry(shape.name()).or_default();
        // Randomized int32 pairs: `i32::MIN` and `i32::MAX` occur naturally.
        let mut remaining = RANDOM_PAIRS;
        while remaining > 0 {
            if shape.is_script() {
                // A script region runs once per evaluation, so batch nothing.
                let left = rng.int32().to_string();
                let right = rng.int32().to_string();
                harness.single(shape, &left, &right, report)?;
                remaining -= 1;
                continue;
            }
            let count = remaining.min(BATCH);
            remaining -= count;
            let pairs: Vec<(String, String)> = (0..count)
                .map(|_| (rng.int32().to_string(), rng.int32().to_string()))
                .collect();
            harness.batch(shape, &pairs, report)?;
        }
        // The edge matrix runs every ordered pair on its own, so an `int32`
        // pair after a rejected one still gets its own region entry.
        for left in EDGE {
            for right in EDGE {
                harness.single(shape, left, right, report)?;
            }
        }
    }

    let mut total = 0_u32;
    let mut emitted = 0_u32;
    let mut bailout = 0_u32;
    let mut unsupported = 0_u32;
    let mut divergences = 0_usize;
    for (name, report) in &reports {
        total += report.cases;
        emitted += report.emitted;
        bailout += report.bailout;
        unsupported += report.unsupported;
        divergences += report.divergences.len();
        println!(
            "shape {name:<16} cases={:<6} emitted={:<6} bailout={:<5} plan={:?} reasons={:?}",
            report.cases, report.emitted, report.bailout, report.plan, report.reasons
        );
        for divergence in &report.divergences {
            println!("  DIVERGENCE {divergence}");
        }
    }
    println!(
        "SWEEP cases={total} emitted={emitted} bailout={bailout} unsupported={unsupported} divergences={divergences}"
    );

    assert!(
        total >= 10_000,
        "the sweep must cover 10,000 cases: {total}"
    );
    assert_eq!(divergences, 0, "Tier 2 diverged from Tier 0");
    for shape in Shape::ALL {
        let report = reports
            .get(shape.name())
            .ok_or_else(|| format!("missing report for {}", shape.name()))?;
        // All random pairs are exact int32s. Of the 24 edge spellings,
        // eleven pass the int32 guard on each side (negative zero fails).
        let in_range = u32::try_from(RANDOM_PAIRS)? + 11 * 11;
        assert!(
            report.emitted >= in_range,
            "{} emitted only {} of {} cases, reasons {:?}",
            shape.name(),
            report.emitted,
            report.cases,
            report.reasons
        );
        assert!(
            report.reasons.is_empty(),
            "{}: {:?}",
            shape.name(),
            report.reasons
        );
        if shape == Shape::Rem {
            // Remainder consumes both operands so exactly this set must pass.
            assert_eq!(report.emitted, in_range);
            assert_eq!(report.bailout, report.cases - in_range);
        }
    }
    Ok(())
}

fn tier0(source: &str) -> Result<EvalOutcome, Box<dyn std::error::Error>> {
    Ok(Realm::new()?.eval(source)?)
}

fn run_function(source: &str, function: u32) -> Result<Tier1Run, Box<dyn std::error::Error>> {
    Ok(ae_jit::run_function(
        source,
        function,
        Tier1Options::default(),
    )?)
}

#[test]
fn comparison_and_branch_lower_to_one_region() -> Test {
    let source = "var a = 1; var b = 2; a < b ? 100 : 200";
    let program = ae_jit::tier1(source)?.map_err(|reason| reason.to_string())?;
    let plan = program.plan();
    assert_eq!(plan.start_pc, 12);
    assert_eq!(plan.return_pc, 21);
    assert_eq!(plan.args, 2);
    assert_eq!(plan.guards.len(), 2);
    assert!(plan.guards.iter().all(|site| site.pc == 12));
    assert_eq!(
        plan.guards
            .iter()
            .filter(|site| !site.slots.is_empty())
            .count(),
        0
    );
    assert_eq!(plan.stores, Vec::new());

    for (a, b, expected) in [(1, 2, "100"), (2, 1, "200"), (0, 0, "200"), (3, 3, "200")] {
        let source = format!("var a = {a}; var b = {b}; a < b ? 100 : 200");
        let run = ae_jit::run(&source, Tier1Options::default())?;
        assert_eq!(run.path, Tier1Path::Compiled, "{source} {run:?}");
        assert_eq!(run.outcome.value, expected, "{source}");
        assert_eq!(run.outcome.type_of, "number");
        assert_eq!(run.outcome, tier0(&source)?);
    }
    Ok(())
}

#[test]
fn early_return_diamond_lowers() -> Test {
    for (a, b, expected) in [(5, 2, "2"), (1, 2, "1")] {
        let source =
            format!("function f(a, b) {{ if (a < b) {{ return 1 }} return 2 }} f({a}, {b})");
        let run = run_function(&source, 1)?;
        assert_eq!(run.path, Tier1Path::Compiled, "{source} {run:?}");
        assert_eq!(run.completed, 1, "{source} {run:?}");
        assert_eq!(run.outcome.value, expected, "{source}");
        assert_eq!(run.outcome, tier0(&source)?);
    }
    Ok(())
}

#[test]
fn nested_constant_diamonds_lower() -> Test {
    let source = "function f() { return (1 < 2 ? (3 < 4 ? 5 : 6) : 7) + 8 } f()";
    let run = run_function(source, 1)?;
    assert_eq!(run.path, Tier1Path::Compiled, "{run:?}");
    assert_eq!(run.outcome.value, "13");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn comparison_as_a_number_is_not_a_boolean() -> Test {
    // `(a < b) + 1`: the comparison is consumed by `ToNumber`, so the region
    // returns the number 2 or 1, exactly like Tier 0.
    let source = "function f(a, b) { return (a < b) + 1 } f(1, 2)";
    let run = run_function(source, 1)?;
    assert_eq!(run.path, Tier1Path::Compiled, "{run:?}");
    assert_eq!(run.outcome.value, "2");
    assert_eq!(run.outcome.type_of, "number");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn float_arms_in_a_branch_lower() -> Test {
    // Both arms are binary64 bit patterns; the select is bitwise and the leaf
    // result is a Float, not a widened integer.
    let source = "function f(a, b) { return a < b ? 1.5 : 2.5 } f(1, 2)";
    let program = ae_jit::tier1_function(source, 1)?.map_err(|reason| reason.to_string())?;
    assert_eq!(
        program.plan().result,
        ae_js_vm::jit::LeafResult::Float,
        "{:?}",
        program.plan()
    );
    for (a, b, expected) in [(1, 2, "1.5"), (2, 1, "2.5"), (3, 3, "2.5")] {
        let source = format!("function f(a, b) {{ return a < b ? 1.5 : 2.5 }} f({a}, {b})");
        let run = run_function(&source, 1)?;
        assert_eq!(run.path, Tier1Path::Compiled, "{source} {run:?}");
        assert_eq!(run.outcome.value, expected, "{source}");
        assert_eq!(run.outcome, tier0(&source)?, "{source}");
    }
    Ok(())
}

#[test]
fn predicates_return_booleans_across_numeric_and_branch_paths() -> Test {
    for body in [
        "return a < b",
        "return a >= b",
        "return !(a === b)",
        "return !a",
        "return !!b",
        "return (a < b) === true",
        "return (a === b) === 1",
        "return a < b ? true : false",
        "if (a < b) return false; return a !== b",
        "return !(0 / 0)",
        "return !(-0)",
    ] {
        for pair in ["-2147483648,2147483647", "0,0", "1,-1"] {
            let source = format!("function f(a,b) {{ {body} }} f({pair})");
            let program =
                ae_jit::tier1_function(&source, 1)?.map_err(|reason| reason.to_string())?;
            assert_eq!(
                program.plan().result,
                ae_js_vm::jit::LeafResult::Boolean,
                "{source}"
            );
            let run = program.eval_in(&mut Realm::new()?, &source, Tier1Options::default())?;
            assert_eq!(run.completed, 1, "{source} {run:?}");
            assert_eq!(run.outcome.type_of, "boolean", "{source}");
            assert_eq!(run.outcome, tier0(&source)?, "{source}");
        }
    }
    Ok(())
}

#[test]
fn conditional_binding_guard_never_invokes_an_unselected_getter() -> Test {
    for (input, expected) in [(0, "false:0"), (1, "true:1")] {
        let source = format!(
            "var reads=0;
             Object.defineProperty(globalThis,'flag',{{get(){{reads++; return 7}}}});
             function test(n){{return n > 0 ? flag > 0 : false}}
             test({input}) + ':' + reads"
        );
        let program = ae_jit::tier1_function(&source, 1)?.map_err(|reason| reason.to_string())?;
        let entry = program.plan().start_pc;
        let run = program.eval_in(&mut Realm::new()?, &source, Tier1Options::default())?;
        assert_eq!(run.completed, 0, "{run:?}");
        assert_eq!(run.bailouts.len(), 1, "{run:?}");
        assert_eq!(run.bailouts[0].pc, entry);
        assert_eq!(run.outcome.value, expected);
        assert_eq!(run.outcome, tier0(&source)?);
    }
    Ok(())
}

#[test]
fn predicate_live_out_reaches_a_method_argument() -> Test {
    let source = "var check = {accept: x => x === true}; check.accept(2 < 3)";
    let run = ae_jit::run(source, Tier1Options::default())?;
    assert_eq!(run.completed, 1, "{run:?}");
    assert_eq!(run.outcome.value, "true");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn boolean_snapshot_survives_guard_replay() -> Test {
    // `a` is read through a `GetName`, so the region starts at the binding
    // read itself: its guard rejects the boolean binding before the leaf,
    // and Tier 0 resumes at that `pc` performing the real lookup once.
    // (Boolean provenance inside a later guard's safepoint slots is
    // covered at the planner level in `region::tests`.)
    let source = "var a = true; a === true";
    let program = ae_jit::tier1(source)?.map_err(|reason| reason.to_string())?;
    let plan = program.plan();
    let guard = plan.guards.first().ok_or("missing guarded input")?;
    assert_eq!(
        guard.guard,
        ae_js_vm::jit::Guard::Int32 {
            source: ae_js_vm::jit::ValueSource::Name(0),
            arg: 0,
        }
    );
    assert_eq!(guard.pc, plan.start_pc);
    let pc = guard.pc;
    let run = program.eval_in(&mut Realm::new()?, source, Tier1Options::default())?;
    assert_eq!(run.completed, 0, "{run:?}");
    assert_eq!(run.bailouts.len(), 1, "{run:?}");
    assert_eq!(run.bailouts[0].pc, pc);
    assert_eq!(
        run.bailouts[0].reason,
        BailoutReason::NameNotInt32 {
            name: "a".to_owned()
        }
    );
    assert_eq!(run.outcome.value, "true");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn division_lowers_as_ieee754() -> Test {
    let cases = [
        ("function f(a, b) { return a / b } f(7, 2)", "3.5"),
        ("function f(a, b) { return a / b } f(-7, 2)", "-3.5"),
        ("function f(a, b) { return a / b } f(1, 0)", "Infinity"),
        ("function f(a, b) { return a / b } f(-1, 0)", "-Infinity"),
        ("function f(a, b) { return a / b } f(0, 0)", "NaN"),
    ];
    for (source, expected) in cases {
        let run = run_function(source, 1)?;
        assert_eq!(run.path, Tier1Path::Compiled, "{source} {run:?}");
        assert_eq!(run.outcome.value, expected, "{source}");
        assert_eq!(run.outcome, tier0(source)?, "{source}");
    }
    Ok(())
}

#[test]
fn division_by_one_and_minus_one_lower_exactly() -> Test {
    let cases = [
        (
            "function f(a, b) { return a / 1 } f(-2147483648, 7)",
            "-2147483648",
        ),
        // `i32::MIN / -1` is 2^31, exactly representable as a double.
        (
            "function f(a, b) { return a / -1 } f(-2147483648, 7)",
            "2147483648",
        ),
        ("function f(a, b) { return a / -1 } f(7, 7)", "-7"),
        ("function f(a, b) { return a / -1 } f(0, 7)", "0"),
    ];
    for (source, expected) in cases {
        let run = run_function(source, 1)?;
        assert_eq!(run.path, Tier1Path::Compiled, "{source} {run:?}");
        assert_eq!(run.outcome.value, expected, "{source}");
        assert_eq!(run.outcome.type_of, "number", "{source}");
        assert_eq!(run.outcome, tier0(source)?, "{source}");
    }
    Ok(())
}

#[test]
fn int32_remainder_preserves_signs_and_zero_divisors() -> Test {
    // A reciprocal distinguishes +0 from -0 even after JS stringification.
    for (body, call, expected) in [
        ("a % b", "7, -2", "1"),
        ("a % b", "-7, 2", "-1"),
        ("a % b", "-7, -2", "-1"),
        ("a % b", "-2147483648, 2147483647", "-1"),
        ("a % b", "2147483647, -2147483648", "2147483647"),
        ("a % b", "1, 0", "NaN"),
        ("a % b", "-1, 0", "NaN"),
        ("a % b", "0, 0", "NaN"),
        ("a % 0", "42, 0", "NaN"),
        ("1 / (a % b)", "-2147483648, -1", "-Infinity"),
        ("1 / (a % b)", "-2147483648, -2147483648", "-Infinity"),
        ("1 / (a % b)", "-4, -2", "-Infinity"),
        ("1 / (a % 1)", "-4, 2", "-Infinity"),
        ("1 / (a % b)", "0, -2", "Infinity"),
        ("1 / (a % b)", "4, -2", "Infinity"),
    ] {
        let source = format!("function f(a, b) {{ return {body} }} f({call})");
        let run = run_function(&source, 1)?;
        assert_eq!(run.path, Tier1Path::Compiled, "{source}: {run:?}");
        assert_eq!(run.completed, 1, "{source}");
        assert_eq!(run.bailouts, [], "{source}");
        assert_eq!(run.outcome.value, expected, "{source}");
        assert_eq!(run.outcome, tier0(&source)?, "{source}");

        // Peak optimization runs after lowering. It must keep the dividend
        // sign and the NaN path even for a constant divisor.
        let peak =
            ae_jit::tier3::tier3_function(&source, 1)?.map_err(|reason| reason.to_string())?;
        let compiled = peak.eval_in(&mut Realm::new()?, &source, Tier1Options::default())?;
        assert_eq!(compiled.completed, 1, "{source}");
        assert_eq!(compiled.outcome, run.outcome, "{source}");
    }
    Ok(())
}

#[test]
fn remainder_replays_non_int32_operands_and_refuses_inexact_expansions() -> Test {
    for operand in [
        "-0",
        "1.5",
        "2147483648",
        "-2147483649",
        "1/0",
        "0/0",
        "5e-324",
    ] {
        for (left, right) in [(operand, "3"), ("-7", operand)] {
            let source = single_source(Shape::Rem, left, right);
            let run = run_function(&source, 1)?;
            assert_eq!(run.path, Tier1Path::Interpreted, "{source}: {run:?}");
            assert_eq!(run.unsupported, None, "{source}");
            assert_eq!(run.bailouts.len(), 1, "{source}");
            // Params are environment bindings: the non-int32 operand is
            // rejected by its `GetName` guard, replayed by Tier 0.
            assert!(
                matches!(run.bailouts[0].reason, BailoutReason::NameNotInt32 { .. }),
                "{source}: {run:?}"
            );
            assert_eq!(run.outcome, tier0(&source)?, "{source}");
        }
    }
    for source in [
        "function f(a) { return a % 2.5 } f(7)",
        "function f(a) { return a % 1e308 } f(7)",
    ] {
        let run = run_function(source, 1)?;
        assert!(
            matches!(
                run.unsupported,
                Some(UnsupportedReason::InexactRemainder { .. })
            ),
            "{source}: {run:?}"
        );
        assert_eq!(run.path, Tier1Path::Interpreted, "{source}");
        assert_eq!(run.bailouts, [], "{source}");
        assert_eq!(run.outcome, tier0(source)?, "{source}");
    }
    Ok(())
}

#[test]
fn negative_zero_argument_replays_the_region_start() -> Test {
    // `-0` is not an `int32`. The binding guard on `a` fails at the read;
    // resuming there lets Tier 0 recompute `a / -1` exactly instead of
    // producing NaN from a lost constant.
    let source = "function f(a, b) { return a / -1 } f(-0, 0)";
    let run = run_function(source, 1)?;
    assert_eq!(run.path, Tier1Path::Interpreted, "{run:?}");
    assert_eq!(run.bailouts.len(), 1, "{run:?}");
    assert_eq!(run.bailouts[0].pc, 10, "{run:?}");
    assert_eq!(
        run.bailouts[0].reason,
        BailoutReason::NameNotInt32 {
            name: "a".to_owned()
        }
    );
    assert_eq!(run.outcome.value, "0");
    assert_eq!(run.outcome, tier0(source)?);

    for left in ["-0", "2147483648", "1.5", "0/0"] {
        for operator in ["/ 1", "/ -1"] {
            let source = format!("function f(a, b) {{ return a {operator} }} f({left}, 0)");
            let run = run_function(&source, 1)?;
            assert_eq!(run.path, Tier1Path::Interpreted, "{source} {run:?}");
            assert_eq!(run.outcome, tier0(&source)?, "{source}");
        }
    }
    Ok(())
}

#[test]
fn multiply_chain_compiles_as_binary64() -> Test {
    // Two arbitrary int32 operands can sign a zero product, so the product is
    // lowered in binary64; the chain is exact and completes.
    let cases = [
        "function f(a, b) { return a * b + 1 } f(892535548, -906066512)",
        "function f(a, b) { return a * b + 1 } f(2147483647, 2147483647)",
        "function f(a, b) { return a * b } f(-2147483648, 3)",
        "function f(a, b) { return a * 3 + 1 } f(2147483647, 0)",
    ];
    for source in cases {
        let run = run_function(source, 1)?;
        assert_eq!(run.path, Tier1Path::Compiled, "{source} {run:?}");
        assert_eq!(run.outcome, tier0(source)?, "{source}");
    }

    // A wide live-in product is a guard bailout, and Tier 0 finishes the add.
    let source = "function f(a, b) { return a * 3 + b } f(2147483647, -2147483648)";
    let run = run_function(source, 1)?;
    assert_eq!(run.path, Tier1Path::Interpreted, "{run:?}");
    assert_eq!(run.bailouts.len(), 1, "{run:?}");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn constant_multiplier_chain_does_not_double_round() -> Test {
    // `round(a * C) + 1` is not `round(a * C + 1)` when the product exceeds
    // 2^53. The integer chain is refused; the planner starts at the add (or
    // falls back to binary64), and every completion matches Tier 0.
    let cases = [1_599_479_168_i64, -44_754_563, -1_838_104_192];
    for a in cases {
        let source = format!("function f(a) {{ return a * 1000000007 + 1 }} f({a})");
        let run = run_function(&source, 1)?;
        assert_eq!(run.outcome, tier0(&source)?, "{source}");
    }
    Ok(())
}

#[test]
fn runtime_shift_is_a_named_range_deopt() -> Test {
    // No later start can guard the shift's runtime operands, so the planner
    // refuses the region with the range reason rather than wrapping.
    let source = "var a = 1; var b = 2; a << b";
    let Err(reason) = ae_jit::tier1(source)? else {
        return Err("a runtime shift must not be planned".into());
    };
    assert!(
        matches!(reason, UnsupportedReason::IntegerRange { .. }),
        "{reason:?}"
    );
    let run = ae_jit::run(source, Tier1Options::default())?;
    assert_eq!(run.path, Tier1Path::Interpreted);
    assert_eq!(run.outcome.value, "4");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn branch_guard_failure_replays_the_region_start() -> Test {
    // `a = 1.5` fails the entry-anchored register guard, so Tier 0 replays the
    // compare and the branch from the region's first instruction.
    let source = "var a = 1.5; var b = 2; a < b ? 100 : 200";
    let run = ae_jit::run(source, Tier1Options::default())?;
    assert_eq!(run.path, Tier1Path::Interpreted, "{run:?}");
    assert_eq!(run.bailouts.len(), 1, "{run:?}");
    assert_eq!(run.bailouts[0].pc, 12, "{run:?}");
    assert_eq!(run.outcome.value, "100");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn branch_polarity_is_data_dependent() -> Test {
    // Both diamond arms execute under the same plan; the counts prove it.
    let mut tier1 = Realm::new()?;
    for (a, b, expected) in [(1, 2, "11"), (2, 1, "22"), (7, 7, "22")] {
        let source = format!("var a = {a}; var b = {b}; a < b ? 11 : 22");
        let program = ae_jit::tier1(&source)?.map_err(|reason| reason.to_string())?;
        let plan = program.plan().clone();
        let execution =
            tier1.eval_tier1(&source, &plan, Box::new(program), Tier1Options::default())?;
        assert_eq!(execution.completed, 1, "{source}");
        assert_eq!(execution.outcome.value, expected, "{source}");
    }
    Ok(())
}
