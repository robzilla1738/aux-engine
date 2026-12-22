//! Test262 YAML frontmatter parsing and forced four-tier parity matrix execution.
//!
//! The harness never guesses where a corpus lives or silently substitutes an executor. Corpus
//! paths and the engine executor are explicit caller inputs. Test metadata follows the Test262
//! frontmatter format, and tier coverage follows Aux Engine SPEC §14 (4-tier execution) and
//! §24 (Test262 conformance gates).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use ae_specgen::{JsonValue, to_json_string_pretty};

/// Stack of one corpus worker. The two-mebibyte default aborted parallel
/// language runs.
const WORKER_STACK_BYTES: usize = 16 * 1024 * 1024;

/// Structured YAML value supported by the Test262 metadata parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum YamlValue {
    /// Missing or explicit null value.
    Null,
    /// Scalar text. YAML scalar type coercion is intentionally not applied because Test262
    /// metadata fields have an externally defined schema.
    Scalar(String),
    /// Ordered sequence.
    Sequence(Vec<YamlValue>),
    /// String-keyed mapping.
    Mapping(BTreeMap<String, YamlValue>),
}

/// YAML parse error with source line information.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YamlError {
    /// One-based source line.
    pub line: usize,
    /// Human-readable diagnostic.
    pub message: String,
}

impl fmt::Display for YamlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "YAML error at line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for YamlError {}

/// Parsed Test262 negative expectation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NegativeExpectation {
    /// Expected failure phase (`parse`, `resolution`, or `runtime` in current Test262).
    pub phase: String,
    /// Expected ECMAScript error type name.
    pub error_type: String,
}

/// Parsed Test262 YAML frontmatter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Test262FrontMatter {
    /// Required-or-optional human description exactly as authored.
    pub description: Option<String>,
    /// Normative explanatory information block.
    pub info: Option<String>,
    /// Harness include files.
    pub includes: Vec<String>,
    /// Execution mode flags.
    pub flags: BTreeSet<String>,
    /// Required ECMAScript proposal/features.
    pub features: BTreeSet<String>,
    /// Negative test expectation.
    pub negative: Option<NegativeExpectation>,
    /// Additional metadata fields retained in structured form for forward compatibility.
    pub additional_fields: BTreeMap<String, YamlValue>,
}

/// A fully loaded Test262 case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Test262Case {
    /// Stable corpus-relative identifier using `/` separators.
    pub test_id: String,
    /// Explicit path from which the case was loaded.
    pub path: PathBuf,
    /// Complete JavaScript source text.
    pub source: String,
    /// Parsed YAML frontmatter.
    pub metadata: Test262FrontMatter,
}

/// Aux Engine JavaScript execution tier forced by the parity matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Test262Tier {
    /// Tier 0 bytecode interpreter.
    Tier0Interpreter,
    /// Tier 1 baseline template JIT.
    Tier1BaselineJit,
    /// Tier 2 fast optimizing SSA JIT.
    Tier2FastOptimizingJit,
    /// Tier 3 peak optimizing compiler.
    Tier3PeakOptimizingCompiler,
}

impl Test262Tier {
    /// All four tiers in mandated execution order.
    pub const ALL: [Self; 4] = [
        Self::Tier0Interpreter,
        Self::Tier1BaselineJit,
        Self::Tier2FastOptimizingJit,
        Self::Tier3PeakOptimizingCompiler,
    ];

    /// Stable lowercase report label.
    #[must_use]
    pub const fn report_label(self) -> &'static str {
        match self {
            Self::Tier0Interpreter => "tier0-interpreter",
            Self::Tier1BaselineJit => "tier1-baseline-jit",
            Self::Tier2FastOptimizingJit => "tier2-fast-optimizing-jit",
            Self::Tier3PeakOptimizingCompiler => "tier3-peak-optimizing-compiler",
        }
    }
}

/// Tier 1 baseline-JIT evidence reported alongside a parity cell.
///
/// A Tier 1 cell is real evidence only when compiled machine code ran: either
/// `ae-jit` ran a whole-entry leaf or a guarded function return
/// ([`Test262BaselineState::Emitted`]) or the interpreter entered a compiled
/// loop body through loop OSR ([`Test262BaselineState::Osr`]). A deoptimized,
/// unattemptable, or unreported case never counts as a pass, and installing a
/// compiler is not evidence: the case must report compiled entries that
/// actually executed. Spec: SPEC.md §14 (forced four-tier execution, loop OSR)
/// and §24 (Test262 gates).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Test262BaselineState {
    /// The adapter did not report a baseline attempt for this cell.
    #[default]
    Unreported,
    /// Tier 1 executed a whole-entry leaf or a guarded return template.
    Emitted,
    /// Tier 1 executed at least one loop body as compiled machine code.
    Osr,
    /// Tier 1 parsed and compiled the case but published no code that ran.
    Deoptimized,
    /// Tier 1 could not attempt the case (module, async, parse, host capability).
    Unavailable,
}

/// Loop-OSR evidence reported by an adapter for one cell.
///
/// This is the observable half of [`Test262BaselineState::Osr`]: a compiler was
/// installed, and the interpreter reported how much of the case ran as compiled
/// code. [`Self::executed_compiled`] is the only predicate that may turn this
/// into a Tier 1 pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Test262OsrObservation {
    /// Loop bodies the compiler accepted, whether or not they were entered.
    pub compiled_loops: u64,
    /// Times a compiled loop body was entered and ran to its backedge.
    pub compiled_entries: u64,
    /// Compiled iterations that executed machine code.
    pub compiled_iterations: u64,
    /// Compiled iterations decoded in safe Rust because the host has no
    /// executable JIT page. Nonzero means no machine code ran.
    pub emulated_iterations: u64,
    /// Times a compiled body returned to the interpreter at run time.
    pub deopts: u64,
    /// Coarse compile-time refusal categories, one entry per refused loop.
    pub refusals: Vec<&'static str>,
}

impl Test262OsrObservation {
    /// Whether at least one loop body actually ran as compiled machine code.
    ///
    /// `compiled_entries` and `compiled_iterations` are incremented together
    /// today; requiring both keeps the claim true if they ever diverge.
    #[must_use]
    pub const fn executed_compiled(&self) -> bool {
        self.compiled_entries > 0 && self.compiled_iterations > 0 && self.emulated_iterations == 0
    }
}

/// Canonical JavaScript completion classification supplied by an engine adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsCompletion {
    /// Evaluation completed normally.
    Normal,
    /// Runtime completion threw an exception.
    Throw {
        /// Canonical ECMAScript error type or thrown-value class.
        error_type: String,
        /// Optional diagnostic text.
        message: Option<String>,
    },
    /// Parse/early error completion.
    ParseError {
        /// Canonical ECMAScript error type.
        error_type: String,
        /// Optional diagnostic text.
        message: Option<String>,
    },
    /// Module resolution error completion.
    ResolutionError {
        /// Canonical ECMAScript error type.
        error_type: String,
        /// Optional diagnostic text.
        message: Option<String>,
    },
}

/// Infrastructure failure while executing one test in one tier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Test262ExecutionError {
    /// Human-readable harness diagnostic.
    pub message: String,
}

impl fmt::Display for Test262ExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Test262 executor error: {}", self.message)
    }
}

impl std::error::Error for Test262ExecutionError {}

/// Engine adapter invoked by the parity matrix.
///
/// The adapter owns harness prelude injection, module/raw/strict flags, include resolution, and
/// realm construction. `ae-testing` does not silently approximate JavaScript execution.
pub trait Test262Executor {
    /// Executes `case` with exactly one compilation tier forced on.
    ///
    /// # Errors
    /// Returns [`Test262ExecutionError`] only for harness/infrastructure failure. JavaScript
    /// exceptions and parse errors are represented in [`JsCompletion`].
    fn execute(
        &self,
        tier: Test262Tier,
        case: &Test262Case,
    ) -> Result<JsCompletion, Test262ExecutionError>;

    /// Executes `case` and reports the Tier 1 baseline publication state.
    ///
    /// The default forwards to [`Test262Executor::execute`] and reports
    /// [`Test262BaselineState::Unreported`]. Because a Tier 1 pass requires the
    /// [`Test262BaselineState::Emitted`] state, an adapter that cannot report one
    /// produces no Tier 1 passes: "we cannot tell whether a leaf emitted" is not
    /// evidence that one did.
    fn execute_detailed(&self, tier: Test262Tier, case: &Test262Case) -> Test262TierRun {
        Test262TierRun {
            baseline: Test262BaselineState::Unreported,
            osr: None,
            variants: Vec::new(),
            outcome: self.execute(tier, case),
        }
    }
}

/// One guard exit recorded during a Test262 strictness-variant run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Test262BailoutTrace {
    /// Linked function index whose frame bailed out.
    pub function: u32,
    /// Bytecode `pc` Tier 0 resumed at.
    pub pc: u32,
    /// Human-readable typed bailout reason.
    pub reason: String,
}

/// Per-region trace for one compiled region installed during a variant run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Test262RegionTrace {
    /// Program-local bytecode function index.
    pub function: u32,
    /// Source-level function name, when present.
    pub function_name: Option<String>,
    /// First bytecode `pc` replaced by this region.
    pub start_pc: u32,
    /// Bytecode `pc` resumed upon region completion.
    pub return_pc: u32,
    /// Native entry attempts at `(function, start_pc)`.
    pub entries: u32,
    /// Native completions that returned normally to `return_pc`.
    pub completed: u32,
    /// Guard exits observed on this region, in execution order.
    pub bailouts: Vec<Test262BailoutTrace>,
}

/// Compile-time refusal recorded for one function in a variant run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Test262FunctionRefusalTrace {
    /// Program-local bytecode function index.
    pub function: u32,
    /// Source-level function name, when present.
    pub function_name: Option<String>,
    /// Human-readable typed refusal reason.
    pub reason: String,
}

/// Execution trace for one strictness variant (`sloppy` or `strict`) of a Test262 case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Test262VariantTrace {
    /// `true` for the `"use strict"` variant, `false` for the sloppy/raw variant.
    pub strict: bool,
    /// Publication/execution state observed for this variant.
    pub baseline: Test262BaselineState,
    /// Installed compiled regions and their entry/bailout/return counts.
    pub regions: Vec<Test262RegionTrace>,
    /// Functions refused at compile time in this variant.
    pub refusals: Vec<Test262FunctionRefusalTrace>,
    /// Loop-OSR compiled body entries observed in this variant.
    pub osr_entries: u64,
    /// Loop-OSR native machine-code iterations observed in this variant.
    pub osr_iterations: u64,
}

/// Detailed per-tier execution result consumed by the parity matrix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Test262TierRun {
    /// Tier 1 baseline publication state, when the adapter can report one.
    pub baseline: Test262BaselineState,
    /// Loop-OSR evidence, present when the adapter attempted a compiled loop body.
    pub osr: Option<Test262OsrObservation>,
    /// Per-variant compilation, native entry, guard-exit, and return traces.
    pub variants: Vec<Test262VariantTrace>,
    /// Completed JavaScript outcome, or an explicit harness error.
    pub outcome: Result<JsCompletion, Test262ExecutionError>,
}

/// Per-tier matrix cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Test262TierCell {
    /// Completed JavaScript outcome, or an explicit harness error string.
    pub outcome: Result<JsCompletion, String>,
    /// Whether the completed outcome satisfies the Test262 metadata expectation.
    pub expectation_passed: bool,
    /// Whether the JavaScript completion itself satisfied metadata, independent
    /// of whether a compiled tier actually executed compiled code.
    pub completion_passed: bool,
    /// Tier 1 baseline publication state reported by the adapter.
    pub baseline: Test262BaselineState,
    /// Loop-OSR evidence reported by the adapter.
    pub osr: Option<Test262OsrObservation>,
    /// Per-variant compilation, native entry, guard-exit, and return traces.
    pub variants: Vec<Test262VariantTrace>,
}

/// Row for one Test262 case across all four tiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Test262CaseMatrix {
    /// Stable test identifier.
    pub test_id: String,
    /// One cell for every tier in [`Test262Tier::ALL`].
    pub cells: BTreeMap<Test262Tier, Test262TierCell>,
    /// Whether all four tiers produced identical successful completion values.
    pub completions_parity: bool,
}

/// Orthogonal outcome partition for honest tier accounting (`JS-04`).
///
/// `correct + wrong + not_compiled + not_run == total`. Native execution is
/// tracked independently via `native_entered = native_correct + native_wrong +
/// native_error` so entering native code is never conflated with returning a
/// correct result.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Test262TierAccounting {
    /// Ran, satisfied tier execution rules, and matched Test262 metadata.
    pub correct: u64,
    /// Ran and produced a completion violating Test262 metadata, regardless of
    /// whether native code ran.
    pub wrong: u64,
    /// Ran and matched Test262 metadata without entering native code (fallback).
    pub not_compiled: u64,
    /// Did not produce a JavaScript completion (unavailable, refused, or error).
    pub not_run: u64,
    /// Cells where compiled native code actually executed.
    pub native_entered: u64,
    /// Native-executed cells whose completion matched Test262 metadata.
    pub native_correct: u64,
    /// Native-executed cells whose completion violated Test262 metadata.
    pub native_wrong: u64,
    /// Native-executed cells that ended with a harness/infrastructure error.
    pub native_error: u64,
}

/// Aggregate per-tier pass summary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Test262TierSummary {
    /// Tests satisfying metadata expectations.
    pub passed: u64,
    /// Total matrix rows.
    pub total: u64,
    /// Infrastructure failures in this tier.
    pub harness_errors: u64,
    /// Cells classified as `interpreted` in `case_results`.
    pub interpreted: u64,
    /// Cells classified as `failed` in `case_results` (including unexpected
    /// completions on uncompiled tiers).
    pub failed: u64,
    /// Tier 1 cells that executed a whole-entry leaf or a guarded return template.
    pub emitted: u64,
    /// Tier 1 cells that executed compiled loop bodies through loop OSR.
    pub osr: u64,
    /// Non-failing cells the baseline declined to publish or compile.
    pub deoptimized: u64,
    /// Non-failing cells the baseline could not attempt.
    pub unavailable: u64,
    /// Total cells reporting `Deoptimized`, regardless of completion outcome.
    pub compiled_deoptimized: u64,
    /// Total cells reporting `Unavailable`, regardless of completion outcome.
    pub compiled_unavailable: u64,
    /// Total cells reporting `Unreported`, regardless of completion outcome.
    pub compiled_unreported: u64,
    /// `Deoptimized` cells whose completion violated Test262 metadata.
    pub deoptimized_failed: u64,
    /// `Unavailable` cells whose completion violated Test262 metadata.
    pub unavailable_failed: u64,
    /// Emitted cells that satisfied metadata.
    pub emitted_passed: u64,
    /// Loop-OSR cells that satisfied metadata.
    pub osr_passed: u64,
    /// Orthogonal correctness vs. native-execution accounting.
    pub accounting: Test262TierAccounting,
}

impl Test262TierSummary {
    /// Emitted cells that did not satisfy metadata (negative tests or an
    /// expectation the leaf cannot meet).
    ///
    /// The real Tier 1 adapter reports a baseline state for every cell and only
    /// lets `Emitted` or `Osr` rows pass, so this difference is exact there: every
    /// emitted cell is counted once as passed or as emitted-not-passed. An
    /// adapter that reports [`Test262BaselineState::Unreported`] can pass without
    /// emitting, in which case this saturates at zero rather than underflowing.
    #[must_use]
    pub const fn emitted_not_passed(self) -> u64 {
        self.emitted.saturating_sub(self.emitted_passed)
    }

    /// Loop-OSR cells that ran compiled code but did not satisfy metadata.
    #[must_use]
    pub const fn osr_not_passed(self) -> u64 {
        self.osr.saturating_sub(self.osr_passed)
    }
}

/// Loop-OSR evidence collected across a matrix.
///
/// Counts are sums over every reported cell; `refusals` counts cases per coarse
/// refusal category, so one case with three refused loops contributes three
/// entries but at most one per category.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Test262OsrSummary {
    /// Cases that executed at least one compiled loop body.
    pub cases_with_compiled_entries: u64,
    /// Loop bodies the compiler accepted across all cells.
    pub compiled_loops: u64,
    /// Compiled loop bodies entered across all cells.
    pub compiled_entries: u64,
    /// Compiled iterations executed as machine code.
    pub compiled_iterations: u64,
    /// Compiled iterations decoded in safe Rust instead of executed.
    pub emulated_iterations: u64,
    /// Runtime deopts out of compiled bodies.
    pub deopts: u64,
    /// Cases per coarse compile-time refusal category, sorted by category.
    pub refusals: BTreeMap<String, u64>,
}

/// Complete four-tier parity matrix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Test262ParityMatrix {
    /// Ordered rows.
    pub cases: Vec<Test262CaseMatrix>,
    /// Aggregate summaries keyed by tier.
    pub tier_summaries: BTreeMap<Test262Tier, Test262TierSummary>,
    /// IDs whose completions differ across the executed tiers or hit harness errors.
    pub divergent_cases: Vec<String>,
    /// Tier 0 agreement, present only when a Tier 0 oracle was applied.
    pub oracle: Option<Test262OracleAgreement>,
    /// Loop-OSR evidence collected across every executed tier.
    pub osr: Test262OsrSummary,
}

/// Tier 0 pass/fail oracle loaded from a previous full-matrix run.
///
/// The wire format is deliberately line-oriented (`PASS <test_id>` /
/// `FAIL <test_id>`, `#` comments, blank lines ignored) so a Tier 1-only run can
/// read the Tier 0 reference result without a JSON parser and without loading
/// the corpus twice.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Test262Tier0Oracle {
    passed: BTreeSet<String>,
    failed: BTreeSet<String>,
}

impl Test262Tier0Oracle {
    /// Parses the line-oriented oracle format written by [`Self::to_lines`].
    ///
    /// # Errors
    /// Returns [`Test262Error::Metadata`] for an unknown verdict keyword, a
    /// missing identifier, or a repeated identifier.
    pub fn parse(text: &str) -> Result<Self, Test262Error> {
        let mut oracle = Self::default();
        for (index, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((verdict, test_id)) = line.split_once(' ') else {
                return Err(Test262Error::Metadata(format!(
                    "tier0 oracle line {} must be '<PASS|FAIL> <test_id>'",
                    index + 1
                )));
            };
            let test_id = test_id.trim();
            if test_id.is_empty() {
                return Err(Test262Error::Metadata(format!(
                    "tier0 oracle line {} has no test id",
                    index + 1
                )));
            }
            if !matches!(verdict, "PASS" | "FAIL") {
                return Err(Test262Error::Metadata(format!(
                    "tier0 oracle line {} has unknown verdict '{verdict}'",
                    index + 1
                )));
            }
            if !oracle.insert(test_id, verdict == "PASS") {
                return Err(Test262Error::Metadata(format!(
                    "tier0 oracle line {} repeats '{test_id}'",
                    index + 1
                )));
            }
        }
        Ok(oracle)
    }

    /// Records one Tier 0 verdict, returning `false` when the id already exists.
    pub fn insert(&mut self, test_id: &str, passed: bool) -> bool {
        let duplicate = self.passed.contains(test_id) || self.failed.contains(test_id);
        if duplicate {
            return false;
        }
        if passed {
            self.passed.insert(test_id.to_owned());
        } else {
            self.failed.insert(test_id.to_owned());
        }
        true
    }

    /// Deterministic oracle text, sorted by identifier.
    #[must_use]
    pub fn to_lines(&self) -> String {
        let mut lines = String::new();
        for test_id in &self.passed {
            lines.push_str("PASS ");
            lines.push_str(test_id);
            lines.push('\n');
        }
        for test_id in &self.failed {
            lines.push_str("FAIL ");
            lines.push_str(test_id);
            lines.push('\n');
        }
        lines
    }

    /// Tier 0 verdict for `test_id`, or `None` when the oracle did not run it.
    #[must_use]
    pub fn verdict(&self, test_id: &str) -> Option<bool> {
        if self.passed.contains(test_id) {
            return Some(true);
        }
        if self.failed.contains(test_id) {
            return Some(false);
        }
        None
    }

    /// Number of recorded verdicts.
    #[must_use]
    pub fn len(&self) -> usize {
        self.passed.len() + self.failed.len()
    }

    /// Whether no verdicts are recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Agreement between a Tier 1 run and the Tier 0 reference oracle.
///
/// Only cells that ran compiled code can claim a pass — leaf `Emitted`
/// leaves and loop-`Osr` bodies — so only those are compared. A nonempty
/// [`Self::unsupported`] list means a Tier 1 pass exists for a case the
/// reference interpreter did not pass, which must be explained before it is
/// reported as conformance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Test262OracleAgreement {
    /// Compiled Tier 1 cells that also appear in the oracle.
    pub compared: u64,
    /// Compiled Tier 1 cells with the same pass/fail verdict as the oracle.
    pub agreed: u64,
    /// Tier 1 passed but the reference interpreter failed.
    pub unsupported: Vec<String>,
    /// The reference interpreter passed but Tier 1 failed.
    pub regressions: Vec<String>,
    /// Compiled Tier 1 cells absent from the oracle.
    pub missing: u64,
}

/// Errors produced while loading Test262 corpus files or metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Test262Error {
    /// Filesystem I/O error.
    Io(String),
    /// Missing or malformed `/*--- ... ---*/` frontmatter block.
    Frontmatter(String),
    /// YAML syntax error.
    Yaml(YamlError),
    /// Valid YAML that violates Test262 metadata shape.
    Metadata(String),
    /// A runner selection is unusable (path kind, empty tree, or a path outside
    /// the corpus root).
    Selection(String),
}

impl fmt::Display for Test262Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "Test262 I/O error: {msg}"),
            Self::Frontmatter(msg) => write!(f, "Test262 frontmatter error: {msg}"),
            Self::Yaml(err) => write!(f, "{err}"),
            Self::Metadata(msg) => write!(f, "Test262 metadata error: {msg}"),
            Self::Selection(msg) => write!(f, "Test262 selection error: {msg}"),
        }
    }
}

impl std::error::Error for Test262Error {}

impl From<YamlError> for Test262Error {
    fn from(err: YamlError) -> Self {
        Self::Yaml(err)
    }
}

/// Parses the YAML subset used by Test262 frontmatter.
///
/// Supported constructs are block mappings, scalar sequences, flow sequences/mappings, quoted
/// scalars, comments, literal block scalars, and folded block scalars. Unsupported YAML syntax is
/// rejected explicitly rather than ignored.
///
/// # Errors
/// Returns [`YamlError`] on malformed or unsupported YAML.
pub fn parse_test262_yaml(input: &str) -> Result<YamlValue, YamlError> {
    let mut lines = Vec::new();
    for (index, raw) in input.lines().enumerate() {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if raw.starts_with('\t') {
            return Err(YamlError {
                line: index + 1,
                message: "tab indentation is not valid YAML indentation".to_owned(),
            });
        }
        let indent = raw.bytes().take_while(|byte| *byte == b' ').count();
        if raw.as_bytes().get(indent) == Some(&b'\t') {
            return Err(YamlError {
                line: index + 1,
                message: "tab indentation is not valid YAML indentation".to_owned(),
            });
        }
        lines.push(YamlLine {
            number: index + 1,
            indent,
            text: raw[indent..].to_owned(),
        });
    }
    let mut parser = YamlParser { lines, pos: 0 };
    let Some(first) = parser.next_content_index() else {
        return Ok(YamlValue::Mapping(BTreeMap::new()));
    };
    let indent = parser.lines[first].indent;
    let value = parser.parse_mapping(indent)?;
    if parser.next_content_index().is_some() {
        let idx = parser
            .next_content_index()
            .unwrap_or_else(|| parser.lines.len().saturating_sub(1));
        return Err(YamlError {
            line: parser.lines[idx].number,
            message: "unexpected trailing YAML content".to_owned(),
        });
    }
    Ok(value)
}

/// Extracts and parses Test262 `/*--- ... ---*/` YAML frontmatter.
///
/// # Errors
/// Returns [`Test262Error`] for missing delimiters, malformed YAML, or invalid metadata shape.
pub fn parse_test262_frontmatter(source: &str) -> Result<Test262FrontMatter, Test262Error> {
    let yaml_source = extract_frontmatter(source)?;
    let yaml = parse_test262_yaml(&yaml_source)?;
    frontmatter_from_yaml(yaml)
}

/// Loads one explicit Test262 case and assigns a stable root-relative test identifier.
///
/// # Errors
/// Returns [`Test262Error`] if `path` cannot be read, is outside `corpus_root`, or has malformed
/// frontmatter.
pub fn load_test262_case(path: &Path, corpus_root: &Path) -> Result<Test262Case, Test262Error> {
    let source = fs::read_to_string(path)
        .map_err(|err| Test262Error::Io(format!("failed to read {}: {err}", path.display())))?;
    let relative = path.strip_prefix(corpus_root).map_err(|_| {
        Test262Error::Io(format!(
            "test path {} is outside corpus root {}",
            path.display(),
            corpus_root.display()
        ))
    })?;
    let test_id = relative.to_string_lossy().replace('\\', "/");
    let metadata = parse_test262_frontmatter(&source)?;
    Ok(Test262Case {
        test_id,
        path: path.to_path_buf(),
        source,
        metadata,
    })
}

/// Recursively collects `.js` files below an explicit corpus root in deterministic order.
///
/// This function performs no default corpus discovery; callers must supply the root explicitly.
///
/// # Errors
/// Returns [`Test262Error`] if a directory cannot be read.
pub fn collect_test262_files(corpus_root: &Path) -> Result<Vec<PathBuf>, Test262Error> {
    let mut files = Vec::new();
    collect_js_files(corpus_root, &mut files)?;
    files.sort();
    Ok(files)
}

/// Loads explicit Test262 cases in deterministic `test_id` order.
///
/// # Errors
/// Returns [`Test262Error`] on the first unreadable or malformed case.
pub fn load_test262_cases(
    paths: &[PathBuf],
    corpus_root: &Path,
) -> Result<Vec<Test262Case>, Test262Error> {
    let mut cases = Vec::with_capacity(paths.len());
    for path in paths {
        cases.push(load_test262_case(path, corpus_root)?);
    }
    cases.sort_by(|left, right| left.test_id.cmp(&right.test_id));
    Ok(cases)
}

/// Loads the deterministic Test262 slice selected by a runner-style filter.
///
/// This is the single selection authority shared by `test262_runner` and the
/// repeatability gate: one explicit file or a recursive sorted tree, substring
/// `filter`/`exclude` matching on the corpus-relative test id, `staging/` paths
/// excluded from the conformance denominator, `skip` applied after filtering,
/// and `limit` applied to the first selected paths. Selection happens before
/// frontmatter loading, and cases are returned in `test_id` order.
///
/// # Errors
/// Returns [`Test262Error`] when the path cannot be inspected, the tree cannot
/// be read, a directory contains no Test262 JavaScript file, or a selected case
/// is malformed.
pub fn load_selected_test262_cases(
    tests: &Path,
    filter: Option<&str>,
    exclude: Option<&str>,
    skip: usize,
    limit: Option<usize>,
) -> Result<Vec<Test262Case>, Test262Error> {
    let metadata = fs::metadata(tests).map_err(|err| {
        Test262Error::Io(format!("inspect tests path {}: {err}", tests.display()))
    })?;
    if metadata.is_file() {
        let root = tests.parent().ok_or_else(|| {
            Test262Error::Selection(format!(
                "tests file {} has no parent directory",
                tests.display()
            ))
        })?;
        let case = load_test262_case(tests, root)?;
        if filter.is_some_and(|filter| !case.test_id.contains(filter))
            || exclude.is_some_and(|exclude| case.test_id.contains(exclude))
        {
            return Ok(Vec::new());
        }
        return Ok(vec![case]);
    }
    if !metadata.is_dir() {
        return Err(Test262Error::Selection(format!(
            "tests path {} is neither a file nor a directory",
            tests.display()
        )));
    }
    let files = collect_test262_files(tests)?;
    if files.is_empty() {
        return Err(Test262Error::Selection(format!(
            "no Test262 JavaScript files found below {}",
            tests.display()
        )));
    }
    let mut selected = Vec::new();
    let mut skipped = 0usize;
    for path in files {
        let relative = path.strip_prefix(tests).map_err(|_| {
            Test262Error::Selection(format!(
                "test path {} is outside corpus root {}",
                path.display(),
                tests.display()
            ))
        })?;
        let test_id = relative.to_string_lossy().replace('\\', "/");
        if filter.is_some_and(|filter| !test_id.contains(filter))
            || exclude.is_some_and(|exclude| test_id.contains(exclude))
        {
            continue;
        }
        // The conformance floor is the non-staging corpus. Staging proposals
        // are not passes and are not part of the denominator.
        if test_id.split('/').any(|part| part == "staging") {
            continue;
        }
        if skipped < skip {
            skipped += 1;
            continue;
        }
        selected.push(path);
        if limit.is_some_and(|limit| selected.len() >= limit) {
            break;
        }
    }
    load_test262_cases(&selected, tests)
}

/// Runs every case in all four mandatory execution tiers and evaluates both Test262 metadata
/// expectations and cross-tier completion parity.
#[must_use]
pub fn run_test262_parity_matrix(
    cases: &[Test262Case],
    executor: &dyn Test262Executor,
) -> Test262ParityMatrix {
    run_test262_tier_matrix(cases, executor, &Test262Tier::ALL)
}

/// Runs only `tiers` for every case.
///
/// This exists so a Tier 1-only measurement can cover the full corpus without
/// paying for Tier 0. `tier_summaries` then contains only the executed tiers and
/// `completions_parity` compares only those tiers (vacuously true for a single
/// tier, where no cross-tier claim is possible).
///
/// # Panics
/// Panics when `tiers` is empty: a matrix with no executed tier would report
/// zero totals that look like conformance.
#[must_use]
pub fn run_test262_tier_matrix(
    cases: &[Test262Case],
    executor: &dyn Test262Executor,
    tiers: &[Test262Tier],
) -> Test262ParityMatrix {
    assert!(!tiers.is_empty(), "a tier matrix needs at least one tier");
    let rows = cases
        .iter()
        .map(|case| execute_case_matrix(case, executor, tiers))
        .collect::<Vec<_>>();
    summarize_case_matrix(rows)
}

/// Runs a single tier over every case.
#[must_use]
pub fn run_test262_single_tier_matrix(
    cases: &[Test262Case],
    executor: &dyn Test262Executor,
    tier: Test262Tier,
) -> Test262ParityMatrix {
    run_test262_tier_matrix(cases, executor, &[tier])
}

/// Runs the four-tier matrix with cases distributed over worker threads.
///
/// Case order in the returned matrix remains the input order regardless of
/// completion timing. `jobs` is clamped to the nonempty input length; zero is
/// treated as one rather than silently disabling execution.
static COMPLETED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[must_use]
pub fn run_test262_parity_matrix_parallel<E>(
    cases: &[Test262Case],
    executor: &E,
    jobs: usize,
) -> Test262ParityMatrix
where
    E: Test262Executor + Sync,
{
    run_test262_tier_matrix_parallel(cases, executor, jobs, &Test262Tier::ALL)
}

/// Runs only `tiers` over every case with work distributed over worker threads.
///
/// This is the measurement path a Tier 1-only corpus run uses: Tier 0 is never
/// entered, so the run costs one parse and one bytecode compile per case instead
/// of a full interpreter execution.
///
/// # Panics
/// Panics when `tiers` is empty.
#[must_use]
pub fn run_test262_tier_matrix_parallel<E>(
    cases: &[Test262Case],
    executor: &E,
    jobs: usize,
    tiers: &[Test262Tier],
) -> Test262ParityMatrix
where
    E: Test262Executor + Sync,
{
    assert!(!tiers.is_empty(), "a tier matrix needs at least one tier");
    if cases.is_empty() {
        return summarize_case_matrix(Vec::new());
    }
    let jobs = jobs.clamp(1, cases.len());
    if jobs == 1 {
        return run_test262_tier_matrix(cases, executor, tiers);
    }
    // Work-stealing granularity: contiguous chunks of the sorted corpus have
    // wildly different costs (pathological tests cluster by directory), so a
    // static split strands one worker with a long tail while the others idle.
    // A shared atomic index lets fast workers steal remaining cases instead.
    let next = std::sync::atomic::AtomicUsize::new(0);
    let rows = std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for _ in 0..jobs {
            let next = &next;
            let builder = std::thread::Builder::new().stack_size(WORKER_STACK_BYTES);
            match builder.spawn_scoped(scope, move || {
                ae_base::stack::declare_thread(WORKER_STACK_BYTES);
                let mut out = Vec::new();
                loop {
                    let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(case) = cases.get(index) else {
                        break;
                    };
                    let row = execute_case_matrix_catching(case, executor, tiers);
                    let completed =
                        COMPLETED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                    if completed.is_multiple_of(2000) {
                        use std::io::Write as _;
                        let _ = writeln!(
                            std::io::stderr().lock(),
                            "test262 progress: {completed} done, steal index at {index}"
                        );
                    }
                    out.push((index, row));
                }
                out
            }) {
                Ok(handle) => workers.push(handle),
                Err(err) => {
                    use std::io::Write as _;
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "test262 worker spawn failed ({err}); running serially"
                    );
                    if workers.is_empty() {
                        return None;
                    }
                    break;
                }
            }
        }
        let mut rows = Vec::with_capacity(cases.len());
        for worker in workers {
            if let Ok(mut chunk_rows) = worker.join() {
                rows.append(&mut chunk_rows);
            }
        }
        rows.sort_by_key(|(index, _)| *index);
        Some(rows.into_iter().map(|(_, row)| row).collect::<Vec<_>>())
    });
    let Some(rows) = rows else {
        return run_test262_parity_matrix(cases, executor);
    };
    summarize_case_matrix(rows)
}

fn execute_case_matrix_catching(
    case: &Test262Case,
    executor: &dyn Test262Executor,
    tiers: &[Test262Tier],
) -> Test262CaseMatrix {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        execute_case_matrix(case, executor, tiers)
    }))
    .unwrap_or_else(|_| {
        harness_error_case_matrix(
            case.test_id.clone(),
            "engine panicked while executing Test262 case",
            tiers,
        )
    })
}

fn harness_error_case_matrix(
    test_id: String,
    message: &str,
    tiers: &[Test262Tier],
) -> Test262CaseMatrix {
    let cells = tiers
        .iter()
        .map(|tier| {
            (
                *tier,
                Test262TierCell {
                    outcome: Err(message.to_owned()),
                    expectation_passed: false,
                    completion_passed: false,
                    baseline: Test262BaselineState::Unreported,
                    osr: None,
                    variants: Vec::new(),
                },
            )
        })
        .collect();
    Test262CaseMatrix {
        test_id,
        cells,
        completions_parity: false,
    }
}

fn baseline_executed_compiled(
    tier: Test262Tier,
    baseline: Test262BaselineState,
    osr: Option<&Test262OsrObservation>,
) -> bool {
    match tier {
        Test262Tier::Tier0Interpreter => false,
        Test262Tier::Tier1BaselineJit | Test262Tier::Tier3PeakOptimizingCompiler => {
            match baseline {
                Test262BaselineState::Emitted => true,
                Test262BaselineState::Osr => {
                    osr.is_some_and(Test262OsrObservation::executed_compiled)
                }
                Test262BaselineState::Unreported
                | Test262BaselineState::Deoptimized
                | Test262BaselineState::Unavailable => false,
            }
        }
        // Tier 2 is the guarded-region engine: it counts only when a compiled
        // region completed natively.
        Test262Tier::Tier2FastOptimizingJit => baseline == Test262BaselineState::Emitted,
    }
}

fn execute_case_matrix(
    case: &Test262Case,
    executor: &dyn Test262Executor,
    tiers: &[Test262Tier],
) -> Test262CaseMatrix {
    let mut cells = BTreeMap::new();
    let mut completions = Vec::new();
    for tier in tiers {
        let run = executor.execute_detailed(*tier, case);
        // Compiled tiers are evidence only when compiled code actually ran: a
        // whole-entry or returning leaf (`Emitted`) or a compiled loop body
        // (`Osr`) with `executed_compiled()`. Tier 0 passes only from an
        // `Unreported` row, so an explicit state is always decisive.
        let baseline_counts = match tier {
            Test262Tier::Tier0Interpreter => run.baseline == Test262BaselineState::Unreported,
            _ => baseline_executed_compiled(*tier, run.baseline, run.osr.as_ref()),
        };
        let completion_passed = run
            .outcome
            .as_ref()
            .is_ok_and(|completion| completion_satisfies_metadata(&case.metadata, completion));
        let expectation_passed = baseline_counts && completion_passed;
        if let Ok(completion) = &run.outcome {
            completions.push(completion.clone());
        }
        cells.insert(
            *tier,
            Test262TierCell {
                outcome: run.outcome.map_err(|err| err.message),
                expectation_passed,
                completion_passed,
                baseline: run.baseline,
                osr: run.osr,
                variants: run.variants,
            },
        );
    }
    // Parity is a cross-tier claim: it needs at least two executed tiers. A
    // single-tier run reports true because every executed tier agrees with
    // itself, and `divergent_cases` stays empty.
    let parity = completions.len() < 2
        || (completions.len() == tiers.len()
            && completions
                .first()
                .is_some_and(|first| completions.iter().all(|item| item == first)));
    Test262CaseMatrix {
        test_id: case.test_id.clone(),
        cells,
        completions_parity: parity,
    }
}

fn summarize_case_matrix(rows: Vec<Test262CaseMatrix>) -> Test262ParityMatrix {
    let mut summaries = BTreeMap::new();
    let mut divergent = Vec::new();
    let mut osr = Test262OsrSummary::default();
    for row in &rows {
        if !row.completions_parity {
            divergent.push(row.test_id.clone());
        }
        for (tier, cell) in &row.cells {
            let summary: &mut Test262TierSummary = summaries.entry(*tier).or_default();
            summary.total += 1;
            if cell.expectation_passed {
                summary.passed += 1;
            }
            let state = tier_cell_state(cell);
            let native_entered =
                baseline_executed_compiled(*tier, cell.baseline, cell.osr.as_ref());
            if native_entered {
                summary.accounting.native_entered += 1;
                match &cell.outcome {
                    Err(_) => summary.accounting.native_error += 1,
                    Ok(_) if cell.completion_passed => summary.accounting.native_correct += 1,
                    Ok(_) => summary.accounting.native_wrong += 1,
                }
            }
            match &cell.outcome {
                Err(_) => summary.accounting.not_run += 1,
                Ok(_) if !cell.completion_passed => summary.accounting.wrong += 1,
                Ok(_) if cell.expectation_passed => summary.accounting.correct += 1,
                Ok(_) => summary.accounting.not_compiled += 1,
            }
            match state {
                "interpreted" => summary.interpreted += 1,
                "deoptimized" => summary.deoptimized += 1,
                "unavailable" => summary.unavailable += 1,
                "failed" => summary.failed += 1,
                "error" => summary.harness_errors += 1,
                _ => {}
            }
            match cell.baseline {
                Test262BaselineState::Unreported => summary.compiled_unreported += 1,
                Test262BaselineState::Emitted => {
                    summary.emitted += 1;
                    if cell.expectation_passed {
                        summary.emitted_passed += 1;
                    }
                }
                Test262BaselineState::Osr => {
                    summary.osr += 1;
                    if cell.expectation_passed {
                        summary.osr_passed += 1;
                    }
                }
                Test262BaselineState::Deoptimized => {
                    summary.compiled_deoptimized += 1;
                    if state == "failed" {
                        summary.deoptimized_failed += 1;
                    }
                }
                Test262BaselineState::Unavailable => {
                    summary.compiled_unavailable += 1;
                    if state == "failed" {
                        summary.unavailable_failed += 1;
                    }
                }
            }
            if let Some(observation) = &cell.osr {
                if observation.executed_compiled() {
                    osr.cases_with_compiled_entries += 1;
                }
                osr.compiled_loops += observation.compiled_loops;
                osr.compiled_entries += observation.compiled_entries;
                osr.compiled_iterations += observation.compiled_iterations;
                osr.emulated_iterations += observation.emulated_iterations;
                osr.deopts += observation.deopts;
                let mut seen = BTreeSet::new();
                for refusal in &observation.refusals {
                    if seen.insert(*refusal) {
                        *osr.refusals.entry((*refusal).to_owned()).or_insert(0) += 1;
                    }
                }
            }
        }
    }
    Test262ParityMatrix {
        cases: rows,
        tier_summaries: summaries,
        divergent_cases: divergent,
        oracle: None,
        osr,
    }
}

impl Test262ParityMatrix {
    /// Builds the Tier 0 pass/fail oracle from this matrix.
    ///
    /// Every Tier 0 row is recorded. A row with a harness error is recorded as
    /// `FAIL`: it is not a pass, and a Tier 1 emitted pass for it still needs an
    /// explanation.
    #[must_use]
    pub fn tier0_oracle(&self) -> Test262Tier0Oracle {
        let mut oracle = Test262Tier0Oracle::default();
        for case in &self.cases {
            let Some(cell) = case.cells.get(&Test262Tier::Tier0Interpreter) else {
                continue;
            };
            oracle.insert(&case.test_id, cell.expectation_passed);
        }
        oracle
    }

    /// Compares every Tier 1 cell that ran compiled code against `oracle`.
    ///
    /// `Emitted` and `Osr` cells are the only ones that can claim a pass, so only
    /// those are compared. This is the "Tier 0 result as parity oracle" check: a
    /// Tier 1 pass that the reference interpreter did not produce is listed in
    /// [`Test262OracleAgreement::unsupported`] instead of being reported as
    /// conformance.
    pub fn apply_tier0_oracle(&mut self, oracle: &Test262Tier0Oracle) {
        let mut agreement = Test262OracleAgreement::default();
        for case in &self.cases {
            let Some(cell) = case.cells.get(&Test262Tier::Tier1BaselineJit) else {
                continue;
            };
            let executed = cell.baseline == Test262BaselineState::Emitted
                || (cell.baseline == Test262BaselineState::Osr
                    && cell
                        .osr
                        .as_ref()
                        .is_some_and(Test262OsrObservation::executed_compiled));
            if !executed {
                continue;
            }
            let Some(reference_passed) = oracle.verdict(&case.test_id) else {
                agreement.missing += 1;
                continue;
            };
            agreement.compared += 1;
            if reference_passed == cell.expectation_passed {
                agreement.agreed += 1;
            } else if reference_passed {
                agreement.regressions.push(case.test_id.clone());
            } else {
                agreement.unsupported.push(case.test_id.clone());
            }
        }
        self.oracle = Some(agreement);
    }
}

/// Returns whether a completion satisfies positive or negative Test262 metadata.
#[must_use]
pub fn completion_satisfies_metadata(
    metadata: &Test262FrontMatter,
    completion: &JsCompletion,
) -> bool {
    match (&metadata.negative, completion) {
        (None, JsCompletion::Normal) => true,
        (None, _) | (Some(_), JsCompletion::Normal) => false,
        (Some(expected), JsCompletion::ParseError { error_type, .. }) => {
            expected.phase == "parse" && expected.error_type == *error_type
        }
        (Some(expected), JsCompletion::ResolutionError { error_type, .. }) => {
            expected.phase == "resolution" && expected.error_type == *error_type
        }
        (Some(expected), JsCompletion::Throw { error_type, .. }) => {
            expected.phase == "runtime" && expected.error_type == *error_type
        }
    }
}

/// Single source of truth for per-cell `case_results` and diagnostic labels.
/// An unexpected JS completion is always `failed`, even on an uncompiled tier.
fn tier_cell_state(cell: &Test262TierCell) -> &'static str {
    if cell.outcome.is_err() {
        return match cell.baseline {
            Test262BaselineState::Unavailable => "unavailable",
            Test262BaselineState::Deoptimized => "deoptimized",
            Test262BaselineState::Unreported
            | Test262BaselineState::Emitted
            | Test262BaselineState::Osr => "error",
        };
    }
    if !cell.completion_passed {
        return "failed";
    }
    match (cell.baseline, cell.expectation_passed) {
        (Test262BaselineState::Unavailable, _) => "unavailable",
        (Test262BaselineState::Deoptimized, _) => "deoptimized",
        (Test262BaselineState::Emitted, true) => "emitted",
        (Test262BaselineState::Osr, true) => "osr",
        (Test262BaselineState::Unreported, true) => "interpreted",
        (_, false) => "failed",
    }
}

/// Serializes a parity matrix as deterministic pretty JSON for CI evidence.
#[must_use]
pub fn test262_parity_matrix_json(matrix: &Test262ParityMatrix) -> String {
    let mut root = BTreeMap::new();
    // Spec: Aux Engine §24. Record case identity as well as totals. Two
    // different tests can trade places without changing any tier's pass rate.
    let cases = matrix
        .cases
        .iter()
        .map(|case| {
            let cells = case
                .cells
                .iter()
                .map(|(tier, cell)| {
                    (
                        tier.report_label().to_owned(),
                        JsonValue::String(tier_cell_state(cell).to_owned()),
                    )
                })
                .collect();
            (case.test_id.clone(), JsonValue::Object(cells))
        })
        .collect();
    root.insert("case_results".to_owned(), JsonValue::Object(cases));
    let mut tiers = BTreeMap::new();
    for (tier, summary) in &matrix.tier_summaries {
        tiers.insert(
            tier.report_label().to_owned(),
            tier_summary_json(*tier, *summary),
        );
    }
    root.insert("tiers".to_owned(), JsonValue::Object(tiers));
    root.insert("osr".to_owned(), osr_summary_json(&matrix.osr));
    if let Some(oracle) = &matrix.oracle {
        let mut row = BTreeMap::new();
        row.insert("compared".to_owned(), json_u64(oracle.compared));
        row.insert("agreed".to_owned(), json_u64(oracle.agreed));
        row.insert("missing".to_owned(), json_u64(oracle.missing));
        for (label, ids) in [
            ("unsupported", &oracle.unsupported),
            ("regressions", &oracle.regressions),
        ] {
            row.insert(
                label.to_owned(),
                JsonValue::Array(ids.iter().cloned().map(JsonValue::String).collect()),
            );
        }
        root.insert("tier0_oracle".to_owned(), JsonValue::Object(row));
    }
    root.insert(
        "divergent_cases".to_owned(),
        JsonValue::Array(
            matrix
                .divergent_cases
                .iter()
                .map(|id| JsonValue::String(id.clone()))
                .collect(),
        ),
    );
    root.insert(
        "case_count".to_owned(),
        json_u64(u64::try_from(matrix.cases.len()).unwrap_or(u64::MAX)),
    );
    // Every tier-0 expectation failure with its completion — the actionable
    // defect list, since tier0 is the reference interpreter.
    let mut tier0_failures = Vec::new();
    for case in &matrix.cases {
        if let Some(cell) = case.cells.get(&Test262Tier::Tier0Interpreter)
            && !cell.expectation_passed
        {
            let completion = match &cell.outcome {
                Ok(done) => format!("{done:?}"),
                Err(message) => format!("harness error: {message}"),
            };
            let mut row = BTreeMap::new();
            row.insert("id".to_owned(), JsonValue::String(case.test_id.clone()));
            row.insert(
                "completion".to_owned(),
                JsonValue::String(completion.chars().take(240).collect()),
            );
            tier0_failures.push(JsonValue::Object(row));
        }
    }
    root.insert(
        "tier0_failures".to_owned(),
        JsonValue::Array(tier0_failures),
    );
    root.insert(
        "diagnostic_samples".to_owned(),
        diagnostic_samples_json(matrix, 4096),
    );
    root.insert("variant_traces".to_owned(), variant_traces_json(matrix));
    format!("{}\n", to_json_string_pretty(&JsonValue::Object(root)))
}

fn tier_summary_json(tier: Test262Tier, summary: Test262TierSummary) -> JsonValue {
    let mut row = BTreeMap::new();
    row.insert("passed".to_owned(), json_u64(summary.passed));
    row.insert("total".to_owned(), json_u64(summary.total));
    row.insert(
        "harness_errors".to_owned(),
        json_u64(summary.harness_errors),
    );
    row.insert("interpreted".to_owned(), json_u64(summary.interpreted));
    row.insert("failed".to_owned(), json_u64(summary.failed));
    row.insert("emitted".to_owned(), json_u64(summary.emitted));
    row.insert("deoptimized".to_owned(), json_u64(summary.deoptimized));
    row.insert("unavailable".to_owned(), json_u64(summary.unavailable));
    // Every compiled Tier 1 cell is accounted for: `emitted` and `osr` are the
    // two ways Tier 1 can run compiled code, and `passed` is their
    // metadata-satisfying subset.
    row.insert("osr".to_owned(), json_u64(summary.osr));
    let mut coverage = BTreeMap::new();
    coverage.insert("emitted".to_owned(), json_u64(summary.emitted));
    coverage.insert("osr".to_owned(), json_u64(summary.osr));
    coverage.insert(
        "deoptimized".to_owned(),
        json_u64(summary.compiled_deoptimized),
    );
    coverage.insert(
        "unavailable".to_owned(),
        json_u64(summary.compiled_unavailable),
    );
    coverage.insert(
        "unreported".to_owned(),
        json_u64(summary.compiled_unreported),
    );
    coverage.insert(
        "deoptimized_failed".to_owned(),
        json_u64(summary.deoptimized_failed),
    );
    coverage.insert(
        "unavailable_failed".to_owned(),
        json_u64(summary.unavailable_failed),
    );
    row.insert("compiled_coverage".to_owned(), JsonValue::Object(coverage));
    let mut accounting = BTreeMap::new();
    accounting.insert("correct".to_owned(), json_u64(summary.accounting.correct));
    accounting.insert("wrong".to_owned(), json_u64(summary.accounting.wrong));
    accounting.insert(
        "not_compiled".to_owned(),
        json_u64(summary.accounting.not_compiled),
    );
    accounting.insert("not_run".to_owned(), json_u64(summary.accounting.not_run));
    accounting.insert(
        "native_entered".to_owned(),
        json_u64(summary.accounting.native_entered),
    );
    accounting.insert(
        "native_correct".to_owned(),
        json_u64(summary.accounting.native_correct),
    );
    accounting.insert(
        "native_wrong".to_owned(),
        json_u64(summary.accounting.native_wrong),
    );
    accounting.insert(
        "native_error".to_owned(),
        json_u64(summary.accounting.native_error),
    );
    row.insert("accounting".to_owned(), JsonValue::Object(accounting));
    if tier != Test262Tier::Tier0Interpreter {
        row.insert(
            "emitted_passed".to_owned(),
            json_u64(summary.emitted_passed),
        );
        row.insert("osr_passed".to_owned(), json_u64(summary.osr_passed));
        row.insert(
            "emitted_not_passed".to_owned(),
            json_u64(summary.emitted_not_passed()),
        );
        row.insert(
            "osr_not_passed".to_owned(),
            json_u64(summary.osr_not_passed()),
        );
    }
    JsonValue::Object(row)
}

fn osr_summary_json(osr: &Test262OsrSummary) -> JsonValue {
    let mut row = BTreeMap::new();
    row.insert(
        "cases_with_compiled_entries".to_owned(),
        json_u64(osr.cases_with_compiled_entries),
    );
    row.insert("compiled_loops".to_owned(), json_u64(osr.compiled_loops));
    row.insert(
        "compiled_entries".to_owned(),
        json_u64(osr.compiled_entries),
    );
    row.insert(
        "compiled_iterations".to_owned(),
        json_u64(osr.compiled_iterations),
    );
    row.insert(
        "emulated_iterations".to_owned(),
        json_u64(osr.emulated_iterations),
    );
    row.insert("deopts".to_owned(), json_u64(osr.deopts));
    let mut refusals = BTreeMap::new();
    for (reason, count) in &osr.refusals {
        refusals.insert(reason.clone(), json_u64(*count));
    }
    row.insert("refusals".to_owned(), JsonValue::Object(refusals));
    JsonValue::Object(row)
}

fn diagnostic_samples_json(matrix: &Test262ParityMatrix, per_tier: usize) -> JsonValue {
    let mut tiers = BTreeMap::new();
    for tier in Test262Tier::ALL {
        let mut samples = Vec::new();
        for row in &matrix.cases {
            let Some(cell) = row.cells.get(&tier) else {
                continue;
            };
            if cell.expectation_passed {
                continue;
            }
            // Derive diagnostic kind from the same classification as `case_results`
            // so unexpected completions on uncompiled tiers stay `completion`.
            let kind = match tier_cell_state(cell) {
                "deoptimized" => "deoptimized",
                "unavailable" => "unavailable",
                "error" => "harness_error",
                _ => "completion",
            };
            let mut sample = BTreeMap::new();
            sample.insert("test_id".to_owned(), JsonValue::String(row.test_id.clone()));
            sample.insert("kind".to_owned(), JsonValue::String(kind.to_owned()));
            sample.insert(
                "baseline".to_owned(),
                JsonValue::String(baseline_label(cell.baseline).to_owned()),
            );
            match &cell.outcome {
                Ok(completion) => {
                    sample.insert(
                        "completion".to_owned(),
                        JsonValue::String(format!("{completion:?}")),
                    );
                }
                Err(message) => {
                    sample.insert(
                        "message".to_owned(),
                        JsonValue::String(truncate_diagnostic(message, 500)),
                    );
                }
            }
            if let Some(osr) = &cell.osr {
                sample.insert(
                    "compiled_entries".to_owned(),
                    json_u64(osr.compiled_entries),
                );
                if !osr.refusals.is_empty() {
                    sample.insert(
                        "refusals".to_owned(),
                        JsonValue::Array(
                            osr.refusals
                                .iter()
                                .map(|reason| JsonValue::String((*reason).to_owned()))
                                .collect(),
                        ),
                    );
                }
            }
            if !cell.variants.is_empty() {
                sample.insert(
                    "variants".to_owned(),
                    JsonValue::Array(cell.variants.iter().map(variant_trace_json).collect()),
                );
            }
            samples.push(JsonValue::Object(sample));
            if samples.len() == per_tier {
                break;
            }
        }
        tiers.insert(tier.report_label().to_owned(), JsonValue::Array(samples));
    }
    JsonValue::Object(tiers)
}

fn variant_traces_json(matrix: &Test262ParityMatrix) -> JsonValue {
    let mut tiers = BTreeMap::new();
    for tier in [
        Test262Tier::Tier1BaselineJit,
        Test262Tier::Tier2FastOptimizingJit,
        Test262Tier::Tier3PeakOptimizingCompiler,
    ] {
        let mut cases = BTreeMap::new();
        for row in &matrix.cases {
            let Some(cell) = row.cells.get(&tier) else {
                continue;
            };
            if cell.variants.is_empty() {
                continue;
            }
            cases.insert(
                row.test_id.clone(),
                JsonValue::Array(cell.variants.iter().map(variant_trace_json).collect()),
            );
        }
        if !cases.is_empty() {
            tiers.insert(tier.report_label().to_owned(), JsonValue::Object(cases));
        }
    }
    JsonValue::Object(tiers)
}

fn variant_trace_json(trace: &Test262VariantTrace) -> JsonValue {
    let mut row = BTreeMap::new();
    row.insert("strict".to_owned(), JsonValue::Bool(trace.strict));
    row.insert(
        "baseline".to_owned(),
        JsonValue::String(baseline_label(trace.baseline).to_owned()),
    );
    if !trace.regions.is_empty() {
        row.insert(
            "regions".to_owned(),
            JsonValue::Array(
                trace
                    .regions
                    .iter()
                    .map(|region| {
                        let mut item = BTreeMap::new();
                        item.insert("function".to_owned(), json_u64(u64::from(region.function)));
                        if let Some(name) = &region.function_name {
                            item.insert(
                                "function_name".to_owned(),
                                JsonValue::String(name.clone()),
                            );
                        }
                        item.insert("start_pc".to_owned(), json_u64(u64::from(region.start_pc)));
                        item.insert(
                            "return_pc".to_owned(),
                            json_u64(u64::from(region.return_pc)),
                        );
                        item.insert("entries".to_owned(), json_u64(u64::from(region.entries)));
                        item.insert(
                            "completed".to_owned(),
                            json_u64(u64::from(region.completed)),
                        );
                        if !region.bailouts.is_empty() {
                            item.insert(
                                "bailouts".to_owned(),
                                JsonValue::Array(
                                    region
                                        .bailouts
                                        .iter()
                                        .map(|bailout| {
                                            let mut b = BTreeMap::new();
                                            b.insert(
                                                "function".to_owned(),
                                                json_u64(u64::from(bailout.function)),
                                            );
                                            b.insert(
                                                "pc".to_owned(),
                                                json_u64(u64::from(bailout.pc)),
                                            );
                                            b.insert(
                                                "reason".to_owned(),
                                                JsonValue::String(bailout.reason.clone()),
                                            );
                                            JsonValue::Object(b)
                                        })
                                        .collect(),
                                ),
                            );
                        }
                        JsonValue::Object(item)
                    })
                    .collect(),
            ),
        );
    }
    if !trace.refusals.is_empty() {
        row.insert(
            "refusals".to_owned(),
            JsonValue::Array(
                trace
                    .refusals
                    .iter()
                    .map(|refusal| {
                        let mut item = BTreeMap::new();
                        item.insert("function".to_owned(), json_u64(u64::from(refusal.function)));
                        if let Some(name) = &refusal.function_name {
                            item.insert(
                                "function_name".to_owned(),
                                JsonValue::String(name.clone()),
                            );
                        }
                        item.insert(
                            "reason".to_owned(),
                            JsonValue::String(refusal.reason.clone()),
                        );
                        JsonValue::Object(item)
                    })
                    .collect(),
            ),
        );
    }
    if trace.osr_entries > 0 {
        row.insert("osr_entries".to_owned(), json_u64(trace.osr_entries));
    }
    if trace.osr_iterations > 0 {
        row.insert("osr_iterations".to_owned(), json_u64(trace.osr_iterations));
    }
    JsonValue::Object(row)
}

const fn baseline_label(baseline: Test262BaselineState) -> &'static str {
    match baseline {
        Test262BaselineState::Unreported => "unreported",
        Test262BaselineState::Emitted => "emitted",
        Test262BaselineState::Osr => "osr",
        Test262BaselineState::Deoptimized => "deoptimized",
        Test262BaselineState::Unavailable => "unavailable",
    }
}

fn truncate_diagnostic(message: &str, max_chars: usize) -> String {
    if message.chars().count() <= max_chars {
        return message.to_owned();
    }
    let mut truncated = message.chars().take(max_chars).collect::<String>();
    truncated.push('…');
    truncated
}

fn extract_frontmatter(source: &str) -> Result<String, Test262Error> {
    let open = source
        .find("/*---")
        .ok_or_else(|| Test262Error::Frontmatter("missing opening /*--- delimiter".to_owned()))?;
    // License comments are common. Valid raw lexer tests may also place hashbang or
    // HTML-close source text before metadata; locate the first metadata block regardless.
    let body_start = open + "/*---".len();
    let close_offset = source[body_start..]
        .find("---*/")
        .ok_or_else(|| Test262Error::Frontmatter("missing closing ---*/ delimiter".to_owned()))?;
    let body_end = body_start + close_offset;
    // Classic Mac CR line endings are valid Test262 input (the CR-preserving
    // Function.prototype.toString tests use them); normalize only the YAML
    // block, never the test source itself.
    Ok(source[body_start..body_end]
        .replace("\r\n", "\n")
        .replace('\r', "\n"))
}

fn frontmatter_from_yaml(value: YamlValue) -> Result<Test262FrontMatter, Test262Error> {
    let YamlValue::Mapping(mut map) = value else {
        return Err(Test262Error::Metadata(
            "frontmatter root must be a mapping".to_owned(),
        ));
    };
    let description = take_optional_string(&mut map, "description")?;
    let info = take_optional_string(&mut map, "info")?;
    let includes = take_string_list(&mut map, "includes")?.unwrap_or_default();
    let flags = take_string_list(&mut map, "flags")?
        .unwrap_or_default()
        .into_iter()
        .collect();
    let features = take_string_list(&mut map, "features")?
        .unwrap_or_default()
        .into_iter()
        .collect();
    let negative = match map.remove("negative") {
        None | Some(YamlValue::Null) => None,
        Some(YamlValue::Mapping(mut negative)) => {
            let phase = take_required_string(&mut negative, "phase", "negative")?;
            let error_type = take_required_string(&mut negative, "type", "negative")?;
            if !matches!(phase.as_str(), "parse" | "resolution" | "runtime") {
                return Err(Test262Error::Metadata(format!(
                    "negative.phase must be parse, resolution, or runtime (got '{phase}')"
                )));
            }
            if !negative.is_empty() {
                return Err(Test262Error::Metadata(
                    "negative contains unsupported keys".to_owned(),
                ));
            }
            Some(NegativeExpectation { phase, error_type })
        }
        Some(_) => {
            return Err(Test262Error::Metadata(
                "negative must be a mapping".to_owned(),
            ));
        }
    };
    Ok(Test262FrontMatter {
        description,
        info,
        includes,
        flags,
        features,
        negative,
        additional_fields: map,
    })
}

fn take_optional_string(
    map: &mut BTreeMap<String, YamlValue>,
    key: &str,
) -> Result<Option<String>, Test262Error> {
    match map.remove(key) {
        None | Some(YamlValue::Null) => Ok(None),
        Some(YamlValue::Scalar(value)) => Ok(Some(value)),
        Some(_) => Err(Test262Error::Metadata(format!(
            "field '{key}' must be a scalar string"
        ))),
    }
}

fn take_required_string(
    map: &mut BTreeMap<String, YamlValue>,
    key: &str,
    context: &str,
) -> Result<String, Test262Error> {
    match map.remove(key) {
        Some(YamlValue::Scalar(value)) if !value.is_empty() => Ok(value),
        _ => Err(Test262Error::Metadata(format!(
            "{context} missing non-empty scalar field '{key}'"
        ))),
    }
}

fn take_string_list(
    map: &mut BTreeMap<String, YamlValue>,
    key: &str,
) -> Result<Option<Vec<String>>, Test262Error> {
    match map.remove(key) {
        None | Some(YamlValue::Null) => Ok(None),
        Some(YamlValue::Sequence(values)) => {
            let mut strings = Vec::with_capacity(values.len());
            for value in values {
                let YamlValue::Scalar(text) = value else {
                    return Err(Test262Error::Metadata(format!(
                        "field '{key}' must contain only scalar strings"
                    )));
                };
                strings.push(text);
            }
            Ok(Some(strings))
        }
        Some(_) => Err(Test262Error::Metadata(format!(
            "field '{key}' must be a sequence"
        ))),
    }
}

fn collect_js_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), Test262Error> {
    let entries = fs::read_dir(dir)
        .map_err(|err| Test262Error::Io(format!("failed to list {}: {err}", dir.display())))?;
    for entry in entries {
        let entry = entry.map_err(|err| Test262Error::Io(format!("dir entry error: {err}")))?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|err| {
            Test262Error::Io(format!("file type error for {}: {err}", path.display()))
        })?;
        if file_type.is_dir() {
            collect_js_files(&path, out)?;
        } else if file_type.is_file()
            && path.extension().and_then(|ext| ext.to_str()) == Some("js")
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| !name.ends_with("_FIXTURE.js"))
        {
            out.push(path);
        }
    }
    Ok(())
}

#[allow(clippy::cast_precision_loss)]
fn json_u64(value: u64) -> JsonValue {
    JsonValue::Number(value as f64)
}

#[derive(Debug)]
struct YamlLine {
    number: usize,
    indent: usize,
    text: String,
}

struct YamlParser {
    lines: Vec<YamlLine>,
    pos: usize,
}

impl YamlParser {
    fn next_content_index(&self) -> Option<usize> {
        (self.pos..self.lines.len()).find(|index| {
            let line = &self.lines[*index];
            !line.text.trim().is_empty() && !strip_yaml_comment(&line.text).trim().is_empty()
        })
    }

    fn parse_mapping(&mut self, indent: usize) -> Result<YamlValue, YamlError> {
        let mut map = BTreeMap::new();
        while let Some(index) = self.next_content_index() {
            let line = &self.lines[index];
            if line.indent < indent {
                break;
            }
            if line.indent != indent {
                return Err(YamlError {
                    line: line.number,
                    message: format!("expected indentation of {indent} spaces"),
                });
            }
            let content = strip_yaml_comment(&line.text).trim_end().to_owned();
            if content == "-" || content.starts_with("- ") {
                return Err(YamlError {
                    line: line.number,
                    message: "sequence item found where mapping key was expected".to_owned(),
                });
            }
            let Some((raw_key, raw_rest)) = content.split_once(':') else {
                return Err(YamlError {
                    line: line.number,
                    message: "expected 'key: value' mapping entry".to_owned(),
                });
            };
            let key = parse_mapping_key(raw_key.trim(), line.number)?;
            if map.contains_key(&key) {
                return Err(YamlError {
                    line: line.number,
                    message: format!("duplicate mapping key '{key}'"),
                });
            }
            self.pos = index + 1;
            let rest = raw_rest.trim_start();
            let value = if rest.is_empty() {
                self.parse_nested_or_null(index, indent)?
            } else if rest.starts_with('|') || rest.starts_with('>') {
                YamlValue::Scalar(self.parse_block_scalar(indent, rest, line.number)?)
            } else {
                parse_block_context_value(rest, line.number)?
            };
            map.insert(key, value);
        }
        Ok(YamlValue::Mapping(map))
    }

    fn parse_nested_or_null(
        &mut self,
        parent_index: usize,
        parent_indent: usize,
    ) -> Result<YamlValue, YamlError> {
        let Some(next) = self.next_content_index() else {
            return Ok(YamlValue::Null);
        };
        let line = &self.lines[next];
        if line.indent <= parent_indent {
            return Ok(YamlValue::Null);
        }
        let content = strip_yaml_comment(&line.text).trim_end().to_owned();
        if content == "-" || content.starts_with("- ") {
            self.parse_sequence(line.indent)
        } else if line.indent == parent_indent {
            Ok(YamlValue::Null)
        } else if line.indent > parent_indent {
            self.parse_mapping(line.indent)
        } else {
            Err(YamlError {
                line: self.lines[parent_index].number,
                message: "invalid nested mapping indentation".to_owned(),
            })
        }
    }

    fn parse_sequence(&mut self, indent: usize) -> Result<YamlValue, YamlError> {
        let mut values = Vec::new();
        while let Some(index) = self.next_content_index() {
            let line = &self.lines[index];
            if line.indent < indent {
                break;
            }
            if line.indent != indent {
                return Err(YamlError {
                    line: line.number,
                    message: format!("expected sequence indentation of {indent} spaces"),
                });
            }
            let content = strip_yaml_comment(&line.text).trim_end().to_owned();
            if content != "-" && !content.starts_with("- ") {
                break;
            }
            self.pos = index + 1;
            let rest = content.strip_prefix('-').unwrap_or_default().trim_start();
            if rest.is_empty() {
                values.push(self.parse_nested_or_null(index, indent)?);
            } else {
                values.push(parse_block_context_value(rest, line.number)?);
            }
        }
        Ok(YamlValue::Sequence(values))
    }

    fn parse_block_scalar(
        &mut self,
        parent_indent: usize,
        header: &str,
        line_number: usize,
    ) -> Result<String, YamlError> {
        let mut chars = header.chars().peekable();
        let style = chars.next().unwrap_or('|');
        let mut chomping = BlockChomping::Clip;
        let mut saw_chomping = false;
        let mut explicit_indent: Option<usize> = None;
        while let Some(ch) = chars.next() {
            if ch.is_whitespace() {
                if chars.any(|rest| !rest.is_whitespace()) {
                    return Err(YamlError {
                        line: line_number,
                        message: "unsupported block scalar header modifiers".to_owned(),
                    });
                }
                break;
            }
            match ch {
                '-' | '+' if !saw_chomping => {
                    saw_chomping = true;
                    chomping = if ch == '-' {
                        BlockChomping::Strip
                    } else {
                        BlockChomping::Keep
                    };
                }
                '1'..='9' if explicit_indent.is_none() => {
                    explicit_indent = Some(usize::from(ch as u8 - b'0'));
                }
                _ => {
                    return Err(YamlError {
                        line: line_number,
                        message: "unsupported block scalar header modifiers".to_owned(),
                    });
                }
            }
        }

        let mut content_lines = Vec::new();
        let mut content_indent: Option<usize> = None;
        while self.pos < self.lines.len() {
            let line = &self.lines[self.pos];
            if line.text.trim().is_empty() {
                content_lines.push(String::new());
                self.pos += 1;
                continue;
            }
            if line.indent <= parent_indent {
                break;
            }
            let baseline = if let Some(indent_width) = explicit_indent {
                parent_indent + indent_width
            } else {
                *content_indent.get_or_insert(line.indent)
            };
            if explicit_indent.is_some() {
                content_indent.get_or_insert(baseline);
            }
            if line.indent < baseline {
                return Err(YamlError {
                    line: line.number,
                    message: "block scalar content indentation decreased inconsistently".to_owned(),
                });
            }
            let raw_line = format!("{}{}", " ".repeat(line.indent - baseline), line.text);
            content_lines.push(raw_line);
            self.pos += 1;
        }
        if content_indent.is_none() && explicit_indent.is_none() {
            return Ok(String::new());
        }

        let scalar = if style == '|' {
            join_literal_block(&content_lines)
        } else {
            join_folded_block(&content_lines)
        };
        Ok(apply_chomping(scalar, chomping))
    }
}

#[derive(Debug, Clone, Copy)]
enum BlockChomping {
    Strip,
    Clip,
    Keep,
}

fn parse_mapping_key(raw: &str, line: usize) -> Result<String, YamlError> {
    if raw.is_empty() {
        return Err(YamlError {
            line,
            message: "mapping key may not be empty".to_owned(),
        });
    }
    if raw.starts_with('"') || raw.starts_with('\'') {
        match parse_flow_value(raw, line)? {
            YamlValue::Scalar(key) => Ok(key),
            _ => Err(YamlError {
                line,
                message: "mapping key must be a scalar".to_owned(),
            }),
        }
    } else {
        Ok(raw.to_owned())
    }
}

fn parse_block_context_value(input: &str, line: usize) -> Result<YamlValue, YamlError> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed == "null" || trimmed == "~" {
        return Ok(YamlValue::Null);
    }
    if trimmed.starts_with('[')
        || trimmed.starts_with('{')
        || trimmed.starts_with('"')
        || trimmed.starts_with('\'')
    {
        return parse_flow_value(trimmed, line);
    }
    // In block context commas and brackets are ordinary characters in YAML plain scalars.
    // Flow delimiters only apply after a flow collection opening token has been seen.
    Ok(YamlValue::Scalar(trimmed.to_owned()))
}

fn parse_flow_value(input: &str, line: usize) -> Result<YamlValue, YamlError> {
    let mut cursor = FlowCursor {
        bytes: input.as_bytes(),
        pos: 0,
        line,
    };
    let value = cursor.parse_value()?;
    cursor.skip_ws();
    if cursor.pos != input.len() {
        return Err(YamlError {
            line,
            message: "unexpected trailing characters after flow value".to_owned(),
        });
    }
    Ok(value)
}

struct FlowCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
    line: usize,
}

impl FlowCursor<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self) -> Result<YamlValue, YamlError> {
        self.skip_ws();
        match self.peek() {
            Some(b'[') => self.parse_flow_sequence(),
            Some(b'{') => self.parse_flow_mapping(),
            Some(b'"') => self.parse_double_quoted().map(YamlValue::Scalar),
            Some(b'\'') => self.parse_single_quoted().map(YamlValue::Scalar),
            Some(_) => {
                let start = self.pos;
                while let Some(byte) = self.peek() {
                    if matches!(byte, b',' | b']' | b'}') {
                        break;
                    }
                    self.pos += 1;
                }
                let raw =
                    std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| YamlError {
                        line: self.line,
                        message: "flow scalar is not valid UTF-8".to_owned(),
                    })?;
                let text = raw.trim();
                if text.is_empty() || text == "null" || text == "~" {
                    Ok(YamlValue::Null)
                } else {
                    Ok(YamlValue::Scalar(text.to_owned()))
                }
            }
            None => Ok(YamlValue::Null),
        }
    }

    fn parse_flow_sequence(&mut self) -> Result<YamlValue, YamlError> {
        self.pos += 1;
        let mut values = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(YamlValue::Sequence(values));
            }
            values.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(YamlValue::Sequence(values));
                }
                _ => {
                    return Err(YamlError {
                        line: self.line,
                        message: "expected ',' or ']' in flow sequence".to_owned(),
                    });
                }
            }
        }
    }

    fn parse_flow_mapping_key(&mut self) -> Result<String, YamlError> {
        self.skip_ws();
        if self.peek() == Some(b'"') {
            return self.parse_double_quoted();
        }
        if self.peek() == Some(b'\'') {
            return self.parse_single_quoted();
        }
        let start = self.pos;
        while let Some(byte) = self.peek() {
            if matches!(byte, b':' | b',' | b'}') {
                break;
            }
            self.pos += 1;
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| YamlError {
            line: self.line,
            message: "flow mapping key is not valid UTF-8".to_owned(),
        })?;
        let key = raw.trim();
        if key.is_empty() {
            return Err(YamlError {
                line: self.line,
                message: "flow mapping key may not be empty".to_owned(),
            });
        }
        Ok(key.to_owned())
    }

    fn parse_flow_mapping(&mut self) -> Result<YamlValue, YamlError> {
        self.pos += 1;
        let mut map = BTreeMap::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Ok(YamlValue::Mapping(map));
            }
            let key = self.parse_flow_mapping_key()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(YamlError {
                    line: self.line,
                    message: "expected ':' in flow mapping".to_owned(),
                });
            }
            self.pos += 1;
            let value = self.parse_value()?;
            if map.insert(key, value).is_some() {
                return Err(YamlError {
                    line: self.line,
                    message: "duplicate flow mapping key".to_owned(),
                });
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(YamlValue::Mapping(map));
                }
                _ => {
                    return Err(YamlError {
                        line: self.line,
                        message: "expected ',' or '}' in flow mapping".to_owned(),
                    });
                }
            }
        }
    }

    fn parse_double_quoted(&mut self) -> Result<String, YamlError> {
        self.pos += 1;
        let mut out = String::new();
        while let Some(byte) = self.peek() {
            self.pos += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => out.push(self.parse_escape()?),
                byte if byte < 0x20 => {
                    return Err(YamlError {
                        line: self.line,
                        message: "unescaped control character in double-quoted scalar".to_owned(),
                    });
                }
                byte if byte.is_ascii() => out.push(char::from(byte)),
                byte => {
                    let width = utf8_width(byte).ok_or_else(|| YamlError {
                        line: self.line,
                        message: "invalid UTF-8 leading byte in quoted scalar".to_owned(),
                    })?;
                    let start = self.pos - 1;
                    let end = start + width;
                    let slice = self.bytes.get(start..end).ok_or_else(|| YamlError {
                        line: self.line,
                        message: "truncated UTF-8 sequence in quoted scalar".to_owned(),
                    })?;
                    let text = std::str::from_utf8(slice).map_err(|_| YamlError {
                        line: self.line,
                        message: "invalid UTF-8 in quoted scalar".to_owned(),
                    })?;
                    out.push_str(text);
                    self.pos = end;
                }
            }
        }
        Err(YamlError {
            line: self.line,
            message: "unterminated double-quoted scalar".to_owned(),
        })
    }

    fn parse_single_quoted(&mut self) -> Result<String, YamlError> {
        self.pos += 1;
        let mut segment_start = self.pos;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            if self.bytes[self.pos] != b'\'' {
                self.pos += 1;
                continue;
            }
            let segment =
                std::str::from_utf8(&self.bytes[segment_start..self.pos]).map_err(|_| {
                    YamlError {
                        line: self.line,
                        message: "invalid UTF-8 in single-quoted scalar".to_owned(),
                    }
                })?;
            out.push_str(segment);
            if self.bytes.get(self.pos + 1) == Some(&b'\'') {
                out.push('\'');
                self.pos += 2;
                segment_start = self.pos;
                continue;
            }
            self.pos += 1;
            return Ok(out);
        }
        Err(YamlError {
            line: self.line,
            message: "unterminated single-quoted scalar".to_owned(),
        })
    }

    fn parse_escape(&mut self) -> Result<char, YamlError> {
        let Some(byte) = self.peek() else {
            return Err(YamlError {
                line: self.line,
                message: "unterminated YAML escape".to_owned(),
            });
        };
        self.pos += 1;
        let escaped = match byte {
            b'0' => '\0',
            b'a' => '\u{7}',
            b'b' => '\u{8}',
            b't' | b'\t' => '\t',
            b'n' => '\n',
            b'v' => '\u{b}',
            b'f' => '\u{c}',
            b'r' => '\r',
            b'e' => '\u{1b}',
            b'"' => '"',
            b'/' => '/',
            b'\\' => '\\',
            b' ' => ' ',
            b'x' => return self.parse_hex_escape(2),
            b'u' => return self.parse_hex_escape(4),
            b'U' => return self.parse_hex_escape(8),
            other => {
                return Err(YamlError {
                    line: self.line,
                    message: format!("unsupported YAML escape '\\{}'", char::from(other)),
                });
            }
        };
        Ok(escaped)
    }

    fn parse_hex_escape(&mut self, digits: usize) -> Result<char, YamlError> {
        let start = self.pos;
        let end = start.saturating_add(digits);
        let Some(slice) = self.bytes.get(start..end) else {
            return Err(YamlError {
                line: self.line,
                message: "truncated hexadecimal YAML escape".to_owned(),
            });
        };
        if !slice.iter().all(u8::is_ascii_hexdigit) {
            return Err(YamlError {
                line: self.line,
                message: "invalid hexadecimal YAML escape".to_owned(),
            });
        }
        self.pos = end;
        let raw = std::str::from_utf8(slice).map_err(|_| YamlError {
            line: self.line,
            message: "invalid hexadecimal escape UTF-8".to_owned(),
        })?;
        let scalar = u32::from_str_radix(raw, 16).map_err(|_| YamlError {
            line: self.line,
            message: "invalid hexadecimal escape digits".to_owned(),
        })?;
        char::from_u32(scalar).ok_or_else(|| YamlError {
            line: self.line,
            message: "YAML escape does not form a Unicode scalar value".to_owned(),
        })
    }
}

fn strip_yaml_comment(text: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut previous_was_ws = true;
    for (index, byte) in text.bytes().enumerate() {
        if escaped {
            escaped = false;
            previous_was_ws = false;
            continue;
        }
        match byte {
            b'\\' if in_double => escaped = true,
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'#' if !in_single && !in_double && previous_was_ws => return text[..index].trim_end(),
            b' ' | b'\t' => previous_was_ws = true,
            _ => previous_was_ws = false,
        }
    }
    text
}

fn join_literal_block(lines: &[String]) -> String {
    let mut out = lines.join("\n");
    if !lines.is_empty() {
        out.push('\n');
    }
    out
}

fn join_folded_block(lines: &[String]) -> String {
    let Some(first) = lines.first() else {
        return String::new();
    };
    let mut out = first.clone();
    for pair in lines.windows(2) {
        let previous = &pair[0];
        let current = &pair[1];
        if previous.is_empty() {
            if current.is_empty() {
                out.push('\n');
            }
        } else if current.is_empty() || previous.starts_with(' ') || current.starts_with(' ') {
            out.push('\n');
        } else {
            out.push(' ');
        }
        out.push_str(current);
    }
    out.push('\n');
    out
}

fn apply_chomping(value: String, chomping: BlockChomping) -> String {
    match chomping {
        BlockChomping::Keep => value,
        BlockChomping::Strip => value.trim_end_matches('\n').to_owned(),
        BlockChomping::Clip => {
            let mut clipped = value.trim_end_matches('\n').to_owned();
            if !clipped.is_empty() {
                clipped.push('\n');
            }
            clipped
        }
    }
}

fn utf8_width(first: u8) -> Option<usize> {
    match first {
        0xC2..=0xDF => Some(2),
        0xE0..=0xEF => Some(3),
        0xF0..=0xF4 => Some(4),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = r#"/*---
description: Addition semantics
info: |
  Addition uses IEEE-754 binary64.
  Second line.
flags: [noStrict, module]
includes: [sta.js, assert.js]
features: [BigInt]
negative:
  phase: runtime
  type: TypeError
custom-field: preserved
---*/
throw new TypeError("x");
"#;

    #[test]
    fn parses_classic_mac_cr_frontmatter() -> Result<(), Test262Error> {
        let metadata = parse_test262_frontmatter(
            "/*---\rdescription: CR metadata\rincludes: [a.js, b.js]\r---*/\r1;\r",
        )?;
        assert_eq!(metadata.description.as_deref(), Some("CR metadata"));
        assert_eq!(metadata.includes, vec!["a.js", "b.js"]);
        Ok(())
    }

    #[test]
    fn parses_test262_frontmatter_yaml() -> Result<(), Test262Error> {
        let metadata = parse_test262_frontmatter(SOURCE)?;
        assert_eq!(metadata.description.as_deref(), Some("Addition semantics"));
        assert_eq!(
            metadata.info.as_deref(),
            Some("Addition uses IEEE-754 binary64.\nSecond line.\n")
        );
        assert!(metadata.flags.contains("noStrict"));
        assert!(metadata.flags.contains("module"));
        assert_eq!(metadata.includes, vec!["sta.js", "assert.js"]);
        assert!(metadata.features.contains("BigInt"));
        assert_eq!(
            metadata.negative,
            Some(NegativeExpectation {
                phase: "runtime".to_owned(),
                error_type: "TypeError".to_owned(),
            })
        );
        assert!(metadata.additional_fields.contains_key("custom-field"));
        Ok(())
    }

    struct ScriptedExecutor;

    impl Test262Executor for ScriptedExecutor {
        fn execute(
            &self,
            tier: Test262Tier,
            _case: &Test262Case,
        ) -> Result<JsCompletion, Test262ExecutionError> {
            if tier == Test262Tier::Tier3PeakOptimizingCompiler {
                Ok(JsCompletion::Normal)
            } else {
                Ok(JsCompletion::Throw {
                    error_type: "TypeError".to_owned(),
                    message: None,
                })
            }
        }
    }

    #[test]
    fn parity_matrix_detects_tier_divergence() -> Result<(), Test262Error> {
        let metadata = parse_test262_frontmatter(SOURCE)?;
        let case = Test262Case {
            test_id: "language/example.js".to_owned(),
            path: PathBuf::from("language/example.js"),
            source: SOURCE.to_owned(),
            metadata,
        };
        let matrix = run_test262_parity_matrix(&[case], &ScriptedExecutor);
        assert_eq!(matrix.cases.len(), 1);
        assert!(!matrix.cases[0].completions_parity);
        assert_eq!(matrix.divergent_cases, vec!["language/example.js"]);
        assert_eq!(
            matrix
                .tier_summaries
                .get(&Test262Tier::Tier0Interpreter)
                .map(|summary| summary.passed),
            Some(1)
        );
        let json = test262_parity_matrix_json(&matrix);
        assert!(json.contains("tier0-interpreter"));
        Ok(())
    }

    #[test]
    fn single_tier_matrix_touches_only_the_requested_tier() -> Result<(), Test262Error> {
        let metadata = parse_test262_frontmatter(SOURCE)?;
        let case = Test262Case {
            test_id: "language/example.js".to_owned(),
            path: PathBuf::from("language/example.js"),
            source: SOURCE.to_owned(),
            metadata,
        };
        let matrix = run_test262_single_tier_matrix(
            std::slice::from_ref(&case),
            &ScriptedExecutor,
            Test262Tier::Tier1BaselineJit,
        );
        assert_eq!(matrix.tier_summaries.len(), 1);
        assert!(
            matrix
                .tier_summaries
                .contains_key(&Test262Tier::Tier1BaselineJit)
        );
        assert_eq!(matrix.cases[0].cells.len(), 1);
        // One tier cannot diverge from itself, and the singled tier's throw does
        // not satisfy the runtime-TypeError metadata through a passing cell.
        assert_eq!(matrix.divergent_cases, [] as [String; 0]);
        let summary = matrix.tier_summaries[&Test262Tier::Tier1BaselineJit];
        assert_eq!(summary.total, 1);
        // This adapter reports no Tier 1 baseline state, and an unreported cell
        // is not evidence that a leaf emitted: no pass is counted.
        assert_eq!(summary.passed, 0);
        assert_eq!(summary.emitted, 0);
        assert_eq!(summary.emitted_not_passed(), 0);
        Ok(())
    }

    #[test]
    fn tier0_oracle_round_trips_and_is_applied() -> Result<(), Test262Error> {
        // A pass/fail oracle must survive a write/read cycle exactly.
        let mut oracle = Test262Tier0Oracle::default();
        assert!(oracle.insert("a/one.js", true));
        assert!(oracle.insert("b/two.js", false));
        assert!(!oracle.insert("a/one.js", false));
        let text = oracle.to_lines();
        let parsed = Test262Tier0Oracle::parse(&text)?;
        assert_eq!(parsed, oracle);
        assert_eq!(parsed.verdict("a/one.js"), Some(true));
        assert_eq!(parsed.verdict("b/two.js"), Some(false));
        assert_eq!(parsed.verdict("c/missing.js"), None);

        assert!(Test262Tier0Oracle::parse("MAYBE x.js\n").is_err());
        assert!(Test262Tier0Oracle::parse("PASS\n").is_err());
        assert!(Test262Tier0Oracle::parse("# comment\n\nPASS x.js\n").is_ok());

        let metadata = parse_test262_frontmatter(SOURCE)?;
        let case = Test262Case {
            test_id: "language/example.js".to_owned(),
            path: PathBuf::from("language/example.js"),
            source: SOURCE.to_owned(),
            metadata,
        };
        let mut matrix = run_test262_parity_matrix(std::slice::from_ref(&case), &ScriptedExecutor);
        matrix.apply_tier0_oracle(&Test262Tier0Oracle::parse("FAIL language/example.js\n")?);
        let agreement = matrix.oracle.as_ref().ok_or_else(|| {
            Test262Error::Metadata("oracle agreement was not recorded".to_owned())
        })?;
        // The scripted adapter never reports Emitted, so there is nothing to
        // compare; the oracle block is still emitted.
        assert_eq!(agreement.compared, 0);
        assert_eq!(agreement.unsupported, [] as [String; 0]);
        assert!(test262_parity_matrix_json(&matrix).contains("\"tier0_oracle\""));
        Ok(())
    }

    /// Reports a published Tier 1 leaf with a normal completion.
    struct EmittingExecutor;

    impl Test262Executor for EmittingExecutor {
        fn execute(
            &self,
            _tier: Test262Tier,
            _case: &Test262Case,
        ) -> Result<JsCompletion, Test262ExecutionError> {
            Ok(JsCompletion::Normal)
        }

        fn execute_detailed(&self, tier: Test262Tier, case: &Test262Case) -> Test262TierRun {
            Test262TierRun {
                baseline: if tier == Test262Tier::Tier1BaselineJit {
                    Test262BaselineState::Emitted
                } else {
                    Test262BaselineState::Unreported
                },
                osr: None,
                variants: Vec::new(),
                outcome: self.execute(tier, case),
            }
        }
    }

    #[test]
    fn tier0_oracle_compares_negative_expectations_after_native_execution()
    -> Result<(), Test262Error> {
        let source = "/*---\ndescription: expected throw\nnegative:\n  phase: runtime\n  type: TypeError\n---*/\n20+22;\n";
        let case = Test262Case {
            test_id: "negative.js".to_owned(),
            path: PathBuf::from("negative.js"),
            source: source.to_owned(),
            metadata: parse_test262_frontmatter(source)?,
        };
        let mut matrix = run_test262_single_tier_matrix(
            &[case],
            &EmittingExecutor,
            Test262Tier::Tier1BaselineJit,
        );
        let summary = matrix.tier_summaries[&Test262Tier::Tier1BaselineJit];
        assert_eq!(summary.emitted_not_passed(), 1);
        for (reference, agreed, regressions) in [
            ("PASS negative.js", 0, vec!["negative.js".to_owned()]),
            ("FAIL negative.js", 1, Vec::new()),
        ] {
            matrix.apply_tier0_oracle(&Test262Tier0Oracle::parse(reference)?);
            let agreement = matrix
                .oracle
                .as_ref()
                .ok_or_else(|| Test262Error::Metadata("missing oracle agreement".to_owned()))?;
            assert_eq!(agreement.compared, 1);
            assert_eq!(agreement.agreed, agreed);
            assert_eq!(agreement.regressions, regressions);
            assert_eq!(agreement.unsupported, [] as [String; 0]);
            let json = test262_parity_matrix_json(&matrix);
            assert!(json.contains("\"regressions\""));
            assert!(json.contains("\"tier1-baseline-jit\": \"failed\""));
        }
        Ok(())
    }

    #[test]
    fn tier0_oracle_flags_an_emitted_pass_the_interpreter_did_not_produce()
    -> Result<(), Test262Error> {
        let source = "/*---\ndescription: emitted\n---*/\n20+22;\n";
        let case = Test262Case {
            test_id: "language/emitted.js".to_owned(),
            path: PathBuf::from("language/emitted.js"),
            source: source.to_owned(),
            metadata: parse_test262_frontmatter(source)?,
        };
        let mut matrix = run_test262_single_tier_matrix(
            std::slice::from_ref(&case),
            &EmittingExecutor,
            Test262Tier::Tier1BaselineJit,
        );
        // The emitted cell is a pass on its own, but the Tier 0 oracle did not
        // pass this case, so it is reported as unsupported rather than counted.
        let summary = matrix.tier_summaries[&Test262Tier::Tier1BaselineJit];
        assert_eq!(summary.emitted, 1);
        assert_eq!(summary.passed, 1);
        matrix.apply_tier0_oracle(&Test262Tier0Oracle::parse("FAIL language/emitted.js\n")?);
        let agreement = matrix.oracle.as_ref().ok_or_else(|| {
            Test262Error::Metadata("oracle agreement was not recorded".to_owned())
        })?;
        assert_eq!(agreement.compared, 1);
        assert_eq!(agreement.agreed, 0);
        assert_eq!(
            agreement.unsupported,
            vec!["language/emitted.js".to_owned()]
        );
        assert_eq!(agreement.missing, 0);
        // An absent oracle row is counted separately, never as agreement.
        matrix.apply_tier0_oracle(&Test262Tier0Oracle::parse("PASS other.js\n")?);
        let agreement = matrix.oracle.as_ref().ok_or_else(|| {
            Test262Error::Metadata("oracle agreement was not recorded".to_owned())
        })?;
        assert_eq!(agreement.compared, 0);
        assert_eq!(agreement.missing, 1);
        Ok(())
    }

    /// Reports a Tier 1 baseline state this crate must never turn into a pass.
    struct DecliningExecutor;

    impl Test262Executor for DecliningExecutor {
        fn execute(
            &self,
            _tier: Test262Tier,
            _case: &Test262Case,
        ) -> Result<JsCompletion, Test262ExecutionError> {
            Ok(JsCompletion::Normal)
        }

        fn execute_detailed(&self, tier: Test262Tier, case: &Test262Case) -> Test262TierRun {
            let baseline = match tier {
                Test262Tier::Tier1BaselineJit => Test262BaselineState::Deoptimized,
                _ => Test262BaselineState::Unavailable,
            };
            Test262TierRun {
                baseline,
                osr: None,
                variants: Vec::new(),
                outcome: self.execute(tier, case),
            }
        }
    }

    #[test]
    fn deoptimized_cells_never_pass_and_are_never_harness_errors() -> Result<(), Test262Error> {
        // A positive test that would "complete normally" must still not count:
        // the adapter reported that the baseline declined to publish a leaf.
        let source = "/*---\ndescription: positive\n---*/\n1 + 1;\n";
        let case = Test262Case {
            test_id: "language/positive.js".to_owned(),
            path: PathBuf::from("language/positive.js"),
            source: source.to_owned(),
            metadata: parse_test262_frontmatter(source)?,
        };
        let matrix = run_test262_parity_matrix(std::slice::from_ref(&case), &DecliningExecutor);
        let summary = matrix.tier_summaries[&Test262Tier::Tier1BaselineJit];
        assert_eq!(summary.total, 1);
        assert_eq!(summary.passed, 0);
        assert_eq!(summary.deoptimized, 1);
        assert_eq!(summary.emitted, 0);
        assert_eq!(summary.harness_errors, 0);
        // Every row is accounted for exactly once.
        assert_eq!(
            summary.emitted + summary.deoptimized + summary.unavailable,
            summary.total
        );
        let tiers = matrix.tier_summaries[&Test262Tier::Tier2FastOptimizingJit];
        assert_eq!(tiers.unavailable, 1);
        assert_eq!(tiers.harness_errors, 0);
        // The evidence file must not call a reported baseline state a harness
        // error: that was the bug that made every deopt look like a failure.
        let json = test262_parity_matrix_json(&matrix);
        assert!(json.contains("\"kind\": \"deoptimized\""), "{json}");
        assert!(!json.contains("\"kind\": \"harness_error\""), "{json}");
        Ok(())
    }

    struct WrongCompletionDecliningExecutor;

    impl Test262Executor for WrongCompletionDecliningExecutor {
        fn execute(
            &self,
            _tier: Test262Tier,
            case: &Test262Case,
        ) -> Result<JsCompletion, Test262ExecutionError> {
            if case.metadata.negative.is_some() {
                Ok(JsCompletion::Normal)
            } else {
                Ok(JsCompletion::Throw {
                    error_type: "ReferenceError".to_owned(),
                    message: Some("unexpected".to_owned()),
                })
            }
        }

        fn execute_detailed(&self, tier: Test262Tier, case: &Test262Case) -> Test262TierRun {
            let baseline = match tier {
                Test262Tier::Tier0Interpreter => Test262BaselineState::Unreported,
                Test262Tier::Tier1BaselineJit | Test262Tier::Tier3PeakOptimizingCompiler => {
                    Test262BaselineState::Deoptimized
                }
                Test262Tier::Tier2FastOptimizingJit => Test262BaselineState::Unavailable,
            };
            Test262TierRun {
                baseline,
                osr: None,
                variants: Vec::new(),
                outcome: self.execute(tier, case),
            }
        }
    }

    struct EmittedErrorExecutor;

    impl Test262Executor for EmittedErrorExecutor {
        fn execute(
            &self,
            _tier: Test262Tier,
            _case: &Test262Case,
        ) -> Result<JsCompletion, Test262ExecutionError> {
            Err(Test262ExecutionError {
                message: "synthetic tier failure".to_owned(),
            })
        }

        fn execute_detailed(&self, tier: Test262Tier, case: &Test262Case) -> Test262TierRun {
            let baseline = if tier == Test262Tier::Tier1BaselineJit {
                Test262BaselineState::Emitted
            } else {
                Test262BaselineState::Unreported
            };
            Test262TierRun {
                baseline,
                osr: None,
                variants: Vec::new(),
                outcome: self.execute(tier, case),
            }
        }
    }

    struct WrongNativeExecutor;

    impl Test262Executor for WrongNativeExecutor {
        fn execute(
            &self,
            _tier: Test262Tier,
            _case: &Test262Case,
        ) -> Result<JsCompletion, Test262ExecutionError> {
            Ok(JsCompletion::Throw {
                error_type: "Test262Error".to_owned(),
                message: Some("wrong native result".to_owned()),
            })
        }

        fn execute_detailed(&self, tier: Test262Tier, case: &Test262Case) -> Test262TierRun {
            let (baseline, outcome) = match tier {
                Test262Tier::Tier0Interpreter => {
                    (Test262BaselineState::Unreported, Ok(JsCompletion::Normal))
                }
                Test262Tier::Tier1BaselineJit => {
                    (Test262BaselineState::Emitted, self.execute(tier, case))
                }
                Test262Tier::Tier2FastOptimizingJit => {
                    (Test262BaselineState::Deoptimized, self.execute(tier, case))
                }
                Test262Tier::Tier3PeakOptimizingCompiler => (
                    Test262BaselineState::Unavailable,
                    Err(Test262ExecutionError {
                        message: "tier3 unavailable".to_owned(),
                    }),
                ),
            };
            Test262TierRun {
                baseline,
                osr: None,
                variants: Vec::new(),
                outcome,
            }
        }
    }

    #[test]
    fn tier_accounting_splits_native_entry_from_correctness() -> Result<(), Test262Error> {
        let pos_src = "/*---\ndescription: positive\n---*/\n1 + 1;\n";
        let case = Test262Case {
            test_id: "pos.js".to_owned(),
            path: PathBuf::from("pos.js"),
            source: pos_src.to_owned(),
            metadata: parse_test262_frontmatter(pos_src)?,
        };
        let matrix = run_test262_parity_matrix(std::slice::from_ref(&case), &WrongNativeExecutor);
        // Tier 0: correct, never native.
        let t0 = matrix.tier_summaries[&Test262Tier::Tier0Interpreter].accounting;
        assert_eq!(t0.correct, 1);
        assert_eq!(t0.wrong, 0);
        assert_eq!(t0.not_compiled, 0);
        assert_eq!(t0.not_run, 0);
        assert_eq!(t0.native_entered, 0);
        // Tier 1: entered native code AND returned the wrong result -> strictly wrong.
        let t1 = matrix.tier_summaries[&Test262Tier::Tier1BaselineJit].accounting;
        assert_eq!(t1.correct, 0);
        assert_eq!(t1.wrong, 1);
        assert_eq!(t1.not_compiled, 0);
        assert_eq!(t1.not_run, 0);
        assert_eq!(t1.native_entered, 1);
        assert_eq!(t1.native_correct, 0);
        assert_eq!(t1.native_wrong, 1);
        assert_eq!(t1.native_error, 0);
        // Tier 2: deoptimized baseline returning a wrong result -> strictly wrong.
        let t2 = matrix.tier_summaries[&Test262Tier::Tier2FastOptimizingJit].accounting;
        assert_eq!(t2.correct, 0);
        assert_eq!(t2.wrong, 1);
        assert_eq!(t2.not_compiled, 0);
        assert_eq!(t2.not_run, 0);
        assert_eq!(t2.native_entered, 0);
        // Tier 3: unavailable error without completion -> strictly not_run.
        let t3 = matrix.tier_summaries[&Test262Tier::Tier3PeakOptimizingCompiler].accounting;
        assert_eq!(t3.correct, 0);
        assert_eq!(t3.wrong, 0);
        assert_eq!(t3.not_compiled, 0);
        assert_eq!(t3.not_run, 1);
        assert_eq!(t3.native_entered, 0);

        let json = test262_parity_matrix_json(&matrix);
        assert!(json.contains("\"accounting\""), "{json}");
        assert!(json.contains("\"native_wrong\": 1"), "{json}");
        assert!(json.contains("\"not_run\": 1"), "{json}");
        Ok(())
    }

    #[test]
    fn unexpected_completion_is_failed_even_when_not_compiled() -> Result<(), Test262Error> {
        let pos_src = "/*---\ndescription: positive\n---*/\n1 + 1;\n";
        let neg_src = "/*---\ndescription: negative\nnegative:\n  phase: runtime\n  type: TypeError\n---*/\nthrow new TypeError('x');\n";
        let cases = vec![
            Test262Case {
                test_id: "pos.js".to_owned(),
                path: PathBuf::from("pos.js"),
                source: pos_src.to_owned(),
                metadata: parse_test262_frontmatter(pos_src)?,
            },
            Test262Case {
                test_id: "neg.js".to_owned(),
                path: PathBuf::from("neg.js"),
                source: neg_src.to_owned(),
                metadata: parse_test262_frontmatter(neg_src)?,
            },
        ];
        let matrix = run_test262_parity_matrix(&cases, &WrongCompletionDecliningExecutor);
        let json = test262_parity_matrix_json(&matrix);
        assert!(json.contains("\"tier0-interpreter\": \"failed\""), "{json}");
        assert!(
            json.contains("\"tier1-baseline-jit\": \"failed\""),
            "{json}"
        );
        assert!(
            json.contains("\"tier2-fast-optimizing-jit\": \"failed\""),
            "{json}"
        );
        assert!(
            json.contains("\"tier3-peak-optimizing-compiler\": \"failed\""),
            "{json}"
        );
        assert!(
            !json.contains("\"tier1-baseline-jit\": \"deoptimized\""),
            "{json}"
        );
        assert!(
            !json.contains("\"tier2-fast-optimizing-jit\": \"unavailable\""),
            "{json}"
        );
        assert!(
            !json.contains("\"tier3-peak-optimizing-compiler\": \"deoptimized\""),
            "{json}"
        );
        assert!(json.contains("\"kind\": \"completion\""), "{json}");
        assert!(!json.contains("\"kind\": \"deoptimized\""), "{json}");
        assert!(!json.contains("\"kind\": \"unavailable\""), "{json}");
        assert!(json.contains("\"compiled_coverage\""), "{json}");
        assert!(json.contains("\"deoptimized_failed\": 2"), "{json}");
        assert!(json.contains("\"unavailable_failed\": 2"), "{json}");
        let err_matrix = run_test262_single_tier_matrix(
            &cases[..1],
            &EmittedErrorExecutor,
            Test262Tier::Tier1BaselineJit,
        );
        assert_eq!(
            err_matrix.tier_summaries[&Test262Tier::Tier1BaselineJit].harness_errors,
            1
        );
        let err_json = test262_parity_matrix_json(&err_matrix);
        assert!(
            err_json.contains("\"tier1-baseline-jit\": \"error\""),
            "{err_json}"
        );
        assert!(
            err_json.contains("\"kind\": \"harness_error\""),
            "{err_json}"
        );
        Ok(())
    }

    #[test]
    fn upstream_yaml_flow_mapping_quotes_and_keep_chomping() -> Result<(), Test262Error> {
        let negative = parse_test262_yaml("negative: {phase: runtime, type: TypeError}")?;
        let YamlValue::Mapping(root) = negative else {
            return Err(Test262Error::Metadata("root not mapping".to_owned()));
        };
        assert!(matches!(root.get("negative"), Some(YamlValue::Mapping(_))));
        let metadata = parse_test262_frontmatter(
            "/*---\ndescription: 'don''t break'\nnegative: {phase: runtime, type: TypeError}\n---*/\n",
        )?;
        assert_eq!(metadata.description.as_deref(), Some("don't break"));
        assert_eq!(
            metadata.negative,
            Some(NegativeExpectation {
                phase: "runtime".to_owned(),
                error_type: "TypeError".to_owned(),
            })
        );
        let yaml = parse_test262_yaml("info: |+\n  first\n\n\nnext: x")?;
        let YamlValue::Mapping(root) = yaml else {
            return Err(Test262Error::Metadata("root not mapping".to_owned()));
        };
        assert_eq!(
            root.get("info"),
            Some(&YamlValue::Scalar("first\n\n\n".to_owned()))
        );
        Ok(())
    }

    #[test]
    fn upstream_plain_scalars_and_folded_modifiers_match_yaml() -> Result<(), Test262Error> {
        let yaml = parse_test262_yaml(
            "description: commas, brackets [like this], and colons: remain plain\ninfo: >+\n  folded\n  line\n\n\n",
        )?;
        let YamlValue::Mapping(root) = yaml else {
            return Err(Test262Error::Metadata("root not mapping".to_owned()));
        };
        assert_eq!(
            root.get("description"),
            Some(&YamlValue::Scalar(
                "commas, brackets [like this], and colons: remain plain".to_owned()
            ))
        );
        assert_eq!(
            root.get("info"),
            Some(&YamlValue::Scalar("folded line\n\n\n".to_owned()))
        );
        let folded = parse_test262_yaml("info: >\n  first\n\n  next\n")?;
        let YamlValue::Mapping(root) = folded else {
            return Err(Test262Error::Metadata("root not mapping".to_owned()));
        };
        assert_eq!(
            root.get("info"),
            Some(&YamlValue::Scalar("first\nnext\n".to_owned()))
        );
        Ok(())
    }

    #[test]
    fn accepts_test262_license_comments_before_frontmatter() -> Result<(), Test262Error> {
        let metadata = parse_test262_frontmatter(
            "// Copyright (C) Example. All rights reserved.\n// BSD license found in LICENSE.\n\n/*---\ndescription: >\n  Folded license-compatible\n  description text\nflags: [noStrict]\n---*/\n",
        )?;
        assert_eq!(
            metadata.description.as_deref(),
            Some("Folded license-compatible description text\n")
        );
        assert!(
            parse_test262_frontmatter(
                "#! intentional-hashbang\n/*---\ndescription: hashbang raw test\n---*/"
            )
            .is_ok()
        );
        Ok(())
    }

    #[test]
    fn rejects_malformed_yaml_and_frontmatter() {
        assert!(parse_test262_frontmatter("throw 0;").is_err());
        assert!(parse_test262_yaml("a: [1,\n").is_err());
        assert!(parse_test262_yaml("a:\n  b: 1\n c: 2").is_err());
        assert!(
            parse_test262_frontmatter(
                "/*---\nnegative:\n  phase: invalid\n  type: TypeError\n---*/\n"
            )
            .is_err()
        );
    }
}
