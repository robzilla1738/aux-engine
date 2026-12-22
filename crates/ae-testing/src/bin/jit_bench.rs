#![forbid(unsafe_code)]

//! Deterministic Tier 0 / Tier 1 JIT performance harness.
//!
//! The harness generates a fixed set of straight-line arithmetic workloads from
//! a seed, evaluates each one through the Tier 0 interpreter (`ae_js_vm::Realm`),
//! through `ae_jit::eval` (Tier 1 where a leaf is emitted, otherwise the Tier 0
//! fallback), and through `ae_jit::emit` (the JIT build path). It reports median
//! and MAD nanoseconds, logical operations per second, compile time, emitted
//! code size, deoptimization counts and rate, and the tier split as stable JSON
//! (`aux-engine-jit-bench/1`).
//!
//! Every evaluation's result is checked against an oracle computed with the same
//! expression in Rust. A wrong value is a harness error, never a fast result.
//! For a given engine build, the workload sources and every non-timing field are
//! a pure function of the seed and options: two runs with the same seed and
//! options are byte-identical except for the timing fields. `--clock virtual`
//! replaces the process clock with a synthetic, deterministic clock so the whole
//! document is byte-identical; it exists to pin the schema and prove determinism,
//! never as performance evidence.
//!
//! Honest limits of this slice:
//!
//! * `ae_jit` has no compile-once / call-many entry point. Every `ae_jit::eval`
//!   and `ae_jit::emit` compiles, publishes a W^X page, and calls the leaf, so
//!   Tier 1 throughput here includes compilation and page publication. It is not
//!   a claim about the cost of executing already-published code.
//! * A whole-entry leaf has no runtime inputs, so constant integer chains are
//!   folded during compilation. Compile time includes that work; the measured
//!   call returns the folded constant.
//! * A leaf whose immediates occupy more than one 16-bit move-wide lane is
//!   blinded with a per-compile random key, so its emitted byte count depends on
//!   that key. Such a workload reports `code_size_bytes: null` with
//!   `code_size_state: "blinded"` rather than a number that changes per run.
//! * Tier 1 needs a host on which `ae-codegen` can publish JIT pages (Apple
//!   Silicon macOS). Elsewhere the binary exits nonzero; there is no Tier 0-only
//!   document shape.
//!
//! Usage:
//! `jit_bench [--out <json>] [--seed N] [--iterations N] [--warmup N]`
//! `          [--clock process|virtual]`
//!
//! Document shape (stable for `aux-engine-jit-bench/1`):
//!
//! ```text
//! { "schema", "engine", "clock", "seed", "iterations", "warmup", "method",
//!   "workloads": [ { "name", "source", "operations",
//!                    "expected": { "kind", "value" },
//!                    "jit": { "state", "code_size_state", "code_size_bytes",
//!                             "compile": { "samples", "median_ns", "mad_ns" },
//!                             "deopts", "deopt_rate" },
//!                    "tier0": { "samples", "median_ns", "mad_ns",
//!                               "ops_per_sec", "ops_per_sec_mad" },
//!                    "tier1": <tier0 shape> or null } ],
//!   "tier_split": { "workloads": { "emitted", "deopt" },
//!                   "evaluations": { "tier0", "tier1" } },
//!   "deopt": { "evaluations", "count", "rate" } }
//! ```

use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use ae_gc::GcConfig;
use ae_js_vm::Realm;
use ae_specgen::{JsonValue, to_json_string_pretty};
use ae_testing::receipt::{
    CorpusInfo, DesignInfo, EmitReceiptParams, ReceiptCounts, SelectionInfo, SelectionKind,
    now_rfc3339_utc, probe_git, write_receipt_for_report,
};

/// Stable schema identifier of a JIT bench document.
const SCHEMA: &str = "aux-engine-jit-bench/1";
/// Seed meaning "AUXJIT" in ASCII.
const DEFAULT_SEED: u64 = 0x4155_584A_4954;
const DEFAULT_ITERATIONS: usize = 21;
const DEFAULT_WARMUP: usize = 3;

const TIER0_SALT: u64 = 0x7430;
const TIER1_SALT: u64 = 0x7431;
const COMPILE_SALT: u64 = 0x7432;

const METHOD_TIER0: &str = "ae_js_vm::Realm::eval in a freshly constructed realm per sample, after one untimed eval of the same source; realm bootstrap, the warm-up eval, and the append-only link growth are outside the timed region";
const METHOD_TIER1: &str = "ae_jit::eval: an emitted leaf is compiled, published through ae-codegen W^X, and called on every evaluation; emitted workloads only, because ae_jit::eval constructs a fresh realm on a fallback";
const METHOD_COMPILE: &str =
    "ae_jit::emit: parse, bytecode, lowering, codegen, W^X publication, and one call";
const METHOD_DEOPT: &str = "an ae_jit::eval evaluation whose outcome was the Tier 0 interpreter fallback; counted per workload, its latency is not reported";
const METHOD_OPERATIONS: &str = "arithmetic operators the workload expression evaluates per evaluation; Tier 1 may fold constant integer chains during compilation";
const METHOD_CODE_SIZE: &str = "emitted bytes when the leaf is stable; null when a multi-lane immediate is blinded with a per-compile random key";
const METHOD_CLOCK: &str = "process is the monotonic Instant; virtual is deterministic synthetic samples for byte-identical schema and determinism tests, never performance evidence";

fn main() -> ExitCode {
    match execute(&env::args().collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(std::io::stderr().lock(), "jit-bench: {error}");
            ExitCode::FAILURE
        }
    }
}

fn execute(args: &[String]) -> Result<(), BenchError> {
    let options = parse_options(args)?;
    let git_state = if options.out.is_some() {
        Some(
            probe_git(std::path::Path::new("."))
                .map_err(|error| BenchError::Io(format!("probe git state: {error}")))?,
        )
    } else {
        None
    };
    let started_at = now_rfc3339_utc();
    let report = measure(&options)?;
    let ended_at = now_rfc3339_utc();
    let json = report_json(&report);
    match &options.out {
        Some(path) => {
            fs::write(path, json)
                .map_err(|error| BenchError::Io(format!("write {}: {error}", path.display())))?;
            let pass = u64::try_from(report.workloads.len()).unwrap_or(0);
            let counts = ReceiptCounts::from_buckets(pass, 0, 0, 0, 0, 0, 0, 0)
                .map_err(|error| BenchError::Io(error.to_string()))?;
            write_receipt_for_report(
                path,
                EmitReceiptParams {
                    gate: "perf/jit-bench".to_owned(),
                    argv: args.to_vec(),
                    started_at,
                    ended_at,
                    corpus: CorpusInfo::named("jit-bench-arithmetic"),
                    selection: SelectionInfo {
                        kind: SelectionKind::Full,
                        expression: Some(format!("clock={}", report.clock.as_str())),
                        inventory_count: Some(counts.total),
                    },
                    counts,
                    tolerance: JsonValue::Null,
                    timeout_ms: None,
                    process_model: "in-process".to_owned(),
                    reference: None,
                    design: Some(DesignInfo {
                        runs: Some(u64::try_from(report.iterations).unwrap_or(1)),
                        launches: Some(1),
                        order: Some("fixed".to_owned()),
                        seed: Some(format!("0x{:x}", report.seed)),
                    }),
                    estimate: None,
                    aa: None,
                    git_state,
                },
            )
            .map_err(|error| BenchError::Io(error.to_string()))?;
            Ok(())
        }
        None => std::io::stdout()
            .lock()
            .write_all(json.as_bytes())
            .map_err(|error| BenchError::Io(format!("write stdout: {error}"))),
    }
}

#[derive(Debug)]
enum BenchError {
    Args(String),
    Io(String),
    Vm(String),
    Jit(String),
    Oracle {
        workload: &'static str,
        detail: String,
    },
    UnstableTier {
        workload: &'static str,
    },
    UnstableCodeSize {
        workload: &'static str,
    },
}

impl fmt::Display for BenchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Args(message) | Self::Io(message) => formatter.write_str(message),
            Self::Vm(message) => write!(formatter, "tier 0 realm: {message}"),
            Self::Jit(message) => write!(formatter, "tier 1 emit: {message}"),
            Self::Oracle { workload, detail } => {
                write!(formatter, "workload '{workload}' oracle mismatch: {detail}")
            }
            Self::UnstableTier { workload } => {
                write!(
                    formatter,
                    "workload '{workload}' changed tier between evaluations"
                )
            }
            Self::UnstableCodeSize { workload } => write!(
                formatter,
                "workload '{workload}' emitted code size changed between compiles; declare the leaf blinded"
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Clock {
    Process,
    Virtual,
}

impl Clock {
    fn as_str(self) -> &'static str {
        match self {
            Self::Process => "process",
            Self::Virtual => "virtual",
        }
    }
}

#[derive(Clone, Debug)]
struct Options {
    out: Option<PathBuf>,
    seed: u64,
    iterations: usize,
    warmup: usize,
    clock: Clock,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            out: None,
            seed: DEFAULT_SEED,
            iterations: DEFAULT_ITERATIONS,
            warmup: DEFAULT_WARMUP,
            clock: Clock::Process,
        }
    }
}

fn parse_options(args: &[String]) -> Result<Options, BenchError> {
    let mut options = Options::default();
    let mut index = 1;
    while let Some(argument) = args.get(index) {
        match argument.as_str() {
            "--out" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| BenchError::Args("missing --out value".to_owned()))?;
                options.out = Some(PathBuf::from(value));
            }
            "--seed" => {
                index += 1;
                options.seed = parse_value(args, index, "--seed")?;
            }
            "--iterations" => {
                index += 1;
                options.iterations = parse_value(args, index, "--iterations")?;
            }
            "--warmup" => {
                index += 1;
                options.warmup = parse_value(args, index, "--warmup")?;
            }
            "--clock" => {
                index += 1;
                let value: String = parse_value(args, index, "--clock")?;
                options.clock = match value.as_str() {
                    "process" => Clock::Process,
                    "virtual" => Clock::Virtual,
                    _ => {
                        return Err(BenchError::Args(format!(
                            "unknown --clock value '{value}'; expected process or virtual"
                        )));
                    }
                };
            }
            other => {
                return Err(BenchError::Args(format!("unknown argument '{other}'")));
            }
        }
        index += 1;
    }
    if options.iterations == 0 {
        return Err(BenchError::Args(
            "--iterations must be at least 1".to_owned(),
        ));
    }
    options
        .iterations
        .checked_add(options.warmup)
        .ok_or_else(|| BenchError::Args("--iterations plus --warmup overflows".to_owned()))?;
    Ok(options)
}

fn parse_value<T>(args: &[String], index: usize, flag: &str) -> Result<T, BenchError>
where
    T: std::str::FromStr,
{
    let value = args
        .get(index)
        .ok_or_else(|| BenchError::Args(format!("missing {flag} value")))?;
    value
        .parse()
        .map_err(|_| BenchError::Args(format!("invalid {flag} value '{value}'")))
}

// --- deterministic workloads -------------------------------------------------

#[derive(Debug)]
struct Rng {
    state: u64,
}

impl Rng {
    fn new(seed: u64) -> Self {
        Self {
            state: mix64(seed) | 1,
        }
    }

    fn next(&mut self) -> u64 {
        let mut value = self.state;
        value ^= value >> 12;
        value ^= value << 25;
        value ^= value >> 27;
        self.state = value;
        value.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, bound: u32) -> u64 {
        self.next() % u64::from(bound)
    }
}

fn mix64(mut value: u64) -> u64 {
    value ^= value >> 30;
    value = value.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value ^= value >> 27;
    value = value.wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

#[allow(clippy::cast_possible_wrap)]
fn small_integer(rng: &mut Rng, bound: u32) -> i64 {
    // Every call site passes a bound of at most 1000, so the result fits i64.
    rng.below(bound) as i64
}

#[allow(clippy::cast_precision_loss)]
fn eighth(rng: &mut Rng) -> f64 {
    let numerator = 1 + rng.below(15);
    // A multiple of 1/8 has at most four significant mantissa bits, so it
    // materializes as one move-wide lane and never needs blinding.
    numerator as f64 / 8.0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CodeSize {
    Stable,
    Blinded,
}

#[derive(Clone, Debug, PartialEq)]
enum Expected {
    Integer(i64),
    Number(f64),
}

impl Expected {
    fn kind(&self) -> &'static str {
        match self {
            Self::Integer(_) => "integer",
            Self::Number(_) => "number",
        }
    }

    fn text(&self) -> String {
        match self {
            Self::Integer(value) => value.to_string(),
            Self::Number(value) => format!("{value}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Workload {
    name: &'static str,
    source: String,
    operations: u64,
    expected: Expected,
    code_size: CodeSize,
}

fn workloads(seed: u64) -> Vec<Workload> {
    let mut rng = Rng::new(seed);
    vec![
        int_add_mul(&mut rng),
        int_bitwise(&mut rng),
        int_wide(&mut rng),
        f64_add_mul(&mut rng),
        f64_div(&mut rng),
        f64_rem(&mut rng),
        deopt_call(&mut rng),
        deopt_loop(&mut rng),
        deopt_property(&mut rng),
    ]
}

fn int_add_mul(rng: &mut Rng) -> Workload {
    let start = 1 + small_integer(rng, 7);
    let mut value = start;
    let mut source = start.to_string();
    for _ in 0..6 {
        if rng.below(2) == 0 {
            let operand = 1 + small_integer(rng, 6);
            value += operand;
            source = format!("({source} + {operand})");
        } else {
            let operand = 1 + small_integer(rng, 3);
            value *= operand;
            source = format!("({source} * {operand})");
        }
    }
    Workload {
        name: "int-add-mul",
        source,
        operations: 6,
        expected: Expected::Integer(value),
        code_size: CodeSize::Stable,
    }
}

fn int_bitwise(rng: &mut Rng) -> Workload {
    let start = 1 + small_integer(rng, 255);
    let and_mask = 1 + small_integer(rng, 255);
    let or_bits = 1 + small_integer(rng, 255);
    let xor_bits = 1 + small_integer(rng, 255);
    let left = 1 + small_integer(rng, 4);
    let right = small_integer(rng, 4);
    let bits = ((start & and_mask) | or_bits) ^ xor_bits;
    let value = (bits << left) >> right;
    Workload {
        name: "int-bitwise",
        source: format!(
            "(((({start} & {and_mask}) | {or_bits}) ^ {xor_bits}) << {left}) >>> {right}"
        ),
        operations: 5,
        expected: Expected::Integer(value),
        code_size: CodeSize::Stable,
    }
}

fn int_wide(rng: &mut Rng) -> Workload {
    let addend = 1 + small_integer(rng, 1000);
    let factor = 1 + small_integer(rng, 9);
    Workload {
        name: "int-wide",
        source: format!("(1000000 + {addend}) * {factor}"),
        operations: 2,
        expected: Expected::Integer((1_000_000 + addend) * factor),
        code_size: CodeSize::Blinded,
    }
}

fn f64_add_mul(rng: &mut Rng) -> Workload {
    let mut value = eighth(rng);
    let mut source = format!("{value}");
    for _ in 0..5 {
        let operand = eighth(rng);
        match rng.below(3) {
            0 => {
                value += operand;
                source = format!("({source} + {operand})");
            }
            1 => {
                value -= operand;
                source = format!("({source} - {operand})");
            }
            _ => {
                value *= operand;
                source = format!("({source} * {operand})");
            }
        }
    }
    Workload {
        name: "f64-add-mul",
        source,
        operations: 5,
        expected: Expected::Number(value),
        code_size: CodeSize::Stable,
    }
}

fn f64_div(rng: &mut Rng) -> Workload {
    let numerator = eighth(rng);
    let denominator = eighth(rng);
    let offset = eighth(rng);
    Workload {
        name: "f64-div",
        source: format!("({numerator} / {denominator}) + {offset}"),
        operations: 2,
        expected: Expected::Number(numerator / denominator + offset),
        code_size: CodeSize::Stable,
    }
}

fn f64_rem(rng: &mut Rng) -> Workload {
    let left = eighth(rng) + eighth(rng);
    let right = eighth(rng);
    let offset = eighth(rng);
    Workload {
        name: "f64-rem",
        source: format!("({left} % {right}) + {offset}"),
        operations: 3,
        expected: Expected::Number(left % right + offset),
        code_size: CodeSize::Stable,
    }
}

fn deopt_call(rng: &mut Rng) -> Workload {
    let delta = 1 + small_integer(rng, 20);
    let argument = small_integer(rng, 40);
    Workload {
        name: "deopt-call",
        source: format!("function add{delta}(a) {{ return a + {delta} }} add{delta}({argument})"),
        operations: 1,
        expected: Expected::Integer(argument + delta),
        code_size: CodeSize::Stable,
    }
}

fn deopt_loop(rng: &mut Rng) -> Workload {
    let rounds = 1 + small_integer(rng, 5);
    Workload {
        name: "deopt-loop",
        source: format!("i = 0; while (i < {rounds}) {{ i = i + 1 }} i"),
        operations: rounds.cast_unsigned(),
        expected: Expected::Integer(rounds),
        code_size: CodeSize::Stable,
    }
}

fn deopt_property(rng: &mut Rng) -> Workload {
    let addend = small_integer(rng, 20);
    Workload {
        name: "deopt-property",
        source: format!("'auxjit'.length + {addend}"),
        operations: 1,
        expected: Expected::Integer(6 + addend),
        code_size: CodeSize::Stable,
    }
}

// --- measurement -------------------------------------------------------------

#[derive(Debug)]
struct Stats {
    samples: Vec<f64>,
}

impl Stats {
    fn new(samples: Vec<f64>) -> Self {
        Self { samples }
    }

    fn median(&self) -> f64 {
        median(&self.samples)
    }

    fn mad(&self) -> f64 {
        median_absolute_deviation(&self.samples)
    }

    fn ops_per_sec(&self, operations: u64) -> f64 {
        let nanos = self.median().max(1.0);
        operations_as_f64(operations) * 1_000_000_000.0 / nanos
    }

    fn ops_per_sec_mad(&self, operations: u64) -> f64 {
        let scale = operations_as_f64(operations) * 1_000_000_000.0;
        let rates: Vec<f64> = self
            .samples
            .iter()
            .map(|sample| scale / sample.max(1.0))
            .collect();
        median_absolute_deviation(&rates)
    }
}

fn median(samples: &[f64]) -> f64 {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let middle = sorted.len() / 2;
    if sorted.len().is_multiple_of(2) && middle > 0 {
        f64::midpoint(sorted[middle - 1], sorted[middle])
    } else {
        sorted.get(middle).copied().unwrap_or(0.0)
    }
}

fn median_absolute_deviation(samples: &[f64]) -> f64 {
    let center = median(samples);
    let deviations: Vec<f64> = samples
        .iter()
        .map(|sample| (sample - center).abs())
        .collect();
    median(&deviations)
}

#[allow(clippy::cast_precision_loss)]
fn operations_as_f64(operations: u64) -> f64 {
    operations as f64
}

#[allow(clippy::cast_precision_loss)]
fn integer_as_f64(value: i64) -> f64 {
    value as f64
}

#[allow(clippy::cast_precision_loss)]
fn nanoseconds(duration: Duration) -> f64 {
    duration.as_nanos() as f64
}

#[allow(clippy::cast_precision_loss)]
fn ratio(part: usize, whole: usize) -> f64 {
    if whole == 0 {
        return 0.0;
    }
    part as f64 / whole as f64
}

#[derive(Debug)]
struct Ticker {
    clock: Clock,
    step: u64,
}

impl Ticker {
    fn new(clock: Clock) -> Self {
        Self { clock, step: 0 }
    }

    fn time<T>(
        &mut self,
        salt: u64,
        mut operation: impl FnMut() -> Result<T, BenchError>,
    ) -> Result<(T, f64), BenchError> {
        match self.clock {
            Clock::Process => {
                let started = Instant::now();
                let value = operation()?;
                Ok((value, nanoseconds(started.elapsed())))
            }
            Clock::Virtual => {
                let value = operation()?;
                self.step = self.step.wrapping_add(1);
                Ok((value, virtual_nanoseconds(salt, self.step)))
            }
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn virtual_nanoseconds(salt: u64, step: u64) -> f64 {
    // Synthetic 1-10 us samples. Virtual clock mode exists so a run is
    // byte-identical; these numbers are never performance evidence.
    let mixed = mix64(salt ^ step.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    1_000.0 + (mixed % 9_000) as f64
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JitState {
    Emitted,
    Deopt,
}

impl JitState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Emitted => "emitted",
            Self::Deopt => "deopt",
        }
    }
}

#[derive(Debug)]
struct WorkloadReport {
    workload: Workload,
    state: JitState,
    code_size_bytes: Option<usize>,
    compile: Stats,
    tier0: Stats,
    tier1: Stats,
    deopts: usize,
}

#[derive(Debug)]
struct Report {
    clock: Clock,
    seed: u64,
    iterations: usize,
    warmup: usize,
    workloads: Vec<WorkloadReport>,
}

fn measure(options: &Options) -> Result<Report, BenchError> {
    let mut ticker = Ticker::new(options.clock);
    let mut reports = Vec::new();
    for workload in workloads(options.seed) {
        reports.push(measure_workload(workload, options, &mut ticker)?);
    }
    Ok(Report {
        clock: options.clock,
        seed: options.seed,
        iterations: options.iterations,
        warmup: options.warmup,
        workloads: reports,
    })
}

fn measure_workload(
    workload: Workload,
    options: &Options,
    ticker: &mut Ticker,
) -> Result<WorkloadReport, BenchError> {
    let tier0 = measure_tier0(&workload, options, ticker)?;
    let (state, code_size_bytes, compile) = measure_compile(&workload, options, ticker)?;
    let (tier1, deopts) = measure_tiered(&workload, options, ticker, state)?;
    Ok(WorkloadReport {
        workload,
        state,
        code_size_bytes,
        compile,
        tier0,
        tier1,
        deopts,
    })
}

fn interpreter_cage() -> GcConfig {
    // Same cage as `ae_jit`'s Tier 0 fallback, so both interpreter paths run
    // under the same heap budget.
    GcConfig {
        reserved_bytes: 64 * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 2,
    }
}

fn measure_tier0(
    workload: &Workload,
    options: &Options,
    ticker: &mut Ticker,
) -> Result<Stats, BenchError> {
    let salt = salt(workload.name, TIER0_SALT);
    let mut samples = Vec::with_capacity(options.iterations);
    for _ in 0..options.iterations {
        // Linking is append-only, so a reused realm grows its bytecode on every
        // eval and later samples would be slower. A fresh realm per sample keeps
        // the sample independent of the iteration count. Bootstrap and a warm-up
        // eval of the same source are outside the timed region so the sample is
        // steady-state interpretation, not first-eval cold start.
        let mut realm = Realm::with_config(interpreter_cage())
            .map_err(|error| BenchError::Vm(error.to_string()))?;
        let warm = realm
            .eval(&workload.source)
            .map(|outcome| outcome.value)
            .map_err(|error| BenchError::Vm(error.to_string()))?;
        verify_tier0(workload, &warm)?;
        let (completion, elapsed) = ticker.time(salt, || {
            realm
                .eval(&workload.source)
                .map(|outcome| outcome.value)
                .map_err(|error| BenchError::Vm(error.to_string()))
        })?;
        verify_tier0(workload, &completion)?;
        samples.push(elapsed);
    }
    Ok(Stats::new(samples))
}

fn measure_compile(
    workload: &Workload,
    options: &Options,
    ticker: &mut Ticker,
) -> Result<(JitState, Option<usize>, Stats), BenchError> {
    let salt = salt(workload.name, COMPILE_SALT);
    let mut state = None;
    let mut code_size = None;
    let mut samples = Vec::with_capacity(options.iterations);
    for index in 0..options.iterations + options.warmup {
        let (emitted, elapsed) = ticker.time(salt, || {
            ae_jit::emit(&workload.source).map_err(|error| BenchError::Jit(error.to_string()))
        })?;
        let attempt = if emitted.is_some() {
            JitState::Emitted
        } else {
            JitState::Deopt
        };
        state = Some(match state {
            None => attempt,
            Some(existing) if existing == attempt => existing,
            Some(_) => {
                return Err(BenchError::UnstableTier {
                    workload: workload.name,
                });
            }
        });
        if let Some(leaf) = emitted {
            let size = leaf.code.bytes().len();
            if workload.code_size == CodeSize::Stable {
                code_size = Some(match code_size {
                    None => size,
                    Some(existing) if existing == size => existing,
                    Some(_) => {
                        return Err(BenchError::UnstableCodeSize {
                            workload: workload.name,
                        });
                    }
                });
            }
        }
        if index >= options.warmup {
            samples.push(elapsed);
        }
    }
    let state = state.ok_or(BenchError::UnstableTier {
        workload: workload.name,
    })?;
    Ok((state, code_size, Stats::new(samples)))
}

fn measure_tiered(
    workload: &Workload,
    options: &Options,
    ticker: &mut Ticker,
    state: JitState,
) -> Result<(Stats, usize), BenchError> {
    let salt = salt(workload.name, TIER1_SALT);
    let mut samples = Vec::with_capacity(options.iterations);
    let mut deopts = 0;
    for index in 0..options.iterations + options.warmup {
        let (outcome, elapsed) = ticker.time(salt, || {
            ae_jit::eval(&workload.source).map_err(|error| BenchError::Jit(error.to_string()))
        })?;
        let deoptimized = match outcome {
            ae_jit::Outcome::Emitted { value, .. } => {
                verify_emitted(workload, value)?;
                false
            }
            ae_jit::Outcome::Deoptimized { value } => {
                verify_tier0(workload, &value)?;
                true
            }
        };
        let outcome_state = if deoptimized {
            JitState::Deopt
        } else {
            JitState::Emitted
        };
        if outcome_state != state {
            return Err(BenchError::UnstableTier {
                workload: workload.name,
            });
        }
        if index >= options.warmup {
            if deoptimized {
                deopts += 1;
            }
            samples.push(elapsed);
        }
    }
    Ok((Stats::new(samples), deopts))
}

fn verify_tier0(workload: &Workload, completion: &str) -> Result<(), BenchError> {
    let matches = match workload.expected {
        Expected::Integer(expected) => completion
            .parse::<i64>()
            .is_ok_and(|parsed| parsed == expected),
        Expected::Number(expected) => completion
            .parse::<f64>()
            .is_ok_and(|parsed| parsed.to_bits() == expected.to_bits()),
    };
    if matches {
        Ok(())
    } else {
        Err(BenchError::Oracle {
            workload: workload.name,
            detail: format!(
                "Tier 0 returned '{completion}', expected {}",
                workload.expected.text()
            ),
        })
    }
}

fn verify_emitted(workload: &Workload, value: u64) -> Result<(), BenchError> {
    let matches = match workload.expected {
        Expected::Integer(expected) => value == expected.cast_unsigned(),
        Expected::Number(expected) => {
            integer_as_f64(value.cast_signed()).to_bits() == expected.to_bits()
                || f64::from_bits(value).to_bits() == expected.to_bits()
        }
    };
    if matches {
        Ok(())
    } else {
        Err(BenchError::Oracle {
            workload: workload.name,
            detail: format!(
                "Tier 1 returned {value:#x}, expected {}",
                workload.expected.text()
            ),
        })
    }
}

fn salt(name: &str, pipeline: u64) -> u64 {
    let mut hash = 0xCBF2_9CE4_8422_2325;
    for byte in name.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash ^ pipeline
}

// --- stable JSON -------------------------------------------------------------

fn report_json(report: &Report) -> String {
    let mut root = BTreeMap::new();
    root.insert("schema".to_owned(), JsonValue::String(SCHEMA.to_owned()));
    root.insert(
        "engine".to_owned(),
        JsonValue::String("aux-engine".to_owned()),
    );
    root.insert(
        "clock".to_owned(),
        JsonValue::String(report.clock.as_str().to_owned()),
    );
    root.insert("seed".to_owned(), json_u64(report.seed));
    root.insert("iterations".to_owned(), json_usize(report.iterations));
    root.insert("warmup".to_owned(), json_usize(report.warmup));
    root.insert("method".to_owned(), method_json());
    root.insert(
        "workloads".to_owned(),
        JsonValue::Array(report.workloads.iter().map(workload_json).collect()),
    );
    root.insert("tier_split".to_owned(), tier_split_json(report));
    root.insert("deopt".to_owned(), deopt_json(report));
    format!("{}\n", to_json_string_pretty(&JsonValue::Object(root)))
}

fn method_json() -> JsonValue {
    let mut method = BTreeMap::new();
    method.insert(
        "tier0".to_owned(),
        JsonValue::String(METHOD_TIER0.to_owned()),
    );
    method.insert(
        "tier1".to_owned(),
        JsonValue::String(METHOD_TIER1.to_owned()),
    );
    method.insert(
        "compile".to_owned(),
        JsonValue::String(METHOD_COMPILE.to_owned()),
    );
    method.insert(
        "deopt".to_owned(),
        JsonValue::String(METHOD_DEOPT.to_owned()),
    );
    method.insert(
        "operations".to_owned(),
        JsonValue::String(METHOD_OPERATIONS.to_owned()),
    );
    method.insert(
        "code_size".to_owned(),
        JsonValue::String(METHOD_CODE_SIZE.to_owned()),
    );
    method.insert(
        "clock".to_owned(),
        JsonValue::String(METHOD_CLOCK.to_owned()),
    );
    JsonValue::Object(method)
}

fn workload_json(report: &WorkloadReport) -> JsonValue {
    let mut row = BTreeMap::new();
    row.insert(
        "name".to_owned(),
        JsonValue::String(report.workload.name.to_owned()),
    );
    row.insert(
        "source".to_owned(),
        JsonValue::String(report.workload.source.clone()),
    );
    row.insert(
        "operations".to_owned(),
        json_u64(report.workload.operations),
    );
    row.insert(
        "expected".to_owned(),
        JsonValue::Object(BTreeMap::from([
            (
                "kind".to_owned(),
                JsonValue::String(report.workload.expected.kind().to_owned()),
            ),
            (
                "value".to_owned(),
                JsonValue::String(report.workload.expected.text()),
            ),
        ])),
    );
    row.insert("jit".to_owned(), jit_json(report));
    row.insert(
        "tier0".to_owned(),
        tier0_json(&report.tier0, report.workload.operations),
    );
    row.insert(
        "tier1".to_owned(),
        match report.state {
            JitState::Emitted => {
                JsonValue::Object(throughput_json(&report.tier1, report.workload.operations))
            }
            JitState::Deopt => JsonValue::Null,
        },
    );
    JsonValue::Object(row)
}

fn jit_json(report: &WorkloadReport) -> JsonValue {
    let code_size_state = match (report.state, report.workload.code_size) {
        (JitState::Deopt, _) => "none",
        (JitState::Emitted, CodeSize::Stable) => "stable",
        (JitState::Emitted, CodeSize::Blinded) => "blinded",
    };
    let mut jit = BTreeMap::new();
    jit.insert(
        "state".to_owned(),
        JsonValue::String(report.state.as_str().to_owned()),
    );
    jit.insert(
        "code_size_state".to_owned(),
        JsonValue::String(code_size_state.to_owned()),
    );
    jit.insert(
        "code_size_bytes".to_owned(),
        report.code_size_bytes.map_or(JsonValue::Null, json_usize),
    );
    jit.insert(
        "compile".to_owned(),
        JsonValue::Object(stats_json(&report.compile)),
    );
    jit.insert("deopts".to_owned(), json_usize(report.deopts));
    jit.insert(
        "deopt_rate".to_owned(),
        JsonValue::Number(ratio(report.deopts, report.tier1.samples.len())),
    );
    JsonValue::Object(jit)
}

fn stats_json(stats: &Stats) -> BTreeMap<String, JsonValue> {
    BTreeMap::from([
        ("samples".to_owned(), json_usize(stats.samples.len())),
        ("median_ns".to_owned(), JsonValue::Number(stats.median())),
        ("mad_ns".to_owned(), JsonValue::Number(stats.mad())),
    ])
}

fn throughput_json(stats: &Stats, operations: u64) -> BTreeMap<String, JsonValue> {
    let mut row = stats_json(stats);
    row.insert(
        "ops_per_sec".to_owned(),
        JsonValue::Number(stats.ops_per_sec(operations)),
    );
    row.insert(
        "ops_per_sec_mad".to_owned(),
        JsonValue::Number(stats.ops_per_sec_mad(operations)),
    );
    row
}

fn tier0_json(stats: &Stats, operations: u64) -> JsonValue {
    JsonValue::Object(throughput_json(stats, operations))
}

fn tier_split_json(report: &Report) -> JsonValue {
    let emitted = report
        .workloads
        .iter()
        .filter(|workload| workload.state == JitState::Emitted)
        .count();
    let deopt = report.workloads.len() - emitted;
    let evaluations: usize = report
        .workloads
        .iter()
        .map(|workload| workload.tier1.samples.len())
        .sum();
    let tier0: usize = report
        .workloads
        .iter()
        .map(|workload| workload.deopts)
        .sum();
    JsonValue::Object(BTreeMap::from([
        (
            "workloads".to_owned(),
            JsonValue::Object(BTreeMap::from([
                ("emitted".to_owned(), json_usize(emitted)),
                ("deopt".to_owned(), json_usize(deopt)),
            ])),
        ),
        (
            "evaluations".to_owned(),
            JsonValue::Object(BTreeMap::from([
                ("tier0".to_owned(), json_usize(tier0)),
                ("tier1".to_owned(), json_usize(evaluations - tier0)),
            ])),
        ),
    ]))
}

fn deopt_json(report: &Report) -> JsonValue {
    let evaluations: usize = report
        .workloads
        .iter()
        .map(|workload| workload.tier1.samples.len())
        .sum();
    let count: usize = report
        .workloads
        .iter()
        .map(|workload| workload.deopts)
        .sum();
    JsonValue::Object(BTreeMap::from([
        ("evaluations".to_owned(), json_usize(evaluations)),
        ("count".to_owned(), json_usize(count)),
        (
            "rate".to_owned(),
            JsonValue::Number(ratio(count, evaluations)),
        ),
    ]))
}

#[allow(clippy::cast_precision_loss)]
fn json_u64(value: u64) -> JsonValue {
    JsonValue::Number(value as f64)
}

#[allow(clippy::cast_precision_loss)]
fn json_usize(value: usize) -> JsonValue {
    JsonValue::Number(value as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_ITERATIONS: usize = 3;
    const TEST_WARMUP: usize = 1;

    fn test_options(clock: Clock) -> Options {
        Options {
            out: None,
            seed: DEFAULT_SEED,
            iterations: TEST_ITERATIONS,
            warmup: TEST_WARMUP,
            clock,
        }
    }

    fn jit_is_available() -> bool {
        ae_jit::emit("1 + 2").is_ok()
    }

    fn object_keys(value: &JsonValue) -> Vec<&str> {
        value
            .as_object()
            .map(|map| map.keys().map(String::as_str).collect())
            .unwrap_or_default()
    }

    fn member<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
        value.get(key).unwrap_or(&JsonValue::Null)
    }

    fn parsed(json: &str) -> JsonValue {
        ae_specgen::parse_json(json).unwrap_or(JsonValue::Null)
    }

    fn scrub_timing(value: &mut JsonValue) {
        match value {
            JsonValue::Object(map) => {
                for (key, child) in map.iter_mut() {
                    if matches!(
                        key.as_str(),
                        "median_ns" | "mad_ns" | "ops_per_sec" | "ops_per_sec_mad"
                    ) {
                        *child = JsonValue::Number(0.0);
                    } else {
                        scrub_timing(child);
                    }
                }
            }
            JsonValue::Array(items) => {
                for item in items {
                    scrub_timing(item);
                }
            }
            _ => {}
        }
    }

    #[allow(clippy::cast_possible_truncation)]
    fn count(value: usize) -> u64 {
        value as u64
    }

    fn reported_schema(root: &JsonValue) {
        assert_eq!(
            object_keys(root),
            vec![
                "clock",
                "deopt",
                "engine",
                "iterations",
                "method",
                "schema",
                "seed",
                "tier_split",
                "warmup",
                "workloads",
            ]
        );
        assert_eq!(root.get("schema").and_then(JsonValue::as_str), Some(SCHEMA));
        assert_eq!(
            root.get("engine").and_then(JsonValue::as_str),
            Some("aux-engine")
        );
        assert_eq!(
            object_keys(member(root, "method")),
            vec![
                "clock",
                "code_size",
                "compile",
                "deopt",
                "operations",
                "tier0",
                "tier1"
            ]
        );
        assert_eq!(
            object_keys(member(root, "tier_split")),
            vec!["evaluations", "workloads"]
        );
        assert_eq!(
            object_keys(member(member(root, "tier_split"), "workloads")),
            vec!["deopt", "emitted"]
        );
        assert_eq!(
            object_keys(member(member(root, "tier_split"), "evaluations")),
            vec!["tier0", "tier1"]
        );
        assert_eq!(
            object_keys(member(root, "deopt")),
            vec!["count", "evaluations", "rate"]
        );
    }

    fn reported_workload_schema(workload: &JsonValue) {
        assert_eq!(
            object_keys(workload),
            vec![
                "expected",
                "jit",
                "name",
                "operations",
                "source",
                "tier0",
                "tier1"
            ]
        );
        assert_eq!(
            object_keys(member(workload, "expected")),
            vec!["kind", "value"]
        );
        assert_eq!(
            object_keys(member(workload, "jit")),
            vec![
                "code_size_bytes",
                "code_size_state",
                "compile",
                "deopt_rate",
                "deopts",
                "state"
            ]
        );
        assert_eq!(
            object_keys(member(member(workload, "jit"), "compile")),
            vec!["mad_ns", "median_ns", "samples"]
        );
        assert_eq!(
            object_keys(member(workload, "tier0")),
            vec![
                "mad_ns",
                "median_ns",
                "ops_per_sec",
                "ops_per_sec_mad",
                "samples"
            ]
        );
        let tier1 = member(workload, "tier1");
        if tier1.is_null() {
            assert_eq!(
                member(member(workload, "jit"), "state").as_str(),
                Some("deopt")
            );
        } else {
            assert_eq!(
                object_keys(tier1),
                vec![
                    "mad_ns",
                    "median_ns",
                    "ops_per_sec",
                    "ops_per_sec_mad",
                    "samples"
                ]
            );
        }
    }

    #[test]
    fn median_and_mad_are_robust() {
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&[4.0, 1.0, 2.0, 3.0]), 2.5);
        assert_eq!(median(&[]), 0.0);
        assert_eq!(median_absolute_deviation(&[1.0, 2.0, 3.0]), 1.0);
        let stats = Stats::new(vec![1_000.0, 1_000.0, 1_000.0]);
        assert_eq!(stats.ops_per_sec(5), 5_000_000.0);
        assert_eq!(stats.ops_per_sec_mad(5), 0.0);
    }

    #[test]
    fn seeded_workloads_are_deterministic() {
        assert_eq!(workloads(DEFAULT_SEED), workloads(DEFAULT_SEED));
        assert_ne!(workloads(DEFAULT_SEED), workloads(DEFAULT_SEED + 1));
        let names: Vec<&str> = workloads(DEFAULT_SEED)
            .iter()
            .map(|workload| workload.name)
            .collect();
        assert_eq!(
            names,
            vec![
                "int-add-mul",
                "int-bitwise",
                "int-wide",
                "f64-add-mul",
                "f64-div",
                "f64-rem",
                "deopt-call",
                "deopt-loop",
                "deopt-property",
            ]
        );
    }

    #[test]
    fn options_parse_and_validate() {
        let args: Vec<String> = [
            "jit_bench",
            "--seed",
            "7",
            "--iterations",
            "5",
            "--warmup",
            "2",
            "--clock",
            "virtual",
            "--out",
            "report.json",
        ]
        .iter()
        .map(|value| (*value).to_owned())
        .collect();
        let options = parse_options(&args).unwrap_or_default();
        assert_eq!(options.seed, 7);
        assert_eq!(options.iterations, 5);
        assert_eq!(options.warmup, 2);
        assert_eq!(options.clock, Clock::Virtual);
        assert!(options.out.is_some());
        assert!(parse_options(&["jit_bench".to_owned()]).is_ok());
        let zero = [
            "jit_bench".to_owned(),
            "--iterations".to_owned(),
            "0".to_owned(),
        ];
        assert!(parse_options(&zero).is_err());
        let bad_clock = [
            "jit_bench".to_owned(),
            "--clock".to_owned(),
            "wall".to_owned(),
        ];
        assert!(parse_options(&bad_clock).is_err());
    }

    #[test]
    fn code_sizes_hold_across_seeds() -> Result<(), BenchError> {
        for seed in 0..32 {
            for workload in workloads(seed) {
                let mut sizes = Vec::new();
                let mut emitted = 0;
                for _ in 0..3 {
                    match ae_jit::emit(&workload.source) {
                        Ok(Some(leaf)) => {
                            emitted += 1;
                            sizes.push(leaf.code.bytes().len());
                        }
                        Ok(None) => {}
                        Err(error) => {
                            return Err(BenchError::Jit(error.to_string()));
                        }
                    }
                }
                match workload.code_size {
                    CodeSize::Blinded => {
                        assert_eq!(emitted, 3, "{} should emit", workload.name);
                    }
                    CodeSize::Stable if workload.name.starts_with("deopt-") => {
                        assert_eq!(emitted, 0, "{} should deopt", workload.name);
                    }
                    CodeSize::Stable => {
                        assert_eq!(emitted, 3, "{} should emit", workload.name);
                        assert!(
                            sizes.windows(2).all(|pair| pair[0] == pair[1]),
                            "{} emitted unstable code sizes {sizes:?}",
                            workload.name
                        );
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn schema_is_pinned() -> Result<(), BenchError> {
        if !jit_is_available() {
            return Ok(());
        }
        let report = measure(&test_options(Clock::Virtual))?;
        let root = parsed(&report_json(&report));
        reported_schema(&root);
        assert_eq!(
            root.get("clock").and_then(JsonValue::as_str),
            Some("virtual")
        );
        assert_eq!(
            root.get("seed").and_then(JsonValue::as_u64),
            Some(DEFAULT_SEED)
        );
        assert_eq!(
            root.get("iterations").and_then(JsonValue::as_u64),
            Some(count(TEST_ITERATIONS))
        );
        assert_eq!(
            root.get("warmup").and_then(JsonValue::as_u64),
            Some(count(TEST_WARMUP))
        );
        let workloads = member(&root, "workloads").as_array().unwrap_or_default();
        assert_eq!(workloads.len(), 9);
        for workload in workloads {
            reported_workload_schema(workload);
            let name = workload.get("name").and_then(JsonValue::as_str);
            let expected_state =
                if matches!(name, Some("deopt-call" | "deopt-loop" | "deopt-property")) {
                    "deopt"
                } else {
                    "emitted"
                };
            assert_eq!(
                member(member(workload, "jit"), "state").as_str(),
                Some(expected_state)
            );
        }
        Ok(())
    }

    #[test]
    fn virtual_clock_runs_are_byte_identical() -> Result<(), BenchError> {
        if !jit_is_available() {
            return Ok(());
        }
        let options = test_options(Clock::Virtual);
        let first = report_json(&measure(&options)?);
        let second = report_json(&measure(&options)?);
        assert_eq!(first, second);
        Ok(())
    }

    #[test]
    fn process_clock_differs_only_in_timing() -> Result<(), BenchError> {
        if !jit_is_available() {
            return Ok(());
        }
        let options = test_options(Clock::Process);
        let mut first = parsed(&report_json(&measure(&options)?));
        let mut second = parsed(&report_json(&measure(&options)?));
        scrub_timing(&mut first);
        scrub_timing(&mut second);
        assert_eq!(first, second);
        Ok(())
    }

    #[test]
    fn tier_split_matches_measured_deopts() -> Result<(), BenchError> {
        if !jit_is_available() {
            return Ok(());
        }
        let report = measure(&test_options(Clock::Virtual))?;
        let mut emitted = 0;
        let mut deopt_workloads = 0;
        let mut total_evaluations = 0;
        let mut total_deopts = 0;
        for workload in &report.workloads {
            total_evaluations += workload.tier1.samples.len();
            total_deopts += workload.deopts;
            assert_eq!(workload.tier0.samples.len(), TEST_ITERATIONS);
            assert_eq!(workload.tier1.samples.len(), TEST_ITERATIONS);
            assert_eq!(workload.compile.samples.len(), TEST_ITERATIONS);
            match workload.state {
                JitState::Emitted => {
                    emitted += 1;
                    assert_eq!(workload.deopts, 0);
                    match workload.workload.code_size {
                        CodeSize::Stable => assert!(workload.code_size_bytes.is_some()),
                        CodeSize::Blinded => assert!(workload.code_size_bytes.is_none()),
                    }
                }
                JitState::Deopt => {
                    deopt_workloads += 1;
                    assert_eq!(workload.deopts, TEST_ITERATIONS);
                    assert!(workload.code_size_bytes.is_none());
                }
            }
        }
        assert_eq!(emitted, 6);
        assert_eq!(deopt_workloads, 3);
        assert_eq!(total_deopts, deopt_workloads * TEST_ITERATIONS);
        assert_eq!(total_evaluations, emitted * TEST_ITERATIONS + total_deopts);

        let root = parsed(&report_json(&report));
        for workload in member(&root, "workloads").as_array().unwrap_or_default() {
            let deopt = member(member(workload, "jit"), "state").as_str() == Some("deopt");
            assert_eq!(member(workload, "tier1").is_null(), deopt);
            assert_eq!(
                member(member(workload, "jit"), "deopts").as_u64(),
                Some(if deopt { count(TEST_ITERATIONS) } else { 0 })
            );
            assert_eq!(
                member(member(workload, "jit"), "deopt_rate").as_f64(),
                Some(if deopt { 1.0 } else { 0.0 })
            );
        }
        let tier_split = member(&root, "tier_split");
        assert_eq!(
            member(member(tier_split, "workloads"), "emitted").as_u64(),
            Some(count(emitted))
        );
        assert_eq!(
            member(member(tier_split, "workloads"), "deopt").as_u64(),
            Some(count(deopt_workloads))
        );
        assert_eq!(
            member(member(tier_split, "evaluations"), "tier0").as_u64(),
            Some(count(total_deopts))
        );
        assert_eq!(
            member(member(tier_split, "evaluations"), "tier1").as_u64(),
            Some(count(total_evaluations - total_deopts))
        );
        assert_eq!(
            member(member(&root, "deopt"), "count").as_u64(),
            Some(count(total_deopts))
        );
        assert_eq!(
            member(member(&root, "deopt"), "evaluations").as_u64(),
            Some(count(total_evaluations))
        );
        Ok(())
    }

    #[test]
    fn blinded_leaf_reports_no_code_size() -> Result<(), BenchError> {
        if !jit_is_available() {
            return Ok(());
        }
        let report = measure(&test_options(Clock::Virtual))?;
        let wide = report
            .workloads
            .iter()
            .find(|workload| workload.workload.name == "int-wide");
        let Some(wide) = wide else {
            return Ok(());
        };
        assert_eq!(wide.state, JitState::Emitted);
        assert!(wide.code_size_bytes.is_none());
        Ok(())
    }
}
