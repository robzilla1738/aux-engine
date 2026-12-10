#![forbid(unsafe_code)]

//! Differential codegen fuzzer for the Tier 1 baseline JIT.
//!
//! Spec: SPEC.md §14 (4-tier pipeline, Tier 1 baseline) and §24 (differential
//! oracles and fuzzing). The fuzzer builds a random numeric/bitwise expression
//! AST, renders it as JavaScript, evaluates the same expression on two paths,
//! and compares the results bit exactly:
//!
//! - **Tier 0 oracle**: one [`ae_js_vm::Realm`] evaluates the expression and
//!   reports the completion as text. JavaScript's ordinary number display
//!   round-trips every binary64 exactly through Rust's `f64` parser, but it
//!   folds `+0` and `-0` to `"0"`; a zero completion is therefore probed once
//!   with `1/value < 0` to recover the sign. `NaN` and the infinities already
//!   have distinct spellings.
//! - **Tier 1**: [`ae_jit::emit`] publishes the whole entry script exactly when
//!   [`ae_jit::eval`] would return `Outcome::Emitted`. The returned `x0` is an
//!   exact `i64` when the JavaScript result is an exact integer and an IEEE-754
//!   bit pattern otherwise. The oracle is encoded with the same rule so the two
//!   numbers compare as raw bits, distinguishing `+0` from `-0` and NaN from
//!   every number.
//!
//! A leaf that [`ae_jit::emit`] declines is a *deopt*: the interpreter must run
//! it, so there is no Tier 1 value to compare. Deopts are counted and reported,
//! never mistaken for a pass. A divergence, a harness error, or a source that
//! cannot be generated is a failure: the process exits non-zero and prints the
//! seed plus the case index, which reproduce the case with `--start`.
//!
//! Every case uses its own seeded stream derived from `(seed, index)`, so a
//! run is reproducible regardless of `--start`, machine, or thread count.
//!
//! # Usage
//!
//! ```text
//! cargo run --release --bin jit_diff -- --seed 20261209 --cases 10000
//! cargo run --release --bin jit_diff -- --seed 20261209 --start 1234 --cases 1
//! ```

use std::process::ExitCode;
use std::time::Instant;

use ae_js_vm::Realm;

/// Default number of generated cases. The lane gate is 10,000.
const DEFAULT_CASES: u64 = 10_000;

/// Default master seed. Any `u64` is valid; this one is the wave date.
const DEFAULT_SEED: u64 = 0x2026_1209_0000_0001;

/// Largest number of divergences printed with a minimized source.
const DEFAULT_MAX_REPORT: u64 = 8;

/// Upper bound on oracle evaluations spent minimizing one divergence.
const MINIMIZE_BUDGET: u64 = 512;

const USAGE: &str = "usage: jit_diff [--seed N] [--cases N] [--start N] [--max-report N]";

fn main() -> ExitCode {
    if std::env::args()
        .skip(1)
        .any(|arg| arg == "--help" || arg == "-h")
    {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    match run() {
        Ok(report) => {
            if report.failed() {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(message) => {
            eprintln!("jit_diff: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Parsed command line.
#[derive(Debug, Clone, Copy)]
struct Options {
    seed: u64,
    cases: u64,
    start: u64,
    max_report: u64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            seed: DEFAULT_SEED,
            cases: DEFAULT_CASES,
            start: 0,
            max_report: DEFAULT_MAX_REPORT,
        }
    }
}

impl Options {
    fn parse() -> Result<Self, String> {
        let mut options = Self::default();
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
            match arg.as_str() {
                "--seed" => options.seed = parse_u64(&value()?)?,
                "--cases" => options.cases = parse_u64(&value()?)?,
                "--start" => options.start = parse_u64(&value()?)?,
                "--max-report" => options.max_report = parse_u64(&value()?)?,
                other => return Err(format!("unknown argument {other}")),
            }
        }
        if options.cases == 0 {
            return Err("--cases must be at least 1".to_owned());
        }
        if options.start.checked_add(options.cases).is_none() {
            return Err("--start + --cases overflows u64".to_owned());
        }
        Ok(options)
    }
}

fn parse_u64(text: &str) -> Result<u64, String> {
    let parsed = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => text.parse::<u64>(),
    };
    parsed.map_err(|_| format!("not a u64: {text}"))
}

/// Result of comparing one generated case.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Check {
    /// Tier 1 published a leaf. `expected` is the Tier 0 result encoded with
    /// the Tier 1 `x0` ABI, `actual` is the leaf's return value.
    Emitted { expected: Expected, actual: u64 },
    /// Tier 1 declined the leaf, so the interpreter must run it.
    Deopt,
    /// The generated source did not reach a comparable Tier 1 value.
    Harness(String),
}

/// Tier 0 result in the Tier 1 `x0` encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expected {
    /// Exact JavaScript integer, returned as an `i64` in `x0`.
    Integer(i64),
    /// Every other number, returned as IEEE-754 bits in `x0`.
    Float(u64),
}

impl Expected {
    fn from_f64(value: f64) -> Self {
        match exact_i64(value) {
            Some(integer) => Self::Integer(integer),
            None => Self::Float(value.to_bits()),
        }
    }

    fn is_nan(self) -> bool {
        matches!(self, Self::Float(bits) if f64::from_bits(bits).is_nan())
    }
}

/// `true` when the Tier 1 value is not the Tier 0 value.
///
/// Exact integers compare as integers, never as bit patterns: the same 64 bits
/// could otherwise be read as a NaN. Float results compare as IEEE-754 bits.
/// NaN payloads are not observable in ECMAScript, so two NaNs are equal even
/// when their payload bits differ; the caller counts those payload differences
/// separately instead of hiding them.
fn diverges(expected: Expected, actual: u64) -> bool {
    match expected {
        Expected::Integer(integer) => actual != integer.cast_unsigned(),
        Expected::Float(bits) => {
            let both_nan = f64::from_bits(bits).is_nan() && f64::from_bits(actual).is_nan();
            bits != actual && !both_nan
        }
    }
}

/// `true` when both sides are NaN but the payload bits differ.
fn nan_payload_diff(expected: Expected, actual: u64) -> bool {
    matches!(expected, Expected::Float(bits)
        if bits != actual
            && f64::from_bits(bits).is_nan()
            && f64::from_bits(actual).is_nan())
}

/// The JavaScript expression tree.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Expr {
    /// A literal rendered verbatim.
    Lit(&'static str),
    /// Prefix unary operator.
    Un(UnOp, Box<Expr>),
    /// Infix binary operator.
    Bin(BinOp, Box<Expr>, Box<Expr>),
}

impl Expr {
    fn source(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }

    fn write(&self, out: &mut String) {
        match self {
            Self::Lit(text) => out.push_str(text),
            Self::Un(op, expression) => {
                out.push('(');
                out.push_str(op.source());
                expression.write(out);
                out.push(')');
            }
            Self::Bin(op, left, right) => {
                out.push('(');
                left.write(out);
                out.push(' ');
                out.push_str(op.source());
                out.push(' ');
                right.write(out);
                out.push(')');
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnOp {
    Negate,
    Plus,
    BitNot,
}

impl UnOp {
    fn source(self) -> &'static str {
        match self {
            Self::Negate => "-",
            Self::Plus => "+",
            Self::BitNot => "~",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Shl,
    Shr,
    Ushr,
    BitAnd,
    BitOr,
    BitXor,
}

impl BinOp {
    fn source(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
            Self::Rem => "%",
            Self::Shl => "<<",
            Self::Shr => ">>",
            Self::Ushr => ">>>",
            Self::BitAnd => "&",
            Self::BitOr => "|",
            Self::BitXor => "^",
        }
    }
}

/// Small integers that survive the baseline's exact-integer rule for `+ - *`,
/// `& | ^`, and shifts.
const SMALL_INTS: &[&str] = &[
    "0", "1", "2", "3", "4", "5", "7", "8", "10", "12", "16", "31", "32", "63", "64", "100", "127",
    "128", "255", "256", "1023", "1024", "4096", "65535",
];

/// Non-integer and fractional literals, including subnormal and huge values.
const FLOATS: &[&str] = &[
    "0.5",
    "1.5",
    "2.5",
    "0.1",
    "0.25",
    "0.125",
    "3.141592653589793",
    "2.718281828459045",
    "1e-7",
    "1e-6",
    "1e21",
    "1e308",
    "2.2250738585072014e-308",
    "5e-324",
    "1.7976931348623157e308",
    "9007199254740991.5",
];

/// Integer and exponent boundaries where the exact-integer or `ToInt32` rule
/// can fire, plus non-finite literals that must deopt as constants.
const BOUNDARIES: &[&str] = &[
    "2147483647",
    "2147483648",
    "4294967295",
    "4294967296",
    "9007199254740991",
    "9007199254740992",
    "9223372036854775807",
    "9223372036854775808",
    "18446744073709551615",
    "18446744073709551616",
    "1e400",
    "0x1f",
    "0x80000000",
    "0xffffffff",
    "0b1011",
    "0o777",
    "123456789012345678901234567890",
];

const BIN_OPS: &[BinOp] = &[
    BinOp::Add,
    BinOp::Add,
    BinOp::Sub,
    BinOp::Sub,
    BinOp::Mul,
    BinOp::Div,
    BinOp::Rem,
    BinOp::BitAnd,
    BinOp::BitOr,
    BinOp::BitXor,
    BinOp::Shl,
    BinOp::Shr,
    BinOp::Ushr,
];

const UN_OPS: &[UnOp] = &[UnOp::Negate, UnOp::Negate, UnOp::Plus, UnOp::BitNot];

/// SplitMix64: tiny, seedable, and identical on every platform.
#[derive(Debug, Clone)]
struct Rng {
    state: u64,
}

impl Rng {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform-enough index below `bound`. The modulo bias is far below the
    /// resolution of the generator for these small pools.
    fn below(&mut self, bound: usize) -> usize {
        let bound = u64::try_from(bound).unwrap_or(u64::MAX).max(1);
        usize::try_from(self.next_u64() % bound).unwrap_or(0)
    }

    fn pick<'a, T>(&mut self, pool: &'a [T]) -> &'a T {
        &pool[self.below(pool.len())]
    }
}

/// Per-case stream. Independent of `--start` so any case reproduces alone.
fn case_rng(master: u64, index: u64) -> Rng {
    Rng::new(master.wrapping_add(index.wrapping_mul(0xD1B5_4A32_D192_ED03)))
}

fn pick_literal(rng: &mut Rng) -> &'static str {
    match rng.below(20) {
        0..=10 => rng.pick(SMALL_INTS),
        11..=16 => rng.pick(FLOATS),
        _ => rng.pick(BOUNDARIES),
    }
}

/// Expressions that force `NaN`, an infinity, `+0`, or `-0` into the tree.
/// Random literals reach those values only rarely; these keep the special
/// comparison cases present in every run.
fn special(rng: &mut Rng) -> Expr {
    match rng.below(7) {
        0 => Expr::Bin(
            BinOp::Div,
            Box::new(Expr::Lit("0")),
            Box::new(Expr::Lit("0")),
        ),
        1 => Expr::Bin(
            BinOp::Div,
            Box::new(Expr::Lit("1")),
            Box::new(Expr::Lit("0")),
        ),
        2 => Expr::Bin(
            BinOp::Div,
            Box::new(Expr::Un(UnOp::Negate, Box::new(Expr::Lit("1")))),
            Box::new(Expr::Lit("0")),
        ),
        3 => Expr::Un(UnOp::Negate, Box::new(Expr::Lit("0"))),
        4 => Expr::Bin(
            BinOp::Rem,
            Box::new(Expr::Lit("0")),
            Box::new(Expr::Lit("0")),
        ),
        5 => Expr::Bin(
            BinOp::Sub,
            Box::new(Expr::Lit("1.5")),
            Box::new(Expr::Lit("1.5")),
        ),
        _ => Expr::Un(
            UnOp::Negate,
            Box::new(Expr::Bin(
                BinOp::Sub,
                Box::new(Expr::Lit("1.5")),
                Box::new(Expr::Lit("1.5")),
            )),
        ),
    }
}

fn generate(rng: &mut Rng, depth: u32) -> Expr {
    if depth == 0 {
        return Expr::Lit(pick_literal(rng));
    }
    if rng.below(100) < 3 {
        return special(rng);
    }
    match rng.below(100) {
        0..=34 => Expr::Lit(pick_literal(rng)),
        35..=49 => Expr::Un(*rng.pick(UN_OPS), Box::new(generate(rng, depth - 1))),
        _ => Expr::Bin(
            *rng.pick(BIN_OPS),
            Box::new(generate(rng, depth - 1)),
            Box::new(generate(rng, depth - 1)),
        ),
    }
}

/// The entry bytecode function must return a computed node for the baseline to
/// accept it, so the root is always a binary operation. Children are free form.
fn generate_case(rng: &mut Rng) -> Expr {
    let depth = u32::try_from(1 + rng.below(3)).unwrap_or(1);
    Expr::Bin(
        *rng.pick(BIN_OPS),
        Box::new(generate(rng, depth)),
        Box::new(generate(rng, depth)),
    )
}

/// Oracle evaluations between realm rebuilds. `Realm::eval` links each script
/// append-only, so recycling bounds the retained bytecode of a long run.
const RECYCLE_EVALS: u64 = 2_048;

/// The Tier 0 oracle: one realm, recycled to bound retained scripts.
struct Oracle {
    realm: Realm,
    evaluations: u64,
}

impl Oracle {
    fn new() -> Result<Self, String> {
        Realm::new()
            .map(|realm| Self {
                realm,
                evaluations: 0,
            })
            .map_err(|error| format!("tier 0 realm: {error}"))
    }

    fn eval(&mut self, source: &str) -> Result<String, String> {
        if self.evaluations >= RECYCLE_EVALS {
            self.realm = Realm::new().map_err(|error| format!("tier 0 realm recycle: {error}"))?;
            self.evaluations = 0;
        }
        self.evaluations += 1;
        self.realm
            .eval(source)
            .map(|outcome| outcome.value)
            .map_err(|error| format!("tier 0 rejected the source: {error}"))
    }
}

/// Evaluates one case on Tier 0 and through `ae_jit`.
fn check(oracle: &mut Oracle, expression: &Expr) -> Check {
    let source = expression.source();
    let reference = match reference_bits(oracle, &source) {
        Ok(expected) => expected,
        Err(message) => return Check::Harness(message),
    };
    match ae_jit::emit(&source) {
        Ok(Some(leaf)) => Check::Emitted {
            expected: reference,
            actual: leaf.value,
        },
        Ok(None) => Check::Deopt,
        Err(error) => Check::Harness(format!("tier 1 rejected the source: {error}")),
    }
}

/// Parses the oracle's completion back to the Tier 1 `x0` encoding.
///
/// The sign of a zero completion is the only value JavaScript's number display
/// loses, so that case re-evaluates `1/source` in the same realm. The generated
/// expressions are pure, so the second evaluation observes the same value.
fn reference_bits(oracle: &mut Oracle, source: &str) -> Result<Expected, String> {
    let text = oracle.eval(source)?;
    if text == "0" {
        let negative = oracle.eval(&format!("(1/({source}) < 0)"))? == "true";
        return Ok(if negative {
            Expected::Float((-0.0_f64).to_bits())
        } else {
            Expected::Integer(0)
        });
    }
    let value = text
        .parse::<f64>()
        .map_err(|_| format!("tier 0 completion {text:?} is not a number"))?;
    Ok(Expected::from_f64(value))
}

/// Mirrors `ae_jit`'s exact-integer rule: an `f64` that is exactly an `i64`
/// other than `-0` is published as that integer in `x0`.
#[allow(clippy::cast_possible_truncation, clippy::float_cmp)]
fn exact_i64(value: f64) -> Option<i64> {
    if !value.is_finite() {
        return None;
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            None
        } else {
            Some(0)
        };
    }
    if value.fract() != 0.0 {
        return None;
    }
    if value < i64::MIN as f64 || value >= i64::MAX as f64 {
        return None;
    }
    let integer = value as i64;
    if integer as f64 == value {
        Some(integer)
    } else {
        None
    }
}

/// One-step structural reductions, used only after a divergence is found.
fn reductions(expression: &Expr) -> Vec<Expr> {
    let mut out = Vec::new();
    match expression {
        Expr::Lit(text) => {
            for smaller in ["0", "1"] {
                if text != &smaller {
                    out.push(Expr::Lit(smaller));
                }
            }
        }
        Expr::Un(op, inner) => {
            out.push((**inner).clone());
            for child in reductions(inner) {
                out.push(Expr::Un(*op, Box::new(child)));
            }
        }
        Expr::Bin(op, left, right) => {
            out.push((**left).clone());
            out.push((**right).clone());
            for child in reductions(left) {
                out.push(Expr::Bin(*op, Box::new(child), right.clone()));
            }
            for child in reductions(right) {
                out.push(Expr::Bin(*op, left.clone(), Box::new(child)));
            }
        }
    }
    out
}

/// Shrinks a diverging case while it still diverges. The root binary operation
/// stays, so the reduced case remains a published leaf.
fn minimize(oracle: &mut Oracle, expression: &Expr) -> Expr {
    let mut best = expression.clone();
    let mut budget = MINIMIZE_BUDGET;
    loop {
        let mut improved = false;
        for candidate in reductions(&best) {
            if budget == 0 {
                return best;
            }
            budget -= 1;
            if let Check::Emitted { expected, actual } = check(oracle, &candidate)
                && diverges(expected, actual)
            {
                best = candidate;
                improved = true;
                break;
            }
        }
        if !improved {
            return best;
        }
    }
}

#[derive(Debug, Default)]
struct Stats {
    cases: u64,
    emitted: u64,
    deoptimized: u64,
    integer_results: u64,
    float_results: u64,
    nan_results: u64,
    nan_payload_diffs: u64,
    divergences: u64,
    harness_errors: u64,
}

#[derive(Debug)]
struct Report {
    stats: Stats,
}

impl Report {
    fn failed(&self) -> bool {
        self.stats.divergences > 0 || self.stats.harness_errors > 0
    }
}

fn run() -> Result<Report, String> {
    let options = Options::parse()?;
    let started = Instant::now();
    let mut oracle = Oracle::new()?;
    let mut stats = Stats::default();
    let mut reported = 0_u64;

    for offset in 0..options.cases {
        let index = options.start + offset;
        let mut rng = case_rng(options.seed, index);
        let expression = generate_case(&mut rng);
        let check = check(&mut oracle, &expression);
        stats.cases += 1;

        match &check {
            Check::Emitted { expected, actual } => {
                stats.emitted += 1;
                if expected.is_nan() {
                    stats.nan_results += 1;
                } else if matches!(expected, Expected::Integer(_)) {
                    stats.integer_results += 1;
                } else {
                    stats.float_results += 1;
                }
                if diverges(*expected, *actual) {
                    stats.divergences += 1;
                    if reported < options.max_report {
                        reported += 1;
                        report_divergence(
                            &mut oracle,
                            options,
                            index,
                            &expression,
                            *expected,
                            *actual,
                        );
                    }
                } else if nan_payload_diff(*expected, *actual) {
                    stats.nan_payload_diffs += 1;
                }
            }
            Check::Deopt => stats.deoptimized += 1,
            Check::Harness(message) => {
                stats.harness_errors += 1;
                if reported < options.max_report {
                    reported += 1;
                    println!(
                        "HARNESS seed=0x{:016x} index={index}\n  source: {}\n  {message}",
                        options.seed,
                        expression.source()
                    );
                }
            }
        }
    }

    let elapsed_seconds = started.elapsed().as_secs_f64();
    let rate = if elapsed_seconds > 0.0 {
        stats.cases as f64 / elapsed_seconds
    } else {
        0.0
    };
    println!(
        "jit_diff: seed=0x{:016x} start={} cases={} emitted={} deopt={} integer={} float={} nan={} \
         nan_payload_diff={} divergences={} harness_errors={} elapsed={:.2}s rate={:.0}/s",
        options.seed,
        options.start,
        stats.cases,
        stats.emitted,
        stats.deoptimized,
        stats.integer_results,
        stats.float_results,
        stats.nan_results,
        stats.nan_payload_diffs,
        stats.divergences,
        stats.harness_errors,
        elapsed_seconds,
        rate
    );
    Ok(Report { stats })
}

fn report_divergence(
    oracle: &mut Oracle,
    options: Options,
    index: u64,
    expression: &Expr,
    expected: Expected,
    actual: u64,
) {
    println!("DIVERGENCE seed=0x{:016x} index={index}", options.seed);
    println!("  source:    {}", expression.source());
    println!("  expected:  {}", describe(expected));
    println!("  actual:    {}", describe_actual(expected, actual));
    let reduced = minimize(oracle, expression);
    println!("  minimized: {}", reduced.source());
    println!(
        "  replay:    jit_diff --seed 0x{:016x} --start {index} --cases 1",
        options.seed
    );
}

fn describe(expected: Expected) -> String {
    match expected {
        Expected::Integer(value) => format!("integer {value}"),
        Expected::Float(bits) => format!("float bits 0x{bits:016x} ({:?})", f64::from_bits(bits)),
    }
}

fn describe_actual(expected: Expected, actual: u64) -> String {
    match expected {
        Expected::Integer(_) => format!("integer bits 0x{actual:016x} ({})", actual.cast_signed()),
        Expected::Float(_) => {
            format!("float bits 0x{actual:016x} ({:?})", f64::from_bits(actual))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Expected, Expr, Rng, case_rng, diverges, exact_i64, generate_case, nan_payload_diff,
    };

    #[test]
    fn exact_integer_rule_matches_the_baseline() {
        assert_eq!(exact_i64(42.0), Some(42));
        assert_eq!(exact_i64(-42.0), Some(-42));
        assert_eq!(exact_i64(0.0), Some(0));
        assert_eq!(exact_i64(-0.0), None);
        assert_eq!(exact_i64(1.5), None);
        assert_eq!(exact_i64(f64::NAN), None);
        assert_eq!(exact_i64(f64::INFINITY), None);
        assert_eq!(exact_i64(2_f64.powi(63)), None);
        assert_eq!(exact_i64(-(2_f64.powi(63))), Some(i64::MIN));
    }

    #[test]
    fn integer_and_float_encodings_compare_bit_exactly() {
        assert!(!diverges(Expected::Integer(7), 7));
        assert!(diverges(Expected::Integer(7), 8));
        assert!(!diverges(
            Expected::Float((-0.0_f64).to_bits()),
            (-0.0_f64).to_bits()
        ));
        assert!(diverges(
            Expected::Float((-0.0_f64).to_bits()),
            0.0_f64.to_bits()
        ));
        assert!(!diverges(
            Expected::Float(f64::NAN.to_bits()),
            f64::NAN.to_bits()
        ));
        // A NaN payload difference is not a divergence, but is counted.
        let other_nan = f64::from_bits(f64::NAN.to_bits() | 1).to_bits();
        assert!(!diverges(Expected::Float(f64::NAN.to_bits()), other_nan));
        assert!(nan_payload_diff(
            Expected::Float(f64::NAN.to_bits()),
            other_nan
        ));
    }

    #[test]
    fn case_streams_are_reproducible() {
        let mut first = case_rng(0x2026_1209, 17);
        let mut second = case_rng(0x2026_1209, 17);
        assert_eq!(first.next_u64(), second.next_u64());
        assert_eq!(first.next_u64(), second.next_u64());
        let mut neighbour = case_rng(0x2026_1209, 18);
        assert_ne!(first.next_u64(), neighbour.next_u64());
    }

    #[test]
    fn generated_cases_root_at_a_binary_node() {
        for index in 0..64 {
            let mut rng = Rng::new(index);
            let expression = generate_case(&mut rng);
            assert!(matches!(expression, Expr::Bin(..)));
            assert!(!expression.source().is_empty());
            // Every rendered operator is one the baseline understands.
            let source = expression.source();
            for op in ["**", "=>"] {
                assert!(!source.contains(op));
            }
        }
    }
}
