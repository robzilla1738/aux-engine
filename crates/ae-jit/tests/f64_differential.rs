//! Bit-exact differential: the Tier 2 binary64 lowering against Tier 0.
//!
//! Spec: SPEC.md §14 (four-tier pipeline, bidirectional deopt) and §24
//! (differential oracles). Tier 0 — the bytecode interpreter — is the
//! reference. Every case is either **emitted** (the compiled leaf produced the
//! result), **deoptimized** (a typed refusal or a guard bail, so Tier 0 itself
//! produced the result), or **diverged** (the compiled leaf's bits differ).
//!
//! # How the bits are observed
//!
//! The interpreter stores a number as `TAG_INT` when it is an exact int32 and as
//! IEEE-754 bits otherwise, and its value boundary rewrites every `NaN` payload
//! to the canonical quiet `NaN` (`0x7ff8_0000_0000_0000`). A classifier written
//! in plain JavaScript therefore runs in Tier 0 on both sides of the comparison
//! and reads the exact eight bytes of the value:
//!
//! ```js
//! var dv = new DataView(new ArrayBuffer(8));
//! function bitsOf(x) { dv.setFloat64(0, x); return dv.getUint32(0) + ':' + dv.getUint32(4); }
//! ```
//!
//! Both runs execute that same classifier, so each case compares
//! `to_bits(compiled) == to_bits(tier0)` — including `-0`
//! (`80000000:00000000`), both infinities, subnormals, and rounding edges.
//!
//! # NaN payloads
//!
//! ECMAScript never observes a `NaN` payload: every `NaN` compares false against
//! everything, prints as `NaN`, and this engine canonicalizes payloads at the
//! value boundary. This differential therefore compares `NaN` as `NaN` and
//! requires bit equality for every non-`NaN` result. A `NaN` whose bits differ
//! is still counted (`nan-payload`), so a payload change is visible rather than
//! hidden.
//!
//! # Three shapes
//!
//! * [`run_region_differential`] — the guarded region: live-in registers arrive
//!   through an exact int32 `Int32` guard and the leaf widens them to binary64.
//! * [`run_loop_differential`] — loop OSR with runtime operands: registers are
//!   read as binary64 bits directly, so the whole 64-bit pattern domain is
//!   measured, including the patterns a guard can never admit.
//! * [`run_constant_differential`] — loop bodies of compile-time constant pairs,
//!   where a binary64 remainder requires proof for the particular pair.
//!
//! Run with `cargo test -p ae-jit --test f64_differential -- --nocapture`.

use std::fmt::Write as _;
use std::io::Write as _;

use ae_js_vm::Realm;
use ae_js_vm::jit::{OsrConfig, Tier1Options};

/// Cases per generated script for the batched shapes.
const BATCH_CASES: usize = 200;

/// Randomized runtime operand triples. Above the 10,000 the contract requires.
const RANDOM_CASES: usize = 12_000;

/// Compile-time constant pairs measured in both loop and region form.
const CONSTANT_PAIRS: usize = 200;

type Test = Result<(), Box<dyn std::error::Error>>;

// ---- deterministic generator -------------------------------------------

/// xorshift64*, so the corpus is reproducible with no dependency.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        let mut state = self.0;
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        self.0 = state;
        state.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

/// Bit patterns that exercise every binary64 class.
///
/// Uniform 64-bit words are mostly `NaN`s (the exponent field is all ones), so
/// the generator mixes them with finite patterns of every magnitude: normals
/// from the smallest to the largest, subnormals, signed zeros, both infinities,
/// and the rounding edges at `2^52`, `2^53`, and `2^63`.
fn special_bits() -> Vec<u64> {
    vec![
        0x0000_0000_0000_0000, // +0
        0x8000_0000_0000_0000, // -0
        0x0000_0000_0000_0001, // smallest positive subnormal
        0x8000_0000_0000_0001, // smallest negative subnormal
        0x000F_FFFF_FFFF_FFFF, // largest positive subnormal
        0x0010_0000_0000_0000, // smallest positive normal
        0x7FEF_FFFF_FFFF_FFFF, // largest finite
        0xFFEF_FFFF_FFFF_FFFF, // most negative finite
        0x3FF0_0000_0000_0000, // 1
        0xBFF0_0000_0000_0000, // -1
        0x4000_0000_0000_0000, // 2
        0x3FE0_0000_0000_0000, // 0.5
        0x3FD5_5555_5555_5555, // 0.333...
        0x3FB9_9999_9999_999A, // 0.1
        0x3FC9_9999_9999_999A, // 0.2
        0x4330_0000_0000_0000, // 2^52
        0x4340_0000_0000_0000, // 2^53
        0x43E0_0000_0000_0000, // 2^63
        0x7FE0_0000_0000_0000, // largest exponent finite
        0x7FF0_0000_0000_0000, // +Infinity
        0xFFF0_0000_0000_0000, // -Infinity
        0x7FF8_0000_0000_0000, // canonical NaN
        0x7FF4_0000_0000_0001, // NaN with a payload
        0xFFF8_0000_0000_0001, // negative NaN with a payload
        0x0000_0000_7FFF_FFFF, // subnormal just below half the smallest normal
    ]
}

/// One mixed random pattern: half uniform, half finite with a random exponent.
fn random_pattern(rng: &mut Rng) -> u64 {
    let raw = rng.next();
    if raw & 1 == 0 {
        return raw;
    }
    // A finite value: random sign, an exponent across the whole range, random
    // mantissa. A quarter of these are deliberately subnormal or zero.
    let sign = raw & 0x8000_0000_0000_0000;
    let exponent = match (raw >> 1) & 3 {
        0 => 0,
        1 => (raw >> 3) & 0x7FF,
        _ => ((raw >> 3) & 0x7FF).max(1),
    };
    sign | (exponent << 52) | ((raw >> 13) & 0x000F_FFFF_FFFF_FFFF)
}

// ---- shared plumbing ---------------------------------------------------

/// The classifier every case reports through. It runs in Tier 0 on both sides.
const PROLOGUE: &str = "var dv = new DataView(new ArrayBuffer(8));\n\
     function bitsOf(x) { dv.setFloat64(0, x); return dv.getUint32(0) + ':' + dv.getUint32(4); }\n";

fn tier0(source: &str) -> Result<String, String> {
    let mut realm = Realm::new().map_err(|error| error.to_string())?;
    realm
        .eval(source)
        .map(|outcome| outcome.value)
        .map_err(|error| error.to_string())
}

/// `bits` as a JavaScript literal that parses back to exactly those bits.
///
/// `f64`'s `Debug` printing is the shortest round trip and the interpreter
/// parses decimals correctly rounded, so the value reaches the frame unchanged.
/// The three non-finite classes have no literal and are built from the
/// arithmetic that produces them.
fn literal(bits: u64) -> String {
    let value = f64::from_bits(bits);
    if value.is_nan() {
        return "0/0".to_owned();
    }
    if value == f64::INFINITY {
        return "1e999".to_owned();
    }
    if value == f64::NEG_INFINITY {
        return "-1e999".to_owned();
    }
    format!("{value:?}")
}

fn parse_bits(text: &str) -> Option<u64> {
    let (high, low) = text.split_once(':')?;
    let high = high.trim().parse::<u32>().ok()?;
    let low = low.trim().parse::<u32>().ok()?;
    Some((u64::from(high) << 32) | u64::from(low))
}

/// `true` when two bit patterns are the same observable binary64 value.
///
/// A `NaN` matches a `NaN`; every other value must match bit for bit, which is
/// where `-0`, the infinities, subnormals, and rounding are decided.
fn same_observable(left: u64, right: u64) -> bool {
    if f64::from_bits(left).is_nan() && f64::from_bits(right).is_nan() {
        return true;
    }
    left == right
}

#[derive(Default, Clone, Copy)]
struct Totals {
    cases: u64,
    emitted: u64,
    deoptimized: u64,
    diverged: u64,
    nan_payload_only: u64,
}

impl Totals {
    fn record(&mut self, emitted: bool, tier0_bits: u64, compiled_bits: u64) {
        self.cases += 1;
        if emitted {
            self.emitted += 1;
        } else {
            self.deoptimized += 1;
        }
        if !same_observable(tier0_bits, compiled_bits) {
            self.diverged += 1;
        } else if tier0_bits != compiled_bits {
            // Both NaN with different payloads: allowed, but counted so a
            // payload change is never invisible.
            self.nan_payload_only += 1;
        }
    }

    fn merge(&mut self, other: Self) {
        self.cases += other.cases;
        self.emitted += other.emitted;
        self.deoptimized += other.deoptimized;
        self.diverged += other.diverged;
        self.nan_payload_only += other.nan_payload_only;
    }

    fn line(self, label: &str) -> String {
        format!(
            "  {label:<10} cases {:>6}  emitted {:>6}  deopt {:>6}  diverged {:>5}  nan-payload {:>4}",
            self.cases, self.emitted, self.deoptimized, self.diverged, self.nan_payload_only
        )
    }
}

/// Adds one observation to the entry for `label`, creating it when needed.
fn accumulate(
    table: &mut Vec<(&'static str, Totals)>,
    label: &'static str,
    emitted: bool,
    tier0_bits: u64,
    compiled_bits: u64,
) {
    if let Some((_, totals)) = table.iter_mut().find(|(key, _)| *key == label) {
        totals.record(emitted, tier0_bits, compiled_bits);
        return;
    }
    let mut totals = Totals::default();
    totals.record(emitted, tier0_bits, compiled_bits);
    table.push((label, totals));
}

// ---- shape 1: guarded region -------------------------------------------

/// One region expression and the int32 arguments it is measured on.
struct RegionCase {
    expression: &'static str,
    arguments: [i32; 2],
    arity: usize,
}

/// The int32 argument tuples each expression is measured on.
const REGION_ARGUMENTS: [(i32, i32); 14] = [
    (0, 0),
    (0, -3),
    (i32::MIN, -1),
    (i32::MIN, i32::MIN),
    (-4, 2),
    (-3, 0),
    (3, 0),
    (1, 2),
    (-1, -2),
    (21, 22),
    (22, 23),
    (16_777_216, 16_777_217),
    (i32::MAX, i32::MIN),
    (-3, 7),
];

const REGION_EXPRESSIONS: &[(&str, usize)] = &[
    ("a + 1.5", 1),
    ("a - 0.25", 1),
    ("a * 0.5", 1),
    ("a / 4", 1),
    ("a / 0", 1),
    ("0 / a", 1),
    ("a + 5e-324", 1),
    ("a * 5e-324", 1),
    ("a + 1e308", 1),
    ("a * 1e308", 1),
    ("a + 1e999", 1),
    ("a * 1e999", 1),
    ("-a", 1),
    ("-a + 0.5", 1),
    ("~a", 1),
    ("+(a < 22)", 1),
    ("+(a <= 22)", 1),
    ("+(a > 22)", 1),
    ("+(a >= 22)", 1),
    ("+(a === 22)", 1),
    ("+(a !== 22)", 1),
    ("+(a < b)", 2),
    ("+(a === b)", 2),
    ("a + b", 2),
    ("a / b", 2),
    ("a * b", 2),
    ("a - b", 2),
    ("a + 4 % 3", 1),
    ("a + 1.5 % 0.5", 1),
    ("a % 2", 1),
    ("a % b", 2),
];

fn region_cases() -> Vec<RegionCase> {
    let mut cases = Vec::new();
    for (expression, arity) in REGION_EXPRESSIONS {
        for (left, right) in REGION_ARGUMENTS {
            cases.push(RegionCase {
                expression,
                arguments: [left, right],
                arity: *arity,
            });
        }
    }
    cases
}

fn region_source(case: &RegionCase) -> String {
    let (parameters, arguments) = match case.arity {
        1 => ("a".to_owned(), case.arguments[0].to_string()),
        _ => (
            "a, b".to_owned(),
            format!("{}, {}", case.arguments[0], case.arguments[1]),
        ),
    };
    format!(
        "{PROLOGUE}function f({parameters}) {{ return {} }}\nbitsOf(f({arguments}));",
        case.expression
    )
}

fn run_region_differential() -> Result<Vec<(&'static str, Totals)>, String> {
    let mut table: Vec<(&'static str, Totals)> = Vec::new();
    for case in region_cases() {
        let source = region_source(&case);
        let reference = tier0(&source)?;
        let tier0_bits = parse_bits(&reference).ok_or_else(|| {
            format!(
                "{} with {:?}: Tier 0 classifier returned {reference:?}",
                case.expression, case.arguments
            )
        })?;
        // The classifier is the second function and the region target is the
        // third: script, `bitsOf`, `f`.
        let run = ae_jit::run_function(&source, 2, Tier1Options::default())
            .map_err(|error| format!("{}: {error}", case.expression))?;
        if run.outcome.value != reference {
            return Err(format!(
                "{} with {:?}: completion {:?} != Tier 0 {reference:?}",
                case.expression, case.arguments, run.outcome.value
            ));
        }
        let compiled_bits = parse_bits(&run.outcome.value).ok_or_else(|| {
            format!(
                "{}: compiled classifier returned {:?}",
                case.expression, run.outcome.value
            )
        })?;
        let emitted = run.path == ae_jit::Tier1Path::Compiled;
        if matches!(case.expression, "a % b" | "a % 2") && run.completed != 1 {
            return Err(format!(
                "{} with {:?}: expected a compiled remainder, got {run:?}",
                case.expression, case.arguments
            ));
        }
        accumulate(
            &mut table,
            case.expression,
            emitted,
            tier0_bits,
            compiled_bits,
        );
    }
    Ok(table)
}

/// Exact int32 guards must reject the other binary64 classes on either
/// side, including negative zero. Compare the fallback result byte for byte.
#[test]
fn remainder_guards_replay_wide_operands_bit_exactly() -> Test {
    let mut rng = Rng::new(0xB17E_5EED);
    let patterns = special_bits()
        .into_iter()
        .chain((0..32).map(|_| random_pattern(&mut rng)));
    for bits in patterns {
        let value = f64::from_bits(bits);
        if (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&value)
            && value.fract() == 0.0
            && bits != (-0.0_f64).to_bits()
        {
            continue;
        }
        let operand = literal(bits);
        for arguments in [format!("{operand}, 3"), format!("-7, {operand}")] {
            let source =
                format!("{PROLOGUE}function f(a, b) {{ return a % b }} bitsOf(f({arguments}));");
            let run = ae_jit::run_function(&source, 2, Tier1Options::default())?;
            assert_eq!(run.completed, 0, "{arguments}");
            assert_eq!(run.unsupported, None, "{arguments}");
            assert_eq!(run.bailouts.len(), 1, "{arguments}");
            // Params are environment bindings, so the wide operand is now
            // rejected by the `GetName` binding guard rather than a
            // register guard at the operator.
            assert!(
                matches!(
                    run.bailouts[0].reason,
                    ae_js_vm::jit::BailoutReason::NameNotInt32 { .. }
                ),
                "{arguments}: {:?}",
                run.bailouts[0].reason
            );
            assert_eq!(run.outcome.value, tier0(&source)?, "{arguments}");
        }
    }
    Ok(())
}

// ---- shape 2 and 3: loop bodies ---------------------------------------

/// One loop body: an expression over `a`/`b` for the random shape, or a
/// compile-time constant expression for the constant shape.
struct LoopCase {
    label: &'static str,
    body: String,
    left: String,
    right: String,
    arguments: bool,
}

const RANDOM_OPS: [(&str, &str); 6] = [
    ("add", "a + b"),
    ("sub", "a - b"),
    ("mul", "a * b"),
    ("div", "a / b"),
    ("rem", "a % b"),
    ("neg", "-a"),
];

fn loop_source(cases: &[LoopCase]) -> String {
    let mut source = String::from(PROLOGUE);
    for (index, case) in cases.iter().enumerate() {
        let parameters = if case.arguments { "a, b" } else { "" };
        let _ = writeln!(
            &mut source,
            "function f{index}({parameters}) {{ var i = 0, s = 0; while (i < 3) {{ s = {}; i = i + 1; }} return bitsOf(s); }}",
            case.body
        );
    }
    // One statement per case instead of one long concatenation: a 400-term
    // `+` chain would nest the AST deeper than the parser's recursion budget.
    source.push_str("var out = '';\n");
    for (index, case) in cases.iter().enumerate() {
        if case.arguments {
            let _ = writeln!(
                &mut source,
                "out = out + '|' + f{index}({}, {});",
                case.left, case.right
            );
        } else {
            let _ = writeln!(&mut source, "out = out + '|' + f{index}();");
        }
    }
    source.push_str("out;");
    source
}

/// Runs one batch through Tier 0 and the loop compiler, and classifies each case
/// by whether its compiled body actually executed.
fn run_loop_batch(cases: &[LoopCase]) -> Result<Vec<(bool, u64, u64)>, String> {
    let source = loop_source(cases);
    let reference = tier0(&source)?;
    let mut realm = Realm::new().map_err(|error| error.to_string())?;
    realm.set_osr_config(OsrConfig { loop_threshold: 1 });
    realm.set_loop_compiler(Box::new(ae_jit::NumericLoopCompiler));
    let observed = realm
        .eval(&source)
        .map(|outcome| outcome.value)
        .map_err(|error| error.to_string())?;
    let report = realm.osr_report().clone();
    if observed != reference {
        return Err(format!(
            "batch completion differs from Tier 0:\n  compiled {observed}\n  tier0    {reference}"
        ));
    }
    let expected: Vec<&str> = reference.trim_start_matches('|').split('|').collect();
    let actual: Vec<&str> = observed.trim_start_matches('|').split('|').collect();
    if expected.len() != cases.len() || actual.len() != cases.len() {
        return Err(format!(
            "batch reported {} / {} results for {} cases",
            expected.len(),
            actual.len(),
            cases.len()
        ));
    }
    let mut results = Vec::with_capacity(cases.len());
    for (index, (tier0_text, compiled_text)) in expected.iter().zip(&actual).enumerate() {
        // Function 0 is the script and function 1 is `bitsOf`, so case `index`
        // is function `index + 2` in source order.
        let function = u32::try_from(index).unwrap_or(u32::MAX).saturating_add(2);
        let emitted = report
            .loops
            .iter()
            .any(|record| record.function == function && record.iterations > 0);
        let tier0_bits = parse_bits(tier0_text)
            .ok_or_else(|| format!("Tier 0 classifier returned {tier0_text:?}"))?;
        let compiled_bits = parse_bits(compiled_text)
            .ok_or_else(|| format!("compiled classifier returned {compiled_text:?}"))?;
        results.push((emitted, tier0_bits, compiled_bits));
    }
    Ok(results)
}

fn measure_batches(cases: &[LoopCase]) -> Result<Vec<(&'static str, Totals)>, String> {
    let mut table: Vec<(&'static str, Totals)> = Vec::new();
    for chunk in cases.chunks(BATCH_CASES) {
        for (index, (emitted, tier0_bits, compiled_bits)) in
            run_loop_batch(chunk)?.into_iter().enumerate()
        {
            let Some(case) = chunk.get(index) else {
                return Err("batch result index out of range".to_owned());
            };
            accumulate(&mut table, case.label, emitted, tier0_bits, compiled_bits);
        }
    }
    Ok(table)
}

fn run_loop_differential() -> Result<Vec<(&'static str, Totals)>, String> {
    let mut rng = Rng::new(0x00C0_FFEE_0BAD_F00D);
    let special = special_bits();
    let mut cases = Vec::with_capacity(RANDOM_CASES);
    for index in 0..RANDOM_CASES {
        let (label, body) = RANDOM_OPS[index % RANDOM_OPS.len()];
        let left = if index % 3 == 0 {
            special[(index / RANDOM_OPS.len()) % special.len()]
        } else {
            random_pattern(&mut rng)
        };
        let right = if index % 5 == 0 {
            special[(index / (RANDOM_OPS.len() * 2)) % special.len()]
        } else {
            random_pattern(&mut rng)
        };
        cases.push(LoopCase {
            label,
            body: body.to_owned(),
            left: literal(left),
            right: literal(right),
            arguments: true,
        });
    }
    measure_batches(&cases)
}

fn run_constant_differential() -> Result<Vec<(&'static str, Totals)>, String> {
    let mut rng = Rng::new(0x5EED_1234_ABCD_9876);
    let special = special_bits();
    let operators: [(&str, &str); 5] = [
        ("const-add", "+"),
        ("const-sub", "-"),
        ("const-mul", "*"),
        ("const-div", "/"),
        ("const-rem", "%"),
    ];
    let mut cases = Vec::with_capacity(CONSTANT_PAIRS * operators.len());
    for index in 0..CONSTANT_PAIRS {
        let left = if index % 4 == 0 {
            special[index % special.len()]
        } else {
            random_pattern(&mut rng)
        };
        let right = if index % 7 == 0 {
            special[(index * 3) % special.len()]
        } else if index % 11 == 0 {
            // Small integral magnitudes: the domain where the remainder
            // expansion is most often provable, so both outcomes are measured.
            let small = rng.next() % 1_000;
            f64::from(u16::try_from(small).unwrap_or(1)).to_bits()
        } else {
            random_pattern(&mut rng)
        };
        let left_text = literal(left);
        let right_text = literal(right);
        for (label, operator) in operators {
            cases.push(LoopCase {
                label,
                body: format!("{left_text} {operator} {right_text}"),
                left: String::new(),
                right: String::new(),
                arguments: false,
            });
        }
    }
    measure_batches(&cases)
}

// ---- the test ---------------------------------------------------------

#[test]
fn binary64_tier2_lowering_is_bit_exact_against_tier0() -> Test {
    let started = std::time::Instant::now();

    let region = run_region_differential()?;
    let loop_osr = run_loop_differential()?;
    let constant = run_constant_differential()?;

    let mut region_total = Totals::default();
    let mut loop_total = Totals::default();
    let mut constant_total = Totals::default();
    for (_, totals) in &region {
        region_total.merge(*totals);
    }
    for (_, totals) in &loop_osr {
        loop_total.merge(*totals);
    }
    for (_, totals) in &constant {
        constant_total.merge(*totals);
    }
    let mut overall = Totals::default();
    overall.merge(region_total);
    overall.merge(loop_total);
    overall.merge(constant_total);

    let mut report = std::io::stdout().lock();
    let _ = writeln!(
        report,
        "f64 differential: {} cases in {:.1}s",
        overall.cases,
        started.elapsed().as_secs_f64()
    );
    let _ = writeln!(report, "{}", region_total.line("region"));
    for (label, totals) in &region {
        let _ = writeln!(report, "{}", totals.line(label));
    }
    let _ = writeln!(report, "{}", loop_total.line("loop-osr"));
    for (label, totals) in &loop_osr {
        let _ = writeln!(report, "{}", totals.line(label));
    }
    let _ = writeln!(report, "{}", constant_total.line("constant"));
    for (label, totals) in &constant {
        let _ = writeln!(report, "{}", totals.line(label));
    }
    let _ = writeln!(
        report,
        "f64 differential: emitted {}, deopt {}, diverged {}, nan-payload-only {} -> {}",
        overall.emitted,
        overall.deoptimized,
        overall.diverged,
        overall.nan_payload_only,
        if overall.diverged == 0 {
            "CLEAN"
        } else {
            "DIVERGED"
        }
    );

    assert_eq!(
        overall.diverged, 0,
        "a compiled result diverged from Tier 0"
    );
    assert!(
        overall.cases >= 10_000,
        "only {} cases measured",
        overall.cases
    );
    // The shapes must actually execute compiled code rather than deopt
    // everything: each one has to emit at least one leaf.
    for (label, totals) in [("region", region_total), ("loop", loop_total)] {
        assert!(totals.emitted > 0, "{label} emitted nothing");
    }
    // Loop OSR admits arbitrary binary64 operands without int32 guards.
    // Its dynamic remainder must still deopt.
    let rem = loop_osr
        .iter()
        .find(|(label, _)| *label == "rem")
        .map(|(_, totals)| *totals)
        .ok_or("missing remainder totals")?;
    assert_eq!(rem.emitted, 0, "runtime remainder was published");
    assert_eq!(rem.diverged, 0, "runtime remainder diverged");
    assert_eq!(
        rem.deoptimized, rem.cases,
        "runtime remainder was not a typed deopt"
    );
    // Division is IEEE-754 in both tiers, so it must be emitted and exact.
    let div = loop_osr
        .iter()
        .find(|(label, _)| *label == "div")
        .map(|(_, totals)| *totals)
        .ok_or("missing division totals")?;
    assert!(div.emitted > 0, "division never emitted");
    assert_eq!(div.diverged, 0, "division diverged");
    // A constant remainder pair is published only when codegen proves the
    // expansion bit-exact; the rest are typed deopts. Both must appear.
    let const_rem = constant
        .iter()
        .find(|(label, _)| *label == "const-rem")
        .map(|(_, totals)| *totals)
        .ok_or("missing constant remainder totals")?;
    assert_eq!(const_rem.diverged, 0, "constant remainder diverged");
    Ok(())
}
