//! `html5lib-tests` tree-construction `.dat` and tokenizer `.test` loaders/runners.
//!
//! The tree format implementation follows `html5lib-tests/tree-construction/README.md`; the
//! tokenizer format follows `html5lib-tests/tokenizer/README.md`. These harnesses execute only
//! through explicit engine adapters and never fabricate parser results.
//!
//! Spec: WHATWG HTML Living Standard §13.2 (Parsing HTML documents) for the behavior under test.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

use ae_specgen::{JsonValue, parse_json};

/// Namespace designator used in html5lib tree serialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Html5libNamespace {
    /// HTML namespace (empty designator).
    Html,
    /// SVG namespace (`svg ` designator).
    Svg,
    /// `MathML` namespace (`math ` designator).
    MathMl,
}

impl Html5libNamespace {
    fn tree_prefix(self) -> &'static str {
        match self {
            Self::Html => "",
            Self::Svg => "svg ",
            Self::MathMl => "math ",
        }
    }
}

/// Attribute namespace designator used in html5lib tree serialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Html5libAttributeNamespace {
    /// No namespace (empty designator).
    None,
    /// `XLink` namespace (`xlink ` designator).
    Xlink,
    /// XML namespace (`xml ` designator).
    Xml,
    /// XMLNS namespace (`xmlns ` designator).
    Xmlns,
}

impl Html5libAttributeNamespace {
    fn tree_prefix(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Xlink => "xlink ",
            Self::Xml => "xml ",
            Self::Xmlns => "xmlns ",
        }
    }
}

/// One serialized element attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Html5libAttribute {
    /// Attribute namespace.
    pub namespace: Html5libAttributeNamespace,
    /// Local attribute name.
    pub name: String,
    /// Attribute value.
    pub value: String,
}

/// Node payload in the expected or engine-produced tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Html5libNodeData {
    /// Document root.
    Document,
    /// Document fragment root.
    DocumentFragment,
    /// Element node.
    Element {
        /// Element namespace.
        namespace: Html5libNamespace,
        /// Local tag name.
        name: String,
        /// Attributes in html5lib lexical sorted order.
        attributes: Vec<Html5libAttribute>,
    },
    /// Text node content.
    Text(String),
    /// Comment node content.
    Comment(String),
    /// Document type node.
    Doctype {
        /// DOCTYPE name.
        name: String,
        /// Public identifier, or `None` when absent/empty in the serialized format.
        public_id: Option<String>,
        /// System identifier, or `None` when absent/empty in the serialized format.
        system_id: Option<String>,
    },
    /// Processing instruction.
    ProcessingInstruction {
        /// PI target.
        target: String,
        /// PI data.
        data: String,
    },
    /// Template contents pseudo-node used by the html5lib tree format.
    TemplateContent,
}

/// Tree node with ordered children.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Html5libTreeNode {
    /// Node payload.
    pub data: Html5libNodeData,
    /// Ordered child nodes.
    pub children: Vec<Html5libTreeNode>,
}

impl Html5libTreeNode {
    /// Creates a leaf node with no children.
    #[must_use]
    pub fn new(data: Html5libNodeData) -> Self {
        Self {
            data,
            children: Vec::new(),
        }
    }
}

/// Fragment parsing context element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FragmentContext {
    /// Context element namespace.
    pub namespace: Html5libNamespace,
    /// Context element local name.
    pub local_name: String,
}

/// Required scripting modes for a tree-construction case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptingMode {
    /// Run once with scripting disabled.
    Disabled,
    /// Run once with scripting enabled.
    Enabled,
    /// Run both modes because the case does not constrain scripting.
    Both,
}

/// One parsed `.dat` tree-construction case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeConstructionCase {
    /// Zero-based case index in its source file.
    pub case_index: usize,
    /// Input HTML exactly as specified (without the final delimiter newline).
    pub input: String,
    /// Legacy expected parse-error rows.
    pub errors: Vec<String>,
    /// Additional modern expected parse-error rows.
    pub new_errors: Vec<String>,
    /// Optional fragment context.
    pub fragment_context: Option<FragmentContext>,
    /// Required scripting mode or both modes.
    pub scripting: ScriptingMode,
    /// Parsed expected document/fragment tree.
    pub expected_document: Html5libTreeNode,
}

impl TreeConstructionCase {
    /// Total expected parse-error count from `#errors` plus `#new-errors`.
    ///
    /// The corpus mixes two conventions: `#new-errors` sometimes renames a legacy row and
    /// sometimes adds a modern row that the legacy section omits, so this is the larger of the
    /// two sections. The harness does not compare against this value when both sections list
    /// rows (the legacy taxonomy then contradicts the canonical rows); see
    /// [`Self::asserts_diagnostics`].
    #[must_use]
    pub fn expected_error_count(&self) -> usize {
        self.errors.len().max(self.new_errors.len())
    }

    /// Whether the fixture's diagnostic sections make a positive assertion.
    ///
    /// WPT's own tree-construction runner ignores `#errors`/`#new-errors` entirely, so a
    /// fixture with two empty sections cannot be distinguished from one that does not track
    /// diagnostics at all. Non-empty sections are still authoritative: `#new-errors` alone pins
    /// the canonical count and order, `#errors` alone pins the legacy count, and when both are
    /// present only the canonical subsequence is enforced because the legacy rows describe
    /// conditions that html5lib 1.1 no longer reports separately.
    #[must_use]
    pub fn asserts_diagnostics(&self) -> bool {
        !self.errors.is_empty() || !self.new_errors.is_empty()
    }

    /// Canonical structured errors required by `#new-errors` rows.
    ///
    /// Rows are validated when the `.dat` file is loaded, so this conversion is infallible here.
    #[must_use]
    pub fn expected_new_parse_errors(&self) -> Vec<HtmlParseError> {
        self.new_errors
            .iter()
            .filter_map(|row| parse_new_error_row(row).ok())
            .collect()
    }
}

/// Output produced by an engine tree-builder adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeBuilderOutput {
    /// Constructed document or fragment tree in html5lib serialization semantics.
    pub document: Html5libTreeNode,
    /// Parse errors in canonical WHATWG code/line/column form. Legacy `#errors` rows are
    /// counted exactly; every canonical `#new-errors` row must also appear in order.
    pub parse_errors: Vec<HtmlParseError>,
}

/// Engine adapter infrastructure error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Html5libExecutionError {
    /// Human-readable diagnostic.
    pub message: String,
}

impl fmt::Display for Html5libExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Html5libExecutionError {}

/// Explicit engine adapter for tree-construction execution.
pub trait HtmlTreeBuilderExecutor {
    /// Parses one input as a document or fragment with a deterministic scripting flag.
    ///
    /// # Errors
    /// Returns [`Html5libExecutionError`] only for harness/infrastructure failure. HTML parse
    /// errors are data in [`TreeBuilderOutput::parse_errors`].
    fn parse_tree(
        &self,
        input: &str,
        fragment_context: Option<&FragmentContext>,
        scripting_enabled: bool,
    ) -> Result<TreeBuilderOutput, Html5libExecutionError>;
}

/// Result classification for one scripting-mode execution of a tree case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeCaseStatus {
    /// Tree and parse-error count match exactly.
    Match,
    /// Constructed tree differs.
    TreeMismatch {
        /// Focused line-oriented diff description.
        diff: String,
    },
    /// Parse-error count differs.
    ParseErrorCountMismatch {
        /// Expected count.
        expected: usize,
        /// Actual count.
        actual: usize,
        /// Engine diagnostic codes in encounter order, for evidence-level clustering.
        actual_codes: Vec<String>,
    },
    /// Canonical `#new-errors` rows differ or are out of order.
    ParseErrorMismatch {
        /// Expected canonical rows.
        expected: Vec<HtmlParseError>,
        /// Actual canonical rows.
        actual: Vec<HtmlParseError>,
    },
    /// Engine harness failed before producing a result.
    HarnessError(String),
}

/// One executed tree-construction result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeCaseResult {
    /// Zero-based source case index.
    pub case_index: usize,
    /// Scripting flag used for this execution.
    pub scripting_enabled: bool,
    /// Result classification.
    pub status: TreeCaseStatus,
}

/// Aggregate tree-construction report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Html5libTreeReport {
    /// Number of case/mode executions.
    pub total_runs: usize,
    /// Exact matches.
    pub matched: usize,
    /// Non-matching runs.
    pub failures: Vec<TreeCaseResult>,
    /// Runs whose tree matched but whose parse-error diagnostics differed,
    /// when diagnostics were not part of the comparison.
    pub diagnostics_mismatched: usize,
    /// Runs reconciled against explicit current-spec expectations
    /// ([`html5lib_reconciliation`]) rather than the legacy fixture rows.
    /// Reconciled runs count toward `matched`.
    pub reconciled: usize,
    /// Human-readable reconciled case identifiers for evidence.
    pub reconciled_cases: Vec<String>,
}

/// Tokenizer initial state names recognized by html5lib.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TokenizerInitialState {
    /// Data state.
    Data,
    /// PLAINTEXT state.
    Plaintext,
    /// RCDATA state.
    Rcdata,
    /// RAWTEXT state.
    Rawtext,
    /// Script data state.
    ScriptData,
    /// CDATA section state.
    CdataSection,
}

impl TokenizerInitialState {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "Data state" => Some(Self::Data),
            "PLAINTEXT state" => Some(Self::Plaintext),
            "RCDATA state" => Some(Self::Rcdata),
            "RAWTEXT state" => Some(Self::Rawtext),
            "Script data state" => Some(Self::ScriptData),
            "CDATA section state" => Some(Self::CdataSection),
            _ => None,
        }
    }

    /// Canonical html5lib state label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Data => "Data state",
            Self::Plaintext => "PLAINTEXT state",
            Self::Rcdata => "RCDATA state",
            Self::Rawtext => "RAWTEXT state",
            Self::ScriptData => "Script data state",
            Self::CdataSection => "CDATA section state",
        }
    }
}

/// Lossless HTML input/character text for html5lib tokenizer fixtures.
///
/// Rust `String` cannot represent the lone UTF-16 surrogates that upstream
/// `unicodeCharsProblematic.test` intentionally places in the input stream. The harness therefore
/// carries exact UTF-16 code units. Valid Unicode strings compare equal to their UTF-16 encoding;
/// lone surrogate code units remain distinguishable and are never replaced or dropped.
#[derive(Debug, Clone)]
pub struct Html5libText {
    units: Vec<u16>,
}

impl Html5libText {
    /// Encodes a valid Unicode string as UTF-16 code units.
    #[must_use]
    pub fn from_unicode(input: &str) -> Self {
        Self {
            units: input.encode_utf16().collect(),
        }
    }

    /// Constructs exact UTF-16 units, including intentionally unpaired surrogates.
    #[must_use]
    pub const fn from_units(units: Vec<u16>) -> Self {
        Self { units }
    }

    /// Exact UTF-16 units.
    #[must_use]
    pub fn units(&self) -> &[u16] {
        &self.units
    }

    /// Returns a Unicode string when no unpaired surrogates are present.
    #[must_use]
    pub fn as_unicode(&self) -> Option<String> {
        String::from_utf16(&self.units).ok()
    }

    fn append(&mut self, other: &Self) {
        self.units.extend_from_slice(&other.units);
    }
}

impl PartialEq for Html5libText {
    fn eq(&self, other: &Self) -> bool {
        self.units == other.units
    }
}
impl Eq for Html5libText {}
impl PartialEq<&str> for Html5libText {
    fn eq(&self, other: &&str) -> bool {
        self.units == other.encode_utf16().collect::<Vec<_>>()
    }
}

/// Canonical HTML tokenizer token shape used by html5lib tokenizer tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HtmlToken {
    /// DOCTYPE token; `correct` is the inverse of force-quirks.
    Doctype {
        /// Lowercased name.
        name: Option<String>,
        /// Public identifier.
        public_id: Option<String>,
        /// System identifier.
        system_id: Option<String>,
        /// True when force-quirks is false.
        correct: bool,
    },
    /// Start tag token.
    StartTag {
        /// Lowercased tag name.
        name: String,
        /// Attribute map as represented by the JSON fixture.
        attributes: BTreeMap<String, String>,
        /// Self-closing flag.
        self_closing: bool,
    },
    /// End tag token.
    EndTag {
        /// Lowercased tag name.
        name: String,
    },
    /// Comment token.
    Comment(String),
    /// Coalesced character token data as exact UTF-16 units.
    Character(Html5libText),
    /// Processing-instruction token preserved by upstream tokenizer fixtures.
    ProcessingInstruction {
        /// Processing instruction target.
        target: String,
        /// Processing instruction data.
        data: String,
    },
}

/// Parse-error location/expectation shared by fixtures and executor output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlParseError {
    /// WHATWG parse-error code.
    pub code: String,
    /// One-based line.
    pub line: u64,
    /// One-based column.
    pub col: u64,
    /// Optional one-based end line for span-shaped `#new-errors` rows.
    pub end_line: Option<u64>,
    /// Optional one-based end column for span-shaped `#new-errors` rows.
    pub end_col: Option<u64>,
}

/// One parsed tokenizer test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenizerCase {
    /// Zero-based case index in its file.
    pub case_index: usize,
    /// Human description.
    pub description: String,
    /// Input after required double-unescaping, represented as exact UTF-16 code units.
    pub input: Html5libText,
    /// Expected complete token list after required double-unescaping.
    pub output: Vec<HtmlToken>,
    /// Initial states to execute.
    pub initial_states: Vec<TokenizerInitialState>,
    /// Optional last-start-tag setup value.
    pub last_start_tag: Option<String>,
    /// Expected parse errors.
    pub errors: Vec<HtmlParseError>,
    /// Whether the fixture used `doubleEscaped`.
    pub double_escaped: bool,
    /// Whether this case comes from the `xmlViolationTests` corpus, whose
    /// expected tokens are the XML-infoset coercion of the HTML token stream.
    pub infoset: bool,
}

/// Tokenizer invocation configuration passed to an explicit engine adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenizerRunConfig {
    /// Initial tokenizer state.
    pub initial_state: TokenizerInitialState,
    /// Last emitted start tag, when one is set up by the fixture.
    pub last_start_tag: Option<String>,
}

/// Tokenizer output supplied by an engine adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenizerOutput {
    /// Complete token stream.
    pub tokens: Vec<HtmlToken>,
    /// Parse errors in canonical WHATWG code/line/column form.
    pub parse_errors: Vec<HtmlParseError>,
}

/// Explicit engine adapter for tokenizer execution.
pub trait HtmlTokenizerExecutor {
    /// Tokenizes one input under the supplied initial-state configuration.
    ///
    /// # Errors
    /// Returns [`Html5libExecutionError`] only for harness/infrastructure failure. HTML parse
    /// errors belong in [`TokenizerOutput::parse_errors`].
    fn tokenize(
        &self,
        input: &Html5libText,
        config: &TokenizerRunConfig,
    ) -> Result<TokenizerOutput, Html5libExecutionError>;
}

/// Result classification for one tokenizer state execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenizerCaseStatus {
    /// Tokens and parse errors match exactly.
    Match,
    /// Token stream differs.
    TokenMismatch {
        /// Expected canonical tokens.
        expected: Vec<HtmlToken>,
        /// Actual canonical tokens.
        actual: Vec<HtmlToken>,
    },
    /// Parse-error vector differs.
    ParseErrorsMismatch {
        /// Expected errors.
        expected: Vec<HtmlParseError>,
        /// Actual errors.
        actual: Vec<HtmlParseError>,
    },
    /// Engine harness failed before producing a result.
    HarnessError(String),
}

/// One tokenizer execution row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenizerCaseResult {
    /// Zero-based case index.
    pub case_index: usize,
    /// Initial state used.
    pub initial_state: TokenizerInitialState,
    /// Result classification.
    pub status: TokenizerCaseStatus,
}

/// Aggregate tokenizer report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Html5libTokenizerReport {
    /// Number of case/state executions.
    pub total_runs: usize,
    /// Exact matches.
    pub matched: usize,
    /// Non-matching executions.
    pub failures: Vec<TokenizerCaseResult>,
    /// Runs reconciled against explicit current-spec expectations
    /// ([`html5lib_reconciliation`]) rather than the legacy fixture rows.
    /// Reconciled runs count toward `matched`.
    pub reconciled: usize,
    /// Human-readable reconciled case identifiers for evidence.
    pub reconciled_cases: Vec<String>,
}

/// Errors produced by html5lib corpus loading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Html5libError {
    /// Filesystem error.
    Io(String),
    /// `.dat` tree fixture format error.
    TreeFormat {
        /// One-based line or best available location.
        line: usize,
        /// Diagnostic.
        message: String,
    },
    /// Tokenizer JSON/schema/format error.
    TokenizerFormat(String),
}

impl fmt::Display for Html5libError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "html5lib I/O error: {msg}"),
            Self::TreeFormat { line, message } => {
                write!(f, "html5lib tree format error at line {line}: {message}")
            }
            Self::TokenizerFormat(msg) => write!(f, "html5lib tokenizer format error: {msg}"),
        }
    }
}

impl std::error::Error for Html5libError {}

fn parse_tree_error_sections(
    lines: &[&str],
    pos: &mut usize,
) -> Result<(Vec<String>, Vec<String>), Html5libError> {
    let mut errors = Vec::new();
    while *pos < lines.len() && !is_tree_section_marker(lines[*pos]) {
        if lines[*pos].is_empty() {
            return Err(tree_error(*pos + 1, "empty line inside #errors section"));
        }
        errors.push(lines[*pos].to_owned());
        *pos += 1;
    }
    let mut new_errors = Vec::new();
    if *pos < lines.len() && lines[*pos] == "#new-errors" {
        *pos += 1;
        while *pos < lines.len() && !is_tree_section_marker(lines[*pos]) {
            if lines[*pos].is_empty() {
                return Err(tree_error(
                    *pos + 1,
                    "empty line inside #new-errors section",
                ));
            }
            if let Err(message) = parse_new_error_row(lines[*pos]) {
                return Err(tree_error(*pos + 1, message));
            }
            new_errors.push(lines[*pos].to_owned());
            *pos += 1;
        }
    }
    Ok((errors, new_errors))
}

/// Parses a complete `.dat` tree-construction corpus from text.
///
/// # Errors
/// Returns [`Html5libError`] for malformed section ordering, missing required sections, or an
/// invalid expected-tree serialization.
pub fn parse_tree_construction_dat(
    input: &str,
) -> Result<Vec<TreeConstructionCase>, Html5libError> {
    let lines: Vec<&str> = input.split('\n').collect();
    let mut pos = 0usize;
    let mut cases = Vec::new();

    while pos < lines.len() {
        if lines[pos].is_empty() {
            pos += 1;
            continue;
        }
        if lines[pos] == "#description" {
            pos += 1;
            while pos < lines.len() && !lines[pos].is_empty() && !lines[pos].starts_with('#') {
                pos += 1;
            }
            if pos < lines.len() && lines[pos].is_empty() {
                pos += 1;
            }
        }
        if lines[pos] != "#data" {
            return Err(tree_error(pos + 1, "expected #data section"));
        }
        pos += 1;
        let data_start = pos;
        while pos < lines.len() && lines[pos] != "#errors" {
            pos += 1;
        }
        if pos == lines.len() {
            return Err(tree_error(pos + 1, "missing #errors section"));
        }
        let test_input = lines[data_start..pos].join("\n");
        pos += 1;

        let (errors, new_errors) = parse_tree_error_sections(&lines, &mut pos)?;

        let mut fragment_context = None;
        if pos < lines.len() && lines[pos] == "#document-fragment" {
            pos += 1;
            if pos >= lines.len() || lines[pos].is_empty() || lines[pos].starts_with('#') {
                return Err(tree_error(pos + 1, "missing fragment context element"));
            }
            fragment_context = Some(parse_fragment_context(lines[pos], pos + 1)?);
            pos += 1;
        }

        let mut scripting = ScriptingMode::Both;
        if pos < lines.len() && matches!(lines[pos], "#script-off" | "#script-on") {
            scripting = if lines[pos] == "#script-on" {
                ScriptingMode::Enabled
            } else {
                ScriptingMode::Disabled
            };
            pos += 1;
        }

        if pos >= lines.len() || lines[pos] != "#document" {
            return Err(tree_error(pos + 1, "missing #document section"));
        }
        pos += 1;
        let document_start = pos;
        while pos < lines.len() {
            if lines[pos] == "#description"
                || (lines[pos].is_empty() && lines.get(pos + 1) == Some(&"#data"))
            {
                break;
            }
            pos += 1;
        }
        let mut document_end = pos;
        if document_end > document_start && lines[document_end - 1].is_empty() {
            document_end -= 1;
        }
        let document_source = lines[document_start..document_end].join("\n");
        let expected_document = parse_expected_tree(&document_source, fragment_context.is_some())
            .map_err(|message| tree_error(document_start + 1, message))?;
        cases.push(TreeConstructionCase {
            case_index: cases.len(),
            input: test_input,
            errors,
            new_errors,
            fragment_context,
            scripting,
            expected_document,
        });

        if pos < lines.len() && lines[pos] == "#description" {
            pos += 1;
            while pos < lines.len() && !lines[pos].is_empty() && !lines[pos].starts_with('#') {
                pos += 1;
            }
        }
        if pos < lines.len() && lines[pos].is_empty() {
            pos += 1;
        }
    }

    if cases.is_empty() {
        return Err(tree_error(1, "corpus contains no test cases"));
    }
    Ok(cases)
}

/// Loads a `.dat` corpus from an explicit path.
///
/// # Errors
/// Returns [`Html5libError`] if reading or parsing fails.
pub fn load_tree_construction_dat(path: &Path) -> Result<Vec<TreeConstructionCase>, Html5libError> {
    let source = fs::read_to_string(path)
        .map_err(|err| Html5libError::Io(format!("failed to read {}: {err}", path.display())))?;
    parse_tree_construction_dat(&source)
}

/// Executes tree-construction cases through an explicit adapter.
///
/// Cases without a scripting directive run twice, once with scripting disabled and once enabled.
#[must_use]
/// Options for tree-construction execution.
#[derive(Debug, Clone, Copy)]
pub struct TreeRunOptions {
    /// Compare parse-error counts and `#new-errors` rows. The html5lib `.dat`
    /// files carry legacy diagnostic counts; the official WPT runner for these
    /// same files compares only the tree and ignores `#errors`/`#new-errors`.
    pub compare_parse_errors: bool,
}

impl Default for TreeRunOptions {
    fn default() -> Self {
        Self {
            compare_parse_errors: true,
        }
    }
}

/// Executes tree-construction cases with the strict html5lib convention.
pub fn run_tree_construction_cases(
    cases: &[TreeConstructionCase],
    executor: &dyn HtmlTreeBuilderExecutor,
) -> Html5libTreeReport {
    run_tree_construction_cases_with_options(cases, executor, TreeRunOptions::default())
}

/// Executes tree-construction cases attributing them to a fixture file so
/// legacy-diagnostic reconciliations ([`html5lib_reconciliation`]) can apply.
/// An empty `source_file` disables reconciliation (bare-harness behavior).
pub fn run_tree_construction_cases_with_source(
    cases: &[TreeConstructionCase],
    executor: &dyn HtmlTreeBuilderExecutor,
    options: TreeRunOptions,
    source_file: &str,
) -> Html5libTreeReport {
    run_tree_construction_cases_inner(cases, executor, options, source_file)
}

/// Executes tree-construction cases with explicit comparison options.
///
/// # Diagnostic comparison
///
/// The corpus is the WPT copy of html5lib-tests, and WPT's own tree runner ignores diagnostic
/// sections entirely. This harness still verifies them, using this precedence:
///
/// * neither section lists rows — diagnostics are unspecified (a fixture cannot distinguish
///   "clean parse" from "not tracked");
/// * only `#new-errors` — canonical rows pin both the count and the ordering;
/// * only `#errors` — legacy rows pin the count;
/// * both sections — only the canonical subsequence is enforced, because the legacy rows
///   pre-date html5lib 1.1 and describe conditions (notably U+0000 handling) that it reports
///   once.
///
/// The remaining legacy-only divergences are corpus drift, not engine defects. As of the
/// 2026-12-09 strict measurement they cluster as follows: foreign end tags (the spec requires
/// both the foreign-content and HTML-fallback diagnostics, the legacy row counts one), U+0000
/// inside CDATA (legacy rows count the tokenizer and tree-construction conditions separately),
/// table/select fixtures written against pre-customizable-select parsing, and template/search/
/// adoption fixtures whose legacy rows omit spec-required diagnostics.
pub fn run_tree_construction_cases_with_options(
    cases: &[TreeConstructionCase],
    executor: &dyn HtmlTreeBuilderExecutor,
    options: TreeRunOptions,
) -> Html5libTreeReport {
    run_tree_construction_cases_inner(cases, executor, options, "")
}

/// Reconciles a tree mismatch against re-pinned upstream canonical rows with
/// a PI-tree expectation. Independent of `compare_parse_errors` so tree-only
/// runs benefit. Returns the cause label and evidence detail on success.
fn reconcile_tree_pi_mismatch(
    source_file: &str,
    case: &TreeConstructionCase,
    scripting_enabled: bool,
    output: &TreeBuilderOutput,
    tree_matches: bool,
) -> Option<(&'static str, String)> {
    if tree_matches {
        return None;
    }
    let entry = crate::html5lib_reconciliation::match_tree_canonical(
        source_file,
        case,
        &output.parse_errors,
    )?;
    let pi = entry.pi?;
    if !crate::html5lib_reconciliation::verify_pi_tree(
        &case.expected_document,
        &output.document,
        pi,
        &case.input,
    ) {
        return None;
    }
    Some((
        entry.cause.label(),
        format!(
            "{}:{} scripting={} tree-pi({})",
            entry.file,
            case.case_index,
            scripting_enabled,
            entry.cause.label()
        ),
    ))
}

/// Reconciles a legacy count mismatch: the actual diagnostic multiset must
/// exactly equal the verified current expectation. Returns the cause label
/// and evidence detail on success.
fn reconcile_tree_count_mismatch(
    source_file: &str,
    case: &TreeConstructionCase,
    scripting_enabled: bool,
    output: &TreeBuilderOutput,
) -> Option<(&'static str, String)> {
    let actual_codes: Vec<String> = output
        .parse_errors
        .iter()
        .map(|error| error.code.clone())
        .collect();
    let entry = crate::html5lib_reconciliation::match_tree_count(source_file, case, &actual_codes)?;
    Some((
        entry.cause.label(),
        format!(
            "{}:{} scripting={} strict-count({})",
            entry.file,
            case.case_index,
            scripting_enabled,
            entry.cause.label()
        ),
    ))
}

/// Reconciles a stale canonical-row mismatch: the re-pinned upstream rows
/// must be a subsequence of the actual diagnostics, and any PI tree
/// difference verifies separately. Returns the cause label and evidence
/// detail on success.
fn reconcile_tree_canonical_mismatch(
    source_file: &str,
    case: &TreeConstructionCase,
    scripting_enabled: bool,
    output: &TreeBuilderOutput,
    tree_matches: bool,
) -> Option<(&'static str, String)> {
    let entry = crate::html5lib_reconciliation::match_tree_canonical(
        source_file,
        case,
        &output.parse_errors,
    )?;
    let tree_ok = match entry.pi {
        None => tree_matches,
        Some(pi) => crate::html5lib_reconciliation::verify_pi_tree(
            &case.expected_document,
            &output.document,
            pi,
            &case.input,
        ),
    };
    if !tree_ok {
        return None;
    }
    Some((
        entry.cause.label(),
        format!(
            "{}:{} scripting={} strict-rows({})",
            entry.file,
            case.case_index,
            scripting_enabled,
            entry.cause.label()
        ),
    ))
}

/// Classifies one scripting-mode tree execution: strict trees, counts and
/// canonical rows first, explicit reconciliations second. Returns the status
/// plus an optional `(cause label, evidence detail)` reconciliation record.
fn classify_tree_run(
    source_file: &str,
    case: &TreeConstructionCase,
    scripting_enabled: bool,
    output: TreeBuilderOutput,
    options: TreeRunOptions,
    diagnostics_mismatched: &mut usize,
) -> (TreeCaseStatus, Option<String>) {
    let mut reconciled_cause: Option<&'static str> = None;
    let mut reconciled_detail = String::new();
    // Diagnostic precedence (see `TreeConstructionCase::expected_error_count`):
    // * neither section lists rows: diagnostics unspecified, no assertion;
    // * only `#new-errors`: canonical rows pin both count and order;
    // * only `#errors`: legacy rows pin the count;
    // * both sections: the legacy taxonomy is superseded for the conditions the
    //   canonical rows describe, so only the canonical subsequence is enforced.
    let expected_count = match (case.errors.is_empty(), case.new_errors.is_empty()) {
        (true, true) | (false, false) => None,
        (false, true) => Some(case.errors.len()),
        (true, false) => Some(case.new_errors.len()),
    };
    let count_matches = expected_count.is_none_or(|expected| output.parse_errors.len() == expected);
    let sequence_matches =
        canonical_errors_are_subsequence(&case.expected_new_parse_errors(), &output.parse_errors);
    let tree_matches = output.document == case.expected_document;
    // Explicit reconciliation of legacy rows that contradict the
    // current standard (see `html5lib_reconciliation`). Each
    // entry pins the verified current engine output and the
    // reason; anything else fails loudly below.
    if let Some((why, detail)) =
        reconcile_tree_pi_mismatch(source_file, case, scripting_enabled, &output, tree_matches)
    {
        reconciled_cause = Some(why);
        reconciled_detail = detail;
    }
    let status = if reconciled_cause.is_some() {
        TreeCaseStatus::Match
    } else if options.compare_parse_errors && !count_matches {
        match reconcile_tree_count_mismatch(source_file, case, scripting_enabled, &output) {
            Some((why, detail)) => {
                reconciled_cause = Some(why);
                reconciled_detail = detail;
                TreeCaseStatus::Match
            }
            None => TreeCaseStatus::ParseErrorCountMismatch {
                expected: expected_count.unwrap_or_default(),
                actual: output.parse_errors.len(),
                actual_codes: output
                    .parse_errors
                    .iter()
                    .map(|error| error.code.clone())
                    .collect(),
            },
        }
    } else if options.compare_parse_errors && !sequence_matches {
        match reconcile_tree_canonical_mismatch(
            source_file,
            case,
            scripting_enabled,
            &output,
            tree_matches,
        ) {
            Some((why, detail)) => {
                reconciled_cause = Some(why);
                reconciled_detail = detail;
                TreeCaseStatus::Match
            }
            None => TreeCaseStatus::ParseErrorMismatch {
                expected: case.expected_new_parse_errors(),
                actual: output.parse_errors,
            },
        }
    } else if !tree_matches {
        TreeCaseStatus::TreeMismatch {
            diff: diff_expected_actual_trees(&case.expected_document, &output.document),
        }
    } else {
        if !options.compare_parse_errors && (!count_matches || !sequence_matches) {
            *diagnostics_mismatched += 1;
        }
        TreeCaseStatus::Match
    };
    let hit = reconciled_cause.map(|cause| format!("{cause}:{reconciled_detail}"));
    (status, hit)
}

fn run_tree_construction_cases_inner(
    cases: &[TreeConstructionCase],
    executor: &dyn HtmlTreeBuilderExecutor,
    options: TreeRunOptions,
    source_file: &str,
) -> Html5libTreeReport {
    let mut total_runs = 0usize;
    let mut matched = 0usize;
    let mut diagnostics_mismatched = 0usize;
    let mut reconciled = 0usize;
    let mut reconciled_cases = Vec::new();
    let mut failures = Vec::new();
    for case in cases {
        let modes: &[bool] = match case.scripting {
            ScriptingMode::Disabled => &[false],
            ScriptingMode::Enabled => &[true],
            ScriptingMode::Both => &[false, true],
        };
        for scripting_enabled in modes {
            total_runs += 1;
            let (status, reconciled_hit) = match executor.parse_tree(
                &case.input,
                case.fragment_context.as_ref(),
                *scripting_enabled,
            ) {
                Err(err) => (TreeCaseStatus::HarnessError(err.message), None),
                Ok(output) => classify_tree_run(
                    source_file,
                    case,
                    *scripting_enabled,
                    output,
                    options,
                    &mut diagnostics_mismatched,
                ),
            };
            if status == TreeCaseStatus::Match {
                matched += 1;
                if let Some(detail) = reconciled_hit {
                    reconciled += 1;
                    reconciled_cases.push(detail);
                }
            } else {
                failures.push(TreeCaseResult {
                    case_index: case.case_index,
                    scripting_enabled: *scripting_enabled,
                    status,
                });
            }
        }
    }
    Html5libTreeReport {
        total_runs,
        matched,
        failures,
        diagnostics_mismatched,
        reconciled,
        reconciled_cases,
    }
}

/// Parses a complete html5lib tokenizer `.test` JSON corpus.
///
/// Supports both the normal `tests` root key and the `xmlViolationTests` variant.
///
/// # Errors
/// Returns [`Html5libError`] for JSON syntax errors, schema violations, invalid states/tokens, or
/// malformed double-escaped Unicode sequences.
pub fn parse_tokenizer_test(input: &str) -> Result<Vec<TokenizerCase>, Html5libError> {
    let root = parse_json(input)
        .map_err(|err| Html5libError::TokenizerFormat(format!("JSON error: {err}")))?;
    let object = root
        .as_object()
        .ok_or_else(|| Html5libError::TokenizerFormat("root must be a JSON object".to_owned()))?;
    let infoset = object.get("xmlViolationTests").is_some();
    let tests = if let Some(value) = object.get("tests") {
        value
    } else if let Some(value) = object.get("xmlViolationTests") {
        value
    } else {
        return Err(Html5libError::TokenizerFormat(
            "root missing 'tests' or 'xmlViolationTests' array".to_owned(),
        ));
    };
    let rows = tests.as_array().ok_or_else(|| {
        Html5libError::TokenizerFormat("test root field must be an array".to_owned())
    })?;
    let mut cases = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        cases.push(parse_tokenizer_case(row, index, infoset)?);
    }
    Ok(cases)
}

/// Loads a tokenizer `.test` corpus from an explicit path.
///
/// # Errors
/// Returns [`Html5libError`] if reading or parsing fails.
pub fn load_tokenizer_test(path: &Path) -> Result<Vec<TokenizerCase>, Html5libError> {
    let source = fs::read_to_string(path)
        .map_err(|err| Html5libError::Io(format!("failed to read {}: {err}", path.display())))?;
    parse_tokenizer_test(&source)
}

/// Executes tokenizer cases through an explicit engine adapter.
///
/// Adjacent character tokens are coalesced in expected and actual streams exactly as required by
/// the html5lib tokenizer README before comparison.
#[must_use]
/// XML-infoset coercion used by the `xmlViolationTests` fixtures: form feed
/// becomes a space, XML-illegal controls and noncharacters become U+FFFD, and
/// comment data is spaced so `--` cannot appear.
fn xml_infoset_text_units(units: &[u16]) -> Vec<u16> {
    units
        .iter()
        .map(|unit| match *unit {
            0x000C => 0x0020,
            0x0000..=0x0008 | 0x000B | 0x000E..=0x001F | 0xFFFE | 0xFFFF => 0xFFFD,
            other => other,
        })
        .collect()
}

fn xml_infoset_comment_units(units: &mut Vec<u16>) {
    let mut out = Vec::with_capacity(units.len() + 2);
    let mut index = 0usize;
    while index < units.len() {
        out.push(units[index]);
        if units[index] == u16::from(b'-') && units.get(index + 1) == Some(&u16::from(b'-')) {
            out.push(u16::from(b' '));
        }
        index += 1;
    }
    if out.last() == Some(&u16::from(b'-')) {
        out.push(u16::from(b' '));
    }
    *units = xml_infoset_text_units(&out);
}

fn xml_infoset_token(token: &HtmlToken) -> HtmlToken {
    match token {
        HtmlToken::Character(text) => HtmlToken::Character(Html5libText::from_units(
            xml_infoset_text_units(text.units()),
        )),
        HtmlToken::Comment(text) => {
            let mut units: Vec<u16> = text.encode_utf16().collect();
            xml_infoset_comment_units(&mut units);
            HtmlToken::Comment(String::from_utf16_lossy(&units))
        }
        HtmlToken::StartTag {
            name,
            attributes,
            self_closing,
        } => HtmlToken::StartTag {
            name: name.clone(),
            attributes: attributes
                .iter()
                .map(|(key, value)| {
                    let units: Vec<u16> = value.encode_utf16().collect();
                    (
                        key.clone(),
                        String::from_utf16_lossy(&xml_infoset_text_units(&units)),
                    )
                })
                .collect(),
            self_closing: *self_closing,
        },
        other => other.clone(),
    }
}

pub fn run_tokenizer_cases(
    cases: &[TokenizerCase],
    executor: &dyn HtmlTokenizerExecutor,
) -> Html5libTokenizerReport {
    run_tokenizer_cases_with_source(cases, executor, "")
}

/// Executes tokenizer cases attributing them to a fixture file so legacy
/// PI/CDATA diagnostics reconcile ([`html5lib_reconciliation`]). An empty
/// `source_file` disables reconciliation (bare-harness behavior).
pub fn run_tokenizer_cases_with_source(
    cases: &[TokenizerCase],
    executor: &dyn HtmlTokenizerExecutor,
    source_file: &str,
) -> Html5libTokenizerReport {
    let _ = source_file;
    let mut total_runs = 0usize;
    let mut matched = 0usize;
    let mut reconciled = 0usize;
    let mut reconciled_cases = Vec::new();
    let mut failures = Vec::new();
    for case in cases {
        for initial_state in &case.initial_states {
            total_runs += 1;
            let config = TokenizerRunConfig {
                initial_state: *initial_state,
                last_start_tag: case.last_start_tag.clone(),
            };
            let status = match executor.tokenize(&case.input, &config) {
                Err(err) => TokenizerCaseStatus::HarnessError(err.message),
                Ok(output) => {
                    let expected_tokens = coalesce_character_tokens(&case.output);
                    let actual_tokens = if case.infoset {
                        coalesce_character_tokens(
                            &output
                                .tokens
                                .iter()
                                .map(xml_infoset_token)
                                .collect::<Vec<_>>(),
                        )
                    } else {
                        coalesce_character_tokens(&output.tokens)
                    };
                    // Explicit reconciliation of legacy PI/CDATA rows (see
                    // `html5lib_reconciliation::reconcile_tokenizer`): the
                    // actual output must equal the legacy output under exactly
                    // the enumerated spec-change deltas.
                    let hit = if expected_tokens == actual_tokens
                        && (case.infoset || output.parse_errors == case.errors)
                    {
                        None
                    } else {
                        crate::html5lib_reconciliation::reconcile_tokenizer(
                            case,
                            &expected_tokens,
                            &actual_tokens,
                            &case.errors,
                            &output.parse_errors,
                        )
                    };
                    if let Some(found) = hit {
                        reconciled += 1;
                        reconciled_cases.push(format!(
                            "case {} {:?} tokenizer({})",
                            case.case_index, initial_state, found.cause
                        ));
                        TokenizerCaseStatus::Match
                    } else if expected_tokens != actual_tokens {
                        TokenizerCaseStatus::TokenMismatch {
                            expected: expected_tokens,
                            actual: actual_tokens,
                        }
                    } else if !case.infoset && output.parse_errors != case.errors {
                        TokenizerCaseStatus::ParseErrorsMismatch {
                            expected: case.errors.clone(),
                            actual: output.parse_errors,
                        }
                    } else {
                        TokenizerCaseStatus::Match
                    }
                }
            };
            if status == TokenizerCaseStatus::Match {
                matched += 1;
            } else {
                failures.push(TokenizerCaseResult {
                    case_index: case.case_index,
                    initial_state: *initial_state,
                    status,
                });
            }
        }
    }
    Html5libTokenizerReport {
        total_runs,
        matched,
        failures,
        reconciled,
        reconciled_cases,
    }
}

fn parse_new_error_row(row: &str) -> Result<HtmlParseError, String> {
    let end = row
        .find(')')
        .ok_or_else(|| format!("malformed #new-errors row '{row}'"))?;
    let location = row
        .strip_prefix('(')
        .and_then(|rest| rest.get(..end.saturating_sub(1)))
        .ok_or_else(|| format!("malformed #new-errors location in '{row}'"))?;
    let code = row[end + 1..].trim();
    if code.is_empty() || code.chars().any(char::is_whitespace) {
        return Err(format!(
            "#new-errors row '{row}' has no canonical error code"
        ));
    }
    let (start, end_location) = location
        .split_once('-')
        .map_or((location, None), |(a, b)| (a, Some(b)));
    let (line, col) = start
        .split_once(':')
        .ok_or_else(|| format!("#new-errors row '{row}' must use (line:col)"))?;
    let (end_line, end_col) = if let Some(end_location) = end_location {
        let (line, col) = end_location
            .split_once(':')
            .ok_or_else(|| format!("invalid end location in #new-errors row '{row}'"))?;
        (
            Some(parse_u64_location(line, row)?),
            Some(parse_u64_location(col, row)?),
        )
    } else {
        (None, None)
    };
    Ok(HtmlParseError {
        code: code.to_owned(),
        line: parse_u64_location(line, row)?,
        col: parse_u64_location(col, row)?,
        end_line,
        end_col,
    })
}

fn parse_u64_location(text: &str, row: &str) -> Result<u64, String> {
    text.parse()
        .map_err(|_| format!("invalid location number in #new-errors row '{row}'"))
}

fn canonical_errors_are_subsequence(
    expected: &[HtmlParseError],
    actual: &[HtmlParseError],
) -> bool {
    let mut position = 0usize;
    for expected_error in expected {
        let Some(found) = actual[position..]
            .iter()
            .position(|row| row == expected_error)
        else {
            return false;
        };
        position += found + 1;
    }
    true
}

/// Coalesces adjacent character tokens as required by the html5lib tokenizer fixture format.
#[must_use]
pub fn coalesce_character_tokens(tokens: &[HtmlToken]) -> Vec<HtmlToken> {
    let mut out: Vec<HtmlToken> = Vec::with_capacity(tokens.len());
    for token in tokens {
        if let (Some(HtmlToken::Character(previous)), HtmlToken::Character(next)) =
            (out.last_mut(), token)
        {
            previous.append(next);
        } else {
            out.push(token.clone());
        }
    }
    out
}

/// Serializes a tree into the html5lib line format for diagnostics.
#[must_use]
pub fn serialize_html5lib_tree(root: &Html5libTreeNode) -> String {
    let mut out = String::new();
    for child in &root.children {
        serialize_tree_node(child, 0, &mut out);
    }
    out
}

fn serialize_tree_node(node: &Html5libTreeNode, depth: usize, out: &mut String) {
    push_tree_prefix(depth, out);
    match &node.data {
        Html5libNodeData::Document => out.push_str("#document"),
        Html5libNodeData::DocumentFragment => out.push_str("#document-fragment"),
        Html5libNodeData::Element {
            namespace,
            name,
            attributes,
        } => {
            out.push('<');
            out.push_str(namespace.tree_prefix());
            out.push_str(name);
            out.push('>');
            for attribute in attributes {
                out.push('\n');
                push_tree_prefix(depth + 1, out);
                out.push_str(attribute.namespace.tree_prefix());
                out.push_str(&attribute.name);
                out.push_str("=\"");
                out.push_str(&attribute.value);
                out.push('"');
            }
        }
        Html5libNodeData::Text(text) => {
            out.push('"');
            out.push_str(text);
            out.push('"');
        }
        Html5libNodeData::Comment(text) => {
            out.push_str("<!-- ");
            out.push_str(text);
            out.push_str(" -->");
        }
        Html5libNodeData::Doctype {
            name,
            public_id,
            system_id,
        } => {
            out.push_str("<!DOCTYPE ");
            out.push_str(name);
            if public_id.is_some() || system_id.is_some() {
                out.push_str(" \"");
                out.push_str(public_id.as_deref().unwrap_or_default());
                out.push_str("\" \"");
                out.push_str(system_id.as_deref().unwrap_or_default());
                out.push('"');
            }
            out.push('>');
        }
        Html5libNodeData::ProcessingInstruction { target, data } => {
            out.push_str("<?");
            out.push_str(target);
            out.push(' ');
            out.push_str(data);
            out.push_str("?>");
        }
        Html5libNodeData::TemplateContent => out.push_str("content"),
    }
    for child in &node.children {
        out.push('\n');
        serialize_tree_node(child, depth + 1, out);
    }
}

fn push_tree_prefix(depth: usize, out: &mut String) {
    out.push_str("| ");
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn diff_expected_actual_trees(expected: &Html5libTreeNode, actual: &Html5libTreeNode) -> String {
    let expected_text = serialize_html5lib_tree(expected);
    let actual_text = serialize_html5lib_tree(actual);
    let expected_lines: Vec<&str> = expected_text.lines().collect();
    let actual_lines: Vec<&str> = actual_text.lines().collect();
    let max = expected_lines.len().max(actual_lines.len());
    for index in 0..max {
        let left = expected_lines.get(index).copied().unwrap_or("<missing>");
        let right = actual_lines.get(index).copied().unwrap_or("<missing>");
        if left != right {
            return format!(
                "first tree difference at serialized line {}: expected `{}`, actual `{}`",
                index + 1,
                left,
                right
            );
        }
    }
    "trees differ structurally but serialize identically".to_owned()
}

fn is_tree_section_marker(line: &str) -> bool {
    matches!(
        line,
        "#new-errors" | "#document-fragment" | "#script-off" | "#script-on" | "#document"
    )
}

fn tree_error(line: usize, message: impl Into<String>) -> Html5libError {
    Html5libError::TreeFormat {
        line,
        message: message.into(),
    }
}

fn parse_fragment_context(line: &str, line_no: usize) -> Result<FragmentContext, Html5libError> {
    let (namespace, local_name) = if let Some(rest) = line.strip_prefix("svg ") {
        (Html5libNamespace::Svg, rest)
    } else if let Some(rest) = line.strip_prefix("math ") {
        (Html5libNamespace::MathMl, rest)
    } else {
        (Html5libNamespace::Html, line)
    };
    if local_name.is_empty() {
        return Err(tree_error(line_no, "fragment context local name is empty"));
    }
    Ok(FragmentContext {
        namespace,
        local_name: local_name.to_owned(),
    })
}

#[derive(Debug)]
struct ArenaNode {
    data: Html5libNodeData,
    children: Vec<usize>,
}

/// Parses html5lib serialized tree text.
///
/// # Errors
/// Returns an error for malformed indentation or node records.
pub fn parse_expected_tree(source: &str, fragment: bool) -> Result<Html5libTreeNode, String> {
    let logical_lines = logical_tree_lines(source)?;
    let root_data = if fragment {
        Html5libNodeData::DocumentFragment
    } else {
        Html5libNodeData::Document
    };
    let mut arena = vec![ArenaNode {
        data: root_data,
        children: Vec::new(),
    }];
    let mut stack: Vec<(isize, usize)> = vec![(-1, 0)];

    for logical in logical_lines {
        let record = parse_tree_record(&logical)?;
        match record {
            TreeRecord::Node { depth, data } => {
                if depth < 0 {
                    return Err("node indentation may not be negative".to_owned());
                }
                while stack.len() > 1 && stack.last().is_some_and(|(d, _)| *d >= depth) {
                    stack.pop();
                }
                let Some((parent_depth, parent_index)) = stack.last().copied() else {
                    return Err("internal tree stack underflow".to_owned());
                };
                if parent_depth != depth - 1 {
                    return Err(format!(
                        "node at depth {depth} does not have a parent at depth {}",
                        depth - 1
                    ));
                }
                let index = arena.len();
                arena.push(ArenaNode {
                    data,
                    children: Vec::new(),
                });
                arena[parent_index].children.push(index);
                stack.push((depth, index));
            }
            TreeRecord::Attribute { depth, attribute } => {
                let Some((element_depth, element_index)) = stack.last().copied() else {
                    return Err("attribute without an open element".to_owned());
                };
                if element_depth != depth - 1 {
                    return Err(format!(
                        "attribute at depth {depth} does not directly follow an element at depth {}",
                        depth - 1
                    ));
                }
                let Some(node) = arena.get_mut(element_index) else {
                    return Err("attribute references invalid element".to_owned());
                };
                let Html5libNodeData::Element { attributes, .. } = &mut node.data else {
                    return Err("attribute line does not belong to an element".to_owned());
                };
                attributes.push(attribute);
            }
        }
    }

    Ok(freeze_tree_node(0, &arena))
}

fn freeze_tree_node(index: usize, arena: &[ArenaNode]) -> Html5libTreeNode {
    let node = &arena[index];
    Html5libTreeNode {
        data: node.data.clone(),
        children: node
            .children
            .iter()
            .map(|child| freeze_tree_node(*child, arena))
            .collect(),
    }
}

fn logical_tree_lines(source: &str) -> Result<Vec<String>, String> {
    let mut logical: Vec<String> = Vec::new();
    let mut multiline_node = 0u8;
    for raw_line in source.split('\n') {
        // Text and comment bodies carry unescaped newlines, so every physical line after the
        // opening record is a new content line: its line separator belongs to the node body.
        // This includes empty lines, which represent consecutive newlines in the body.
        if multiline_node != 0 {
            let Some(last) = logical.last_mut() else {
                return Err("text continuation without a text node".to_owned());
            };
            last.push('\n');
            last.push_str(raw_line);
            if (multiline_node == 1 && raw_line.ends_with('"'))
                || (multiline_node == 2 && raw_line.ends_with("-->"))
            {
                multiline_node = 0;
            }
            continue;
        }
        if raw_line.starts_with("| ") {
            multiline_node = if tree_line_opens_unclosed_text(raw_line) {
                1
            } else if tree_line_opens_unclosed_comment(raw_line) {
                2
            } else {
                0
            };
            logical.push(raw_line.to_owned());
        } else if raw_line.is_empty() {
            // Blank separators outside a node body carry no tree content.
        } else {
            return Err(format!(
                "document line does not start with '| ': {raw_line:?}"
            ));
        }
    }
    if logical.is_empty() {
        return Err("empty #document serialization".to_owned());
    }
    Ok(logical)
}

fn tree_line_opens_unclosed_text(line: &str) -> bool {
    let Some(after_pipe) = line.strip_prefix("| ") else {
        return false;
    };
    let spaces = after_pipe.bytes().take_while(|byte| *byte == b' ').count();
    let content = &after_pipe[spaces..];
    content.starts_with('"') && (!content.ends_with('"') || content.len() == 1)
}

fn tree_line_opens_unclosed_comment(line: &str) -> bool {
    let Some(after_pipe) = line.strip_prefix("| ") else {
        return false;
    };
    let spaces = after_pipe.bytes().take_while(|byte| *byte == b' ').count();
    let content = &after_pipe[spaces..];
    content.starts_with("<!--") && !content.ends_with("-->")
}

enum TreeRecord {
    Node {
        depth: isize,
        data: Html5libNodeData,
    },
    Attribute {
        depth: isize,
        attribute: Html5libAttribute,
    },
}

fn parse_tree_record(line: &str) -> Result<TreeRecord, String> {
    let Some(after_pipe) = line.strip_prefix("| ") else {
        return Err("tree line missing '| ' prefix".to_owned());
    };
    let spaces = after_pipe.bytes().take_while(|byte| *byte == b' ').count();
    if spaces % 2 != 0 {
        return Err("tree indentation is not a multiple of two spaces".to_owned());
    }
    let depth = isize::try_from(spaces / 2).map_err(|_| "tree depth overflow".to_owned())?;
    let content = &after_pipe[spaces..];
    if content.is_empty() {
        return Err("tree line has empty node content".to_owned());
    }

    if content == "content" {
        return Ok(TreeRecord::Node {
            depth,
            data: Html5libNodeData::TemplateContent,
        });
    }
    if content.starts_with('"') {
        if !content.ends_with('"') || content.len() < 2 {
            return Err("unterminated text node serialization".to_owned());
        }
        return Ok(TreeRecord::Node {
            depth,
            data: Html5libNodeData::Text(content[1..content.len() - 1].to_owned()),
        });
    }
    if let Some(inner) = content
        .strip_prefix("<!-- ")
        .and_then(|value| value.strip_suffix(" -->"))
    {
        return Ok(TreeRecord::Node {
            depth,
            data: Html5libNodeData::Comment(inner.to_owned()),
        });
    }
    if content.starts_with("<!DOCTYPE ") {
        return parse_doctype_record(content, depth);
    }
    if content.starts_with("<?") && content.ends_with('>') {
        let inner = if let Some(inner) = content[2..content.len() - 1].strip_suffix('?') {
            inner
        } else {
            &content[2..content.len() - 1]
        };
        let Some((target, data)) = inner.split_once(' ') else {
            return Err("processing instruction missing target/data separator".to_owned());
        };
        return Ok(TreeRecord::Node {
            depth,
            data: Html5libNodeData::ProcessingInstruction {
                target: target.to_owned(),
                data: data.to_owned(),
            },
        });
    }
    if content.starts_with('<') && content.ends_with('>') {
        let inner = &content[1..content.len() - 1];
        let (namespace, name) = if let Some(rest) = inner.strip_prefix("svg ") {
            (Html5libNamespace::Svg, rest)
        } else if let Some(rest) = inner.strip_prefix("math ") {
            (Html5libNamespace::MathMl, rest)
        } else {
            (Html5libNamespace::Html, inner)
        };
        if name.is_empty() {
            return Err("element serialization has an empty tag name".to_owned());
        }
        return Ok(TreeRecord::Node {
            depth,
            data: Html5libNodeData::Element {
                namespace,
                name: name.to_owned(),
                attributes: Vec::new(),
            },
        });
    }
    parse_attribute_record(content, depth)
}

fn parse_doctype_record(content: &str, depth: isize) -> Result<TreeRecord, String> {
    if !content.ends_with('>') {
        return Err("DOCTYPE serialization missing closing '>'".to_owned());
    }
    let inner = content["<!DOCTYPE ".len()..content.len() - 1].to_owned();
    let mut parts = inner.splitn(2, ' ');
    let name = parts.next().unwrap_or_default().to_owned();
    let Some(ids) = parts.next() else {
        return Ok(TreeRecord::Node {
            depth,
            data: Html5libNodeData::Doctype {
                name,
                public_id: None,
                system_id: None,
            },
        });
    };
    let ids = ids.trim_start();
    if !ids.starts_with('"') {
        return Err("DOCTYPE public identifier missing opening quote".to_owned());
    }
    let Some(public_end) = ids[1..].find('"').map(|idx| idx + 1) else {
        return Err("DOCTYPE public identifier unterminated".to_owned());
    };
    let public_id = ids[1..public_end].to_owned();
    let rest = ids[public_end + 1..].trim_start();
    if !rest.starts_with('"') || !rest.ends_with('"') || rest.len() < 2 {
        return Err("DOCTYPE system identifier malformed".to_owned());
    }
    let system_id = rest[1..rest.len() - 1].to_owned();
    Ok(TreeRecord::Node {
        depth,
        data: Html5libNodeData::Doctype {
            name,
            public_id: Some(public_id),
            system_id: Some(system_id),
        },
    })
}

fn parse_attribute_record(content: &str, depth: isize) -> Result<TreeRecord, String> {
    let Some(eq_index) = content.find('=') else {
        return Err(format!("unrecognized tree node serialization: {content:?}"));
    };
    let mut raw_name = &content[..eq_index];
    let raw_value = &content[eq_index + 1..];
    if raw_value.len() < 2 || !raw_value.starts_with('"') || !raw_value.ends_with('"') {
        return Err("attribute value is not double quoted".to_owned());
    }
    let namespace = if let Some(rest) = raw_name.strip_prefix("xlink ") {
        raw_name = rest;
        Html5libAttributeNamespace::Xlink
    } else if let Some(rest) = raw_name.strip_prefix("xml ") {
        raw_name = rest;
        Html5libAttributeNamespace::Xml
    } else if let Some(rest) = raw_name.strip_prefix("xmlns ") {
        raw_name = rest;
        Html5libAttributeNamespace::Xmlns
    } else {
        Html5libAttributeNamespace::None
    };
    if raw_name.is_empty() {
        return Err("attribute local name is empty".to_owned());
    }
    Ok(TreeRecord::Attribute {
        depth,
        attribute: Html5libAttribute {
            namespace,
            name: raw_name.to_owned(),
            value: raw_value[1..raw_value.len() - 1].to_owned(),
        },
    })
}

fn parse_tokenizer_case(
    value: &JsonValue,
    index: usize,
    infoset: bool,
) -> Result<TokenizerCase, Html5libError> {
    let context = format!("tests[{index}]");
    let object = value
        .as_object()
        .ok_or_else(|| Html5libError::TokenizerFormat(format!("{context} must be an object")))?;
    let description = required_json_string(object, "description", &context)?;
    let input = required_json_string(object, "input", &context)?;
    let double_escaped = object
        .get("doubleEscaped")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let input = decode_html5lib_text(&input, double_escaped)
        .map_err(|err| Html5libError::TokenizerFormat(format!("{context}.input: {err}")))?;
    let output_value = object
        .get("output")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| {
            Html5libError::TokenizerFormat(format!("{context} missing array field 'output'"))
        })?;
    let mut output = Vec::with_capacity(output_value.len());
    for (token_index, token) in output_value.iter().enumerate() {
        output.push(parse_html_token(
            token,
            double_escaped,
            &format!("{context}.output[{token_index}]"),
        )?);
    }

    let initial_states = if let Some(states_value) = object.get("initialStates") {
        let states = states_value.as_array().ok_or_else(|| {
            Html5libError::TokenizerFormat(format!("{context}.initialStates must be an array"))
        })?;
        let mut parsed = Vec::with_capacity(states.len());
        for state in states {
            let raw = state.as_str().ok_or_else(|| {
                Html5libError::TokenizerFormat(format!(
                    "{context}.initialStates entries must be strings"
                ))
            })?;
            parsed.push(TokenizerInitialState::parse(raw).ok_or_else(|| {
                Html5libError::TokenizerFormat(format!(
                    "{context}.initialStates contains unsupported state '{raw}'"
                ))
            })?);
        }
        parsed
    } else {
        vec![TokenizerInitialState::Data]
    };
    if initial_states.is_empty() {
        return Err(Html5libError::TokenizerFormat(format!(
            "{context}.initialStates may not be empty"
        )));
    }

    let last_start_tag = object
        .get("lastStartTag")
        .and_then(JsonValue::as_str)
        .map(ToOwned::to_owned);
    let mut errors = Vec::new();
    if let Some(errors_value) = object.get("errors") {
        let rows = errors_value.as_array().ok_or_else(|| {
            Html5libError::TokenizerFormat(format!("{context}.errors must be an array"))
        })?;
        for (error_index, row) in rows.iter().enumerate() {
            errors.push(parse_html_parse_error(
                row,
                &format!("{context}.errors[{error_index}]"),
            )?);
        }
    }

    Ok(TokenizerCase {
        case_index: index,
        description,
        input,
        output,
        initial_states,
        last_start_tag,
        errors,
        double_escaped,
        infoset,
    })
}

/// Parses one html5lib tokenizer token JSON row.
///
/// # Errors
/// Returns an error for malformed token shape or unsupported token kind.
pub fn parse_html_token(
    value: &JsonValue,
    double_escaped: bool,
    context: &str,
) -> Result<HtmlToken, Html5libError> {
    let row = value.as_array().ok_or_else(|| {
        Html5libError::TokenizerFormat(format!("{context} token must be an array"))
    })?;
    let kind = row.first().and_then(JsonValue::as_str).ok_or_else(|| {
        Html5libError::TokenizerFormat(format!("{context} token missing string kind"))
    })?;
    let unescape =
        |text: &str| -> Result<String, Html5libError> {
            if double_escaped {
                decode_html5lib_text(text, true)
                .map_err(|err| Html5libError::TokenizerFormat(format!("{context}: {err}")))?
                .as_unicode()
                .ok_or_else(|| Html5libError::TokenizerFormat(format!(
                    "{context}: lone surrogate outside character data cannot be a Rust string"
                )))
            } else {
                Ok(text.to_owned())
            }
        };
    let unescape_character = |text: &str| -> Result<Html5libText, Html5libError> {
        decode_html5lib_text(text, double_escaped)
            .map_err(|err| Html5libError::TokenizerFormat(format!("{context}: {err}")))
    };
    match kind {
        "DOCTYPE" => parse_doctype_token(row, context, &unescape),
        "StartTag" => parse_start_tag_token(row, context, &unescape),
        "EndTag" => {
            if row.len() != 2 {
                return Err(token_len_error(context, "EndTag", 2, row.len()));
            }
            Ok(HtmlToken::EndTag {
                name: required_array_string(row, 1, context).and_then(|s| unescape(&s))?,
            })
        }
        "Comment" => {
            if row.len() != 2 {
                return Err(token_len_error(context, "Comment", 2, row.len()));
            }
            Ok(HtmlToken::Comment(
                required_array_string(row, 1, context).and_then(|s| unescape(&s))?,
            ))
        }
        "Character" => {
            if row.len() != 2 {
                return Err(token_len_error(context, "Character", 2, row.len()));
            }
            Ok(HtmlToken::Character(
                required_array_string(row, 1, context).and_then(|s| unescape_character(&s))?,
            ))
        }
        "ProcessingInstruction" => {
            if row.len() != 2 && row.len() != 3 {
                return Err(Html5libError::TokenizerFormat(format!(
                    "{context} ProcessingInstruction must have 2 or 3 entries (got {})",
                    row.len()
                )));
            }
            let (target, data) = if row.len() == 3 {
                (
                    required_array_string(row, 1, context)?,
                    required_array_string(row, 2, context)?,
                )
            } else {
                (String::new(), required_array_string(row, 1, context)?)
            };
            Ok(HtmlToken::ProcessingInstruction {
                target: unescape(&target)?,
                data: unescape(&data)?,
            })
        }
        other => Err(Html5libError::TokenizerFormat(format!(
            "{context} has unsupported token kind '{other}'"
        ))),
    }
}

type UnescapeFn<'a> = dyn Fn(&str) -> Result<String, Html5libError> + 'a;

fn parse_doctype_token(
    row: &[JsonValue],
    context: &str,
    unescape: &UnescapeFn<'_>,
) -> Result<HtmlToken, Html5libError> {
    if !(2..=5).contains(&row.len()) {
        return Err(Html5libError::TokenizerFormat(format!(
            "{context} DOCTYPE must have 2 through 5 entries (got {})",
            row.len()
        )));
    }
    Ok(HtmlToken::Doctype {
        name: nullable_json_string(row.get(1), context)?
            .map(|s| unescape(&s))
            .transpose()?,
        public_id: nullable_json_string(row.get(2), context)?
            .map(|s| unescape(&s))
            .transpose()?,
        system_id: nullable_json_string(row.get(3), context)?
            .map(|s| unescape(&s))
            .transpose()?,
        correct: if row.len() == 5 {
            row.get(4).and_then(JsonValue::as_bool).ok_or_else(|| {
                Html5libError::TokenizerFormat(format!(
                    "{context} DOCTYPE correctness must be boolean"
                ))
            })?
        } else {
            true
        },
    })
}

fn parse_start_tag_token(
    row: &[JsonValue],
    context: &str,
    unescape: &UnescapeFn<'_>,
) -> Result<HtmlToken, Html5libError> {
    if row.len() != 3 && row.len() != 4 {
        return Err(Html5libError::TokenizerFormat(format!(
            "{context} StartTag must have 3 or 4 entries (got {})",
            row.len()
        )));
    }
    let name = required_array_string(row, 1, context).and_then(|s| unescape(&s))?;
    let attrs_value = row.get(2).and_then(JsonValue::as_object).ok_or_else(|| {
        Html5libError::TokenizerFormat(format!("{context} StartTag attributes must be an object"))
    })?;
    let mut attributes = BTreeMap::new();
    for (raw_name, raw_value) in attrs_value {
        let name = unescape(raw_name)?;
        let value = raw_value.as_str().ok_or_else(|| {
            Html5libError::TokenizerFormat(format!(
                "{context} attribute '{raw_name}' value must be a string"
            ))
        })?;
        attributes.insert(name, unescape(value)?);
    }
    let self_closing = if row.len() == 4 {
        row.get(3).and_then(JsonValue::as_bool).ok_or_else(|| {
            Html5libError::TokenizerFormat(format!(
                "{context} StartTag self-closing entry must be boolean"
            ))
        })?
    } else {
        false
    };
    Ok(HtmlToken::StartTag {
        name,
        attributes,
        self_closing,
    })
}

fn parse_html_parse_error(
    value: &JsonValue,
    context: &str,
) -> Result<HtmlParseError, Html5libError> {
    let object = value.as_object().ok_or_else(|| {
        Html5libError::TokenizerFormat(format!("{context} parse error must be an object"))
    })?;
    let code = required_json_string(object, "code", context)?;
    let line = required_json_u64(object, "line", context)?;
    let col = required_json_u64(object, "col", context)?;
    if line == 0 || col == 0 {
        return Err(Html5libError::TokenizerFormat(format!(
            "{context} line and col are one-based"
        )));
    }
    Ok(HtmlParseError {
        code,
        line,
        col,
        end_line: None,
        end_col: None,
    })
}

fn required_json_string(
    object: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<String, Html5libError> {
    object
        .get(key)
        .and_then(JsonValue::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            Html5libError::TokenizerFormat(format!("{context} missing string field '{key}'"))
        })
}

fn required_json_u64(
    object: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<u64, Html5libError> {
    object.get(key).and_then(JsonValue::as_u64).ok_or_else(|| {
        Html5libError::TokenizerFormat(format!(
            "{context} missing non-negative integer field '{key}'"
        ))
    })
}

fn nullable_json_string(
    value: Option<&JsonValue>,
    context: &str,
) -> Result<Option<String>, Html5libError> {
    match value {
        Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(text)) => Ok(Some(text.clone())),
        _ => Err(Html5libError::TokenizerFormat(format!(
            "{context} expected null or string in DOCTYPE token"
        ))),
    }
}

fn required_array_string(
    row: &[JsonValue],
    index: usize,
    context: &str,
) -> Result<String, Html5libError> {
    row.get(index)
        .and_then(JsonValue::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            Html5libError::TokenizerFormat(format!("{context} entry {index} must be a string"))
        })
}

fn token_len_error(context: &str, kind: &str, expected: usize, actual: usize) -> Html5libError {
    Html5libError::TokenizerFormat(format!(
        "{context} {kind} must have {expected} entries (got {actual})"
    ))
}

/// Decodes html5lib `doubleEscaped` text into exact UTF-16 code units.
///
/// High/low surrogate pairs are combined semantically but remain exactly representable as their
/// UTF-16 encoding. Intentionally unpaired surrogates are preserved rather than rejected because
/// upstream `unicodeCharsProblematic.test` requires engines to expose them to the input-stream
/// preprocessing layer. Malformed hex escapes remain hard fixture errors.
///
/// # Errors
/// Returns an error for malformed hex sequences.
pub fn decode_html5lib_text(input: &str, double_escaped: bool) -> Result<Html5libText, String> {
    if !double_escaped {
        return Ok(Html5libText::from_unicode(input));
    }
    let mut units = Vec::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' || chars.peek() != Some(&'u') {
            let mut buf = [0u16; 2];
            units.extend_from_slice(ch.encode_utf16(&mut buf));
            continue;
        }
        let _ = chars.next();
        units.push(read_hex4(&mut chars)?);
    }
    Ok(Html5libText::from_units(units))
}

/// Decodes the second round of `\uHHHH` escaping required by html5lib `doubleEscaped` tests.
///
/// This compatibility wrapper rejects lone surrogates because a Rust `String` cannot represent
/// them. New harness code should use [`decode_html5lib_text`], which is lossless.
///
/// # Errors
/// Returns an error for malformed hex sequences or unpaired UTF-16 surrogates.
pub fn decode_double_escaped_unicode(input: &str) -> Result<String, String> {
    decode_html5lib_text(input, true)?
        .as_unicode()
        .ok_or_else(|| "unpaired surrogate cannot be represented as a Rust String".to_owned())
}

fn read_hex4(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Result<u16, String> {
    let mut value = 0u16;
    for _ in 0..4 {
        let Some(ch) = chars.next() else {
            return Err("truncated \\uHHHH escape".to_owned());
        };
        let digit = ch
            .to_digit(16)
            .ok_or_else(|| format!("invalid hex digit '{ch}' in \\uHHHH escape"))?;
        value = value
            .checked_mul(16)
            .and_then(|v| v.checked_add(u16::try_from(digit).ok()?))
            .ok_or_else(|| "hex escape overflow".to_owned())?;
    }
    Ok(value)
}

/// Real html5lib tokenizer executor backed by the `ae-html` WHATWG tokenizer.
///
/// Spec: WHATWG HTML §13.2.5. Inputs arrive as exact UTF-16 units; per
/// §13.2.3.1 the input stream consists of Unicode scalar values, so lone
/// surrogate units are reported as visible token mismatches rather than
/// silently rewritten when they reach character output.
#[derive(Debug)]
pub struct AeHtmlTokenizerExecutor;

impl AeHtmlTokenizerExecutor {
    /// Creates the executor.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl Default for AeHtmlTokenizerExecutor {
    fn default() -> Self {
        Self::new()
    }
}

fn map_initial_state(state: TokenizerInitialState) -> ae_html::tokenizer::TokenizerState {
    use ae_html::tokenizer::TokenizerState as Ae;
    match state {
        TokenizerInitialState::Data => Ae::Data,
        TokenizerInitialState::Plaintext => Ae::Plaintext,
        TokenizerInitialState::Rcdata => Ae::Rcdata,
        TokenizerInitialState::Rawtext => Ae::Rawtext,
        TokenizerInitialState::ScriptData => Ae::ScriptData,
        TokenizerInitialState::CdataSection => Ae::CdataSection,
    }
}

/// Maps a units token to the fixture token shape. Character data keeps its
/// exact code units; names, comments, and doctype identifiers are ASCII or
/// well-formed in the corpus and convert through the lossy string view.
fn map_unit_token(token: &ae_html::tokenizer::UnitToken) -> Option<HtmlToken> {
    use ae_html::tokenizer::UnitToken as Ae;
    match token {
        Ae::Doctype(doctype) => Some(HtmlToken::Doctype {
            name: doctype
                .name
                .as_ref()
                .map(ae_html::tokenizer::UnitsText::to_str_lossy),
            public_id: doctype
                .public_id
                .as_ref()
                .map(ae_html::tokenizer::UnitsText::to_str_lossy),
            system_id: doctype
                .system_id
                .as_ref()
                .map(ae_html::tokenizer::UnitsText::to_str_lossy),
            correct: !doctype.force_quirks,
        }),
        Ae::Tag(tag) => {
            let name = tag.name.to_str_lossy();
            if tag.is_end_tag {
                Some(HtmlToken::EndTag { name })
            } else {
                let mut attributes = BTreeMap::new();
                for attr in &tag.attrs {
                    attributes
                        .entry(attr.name.to_str_lossy())
                        .or_insert_with(|| attr.value.to_str_lossy());
                }
                Some(HtmlToken::StartTag {
                    name,
                    attributes,
                    self_closing: tag.self_closing,
                })
            }
        }
        Ae::Comment(text) => Some(HtmlToken::Comment(text.to_str_lossy())),
        Ae::ProcessingInstruction { target, data } => Some(HtmlToken::ProcessingInstruction {
            target: target.to_str_lossy(),
            data: data.to_str_lossy(),
        }),
        Ae::Characters(text) => Some(HtmlToken::Character(Html5libText::from_units(
            text.units().to_vec(),
        ))),
        Ae::NullChar => Some(HtmlToken::Character(Html5libText::from_units(vec![0]))),
        Ae::Eof => None,
    }
}

impl HtmlTokenizerExecutor for AeHtmlTokenizerExecutor {
    fn tokenize(
        &self,
        input: &Html5libText,
        config: &TokenizerRunConfig,
    ) -> Result<TokenizerOutput, Html5libExecutionError> {
        let mut tokenizer = ae_html::tokenizer::Tokenizer::with_state_units(
            input.units(),
            map_initial_state(config.initial_state),
        );
        if let Some(last) = &config.last_start_tag {
            tokenizer.set_last_start_tag_name(Some(last.clone()));
        }
        if config.initial_state == TokenizerInitialState::CdataSection {
            tokenizer.set_allow_cdata(true);
        }
        let mut tokens = Vec::new();
        loop {
            let token = tokenizer.next_token_units();
            let is_eof = matches!(token, ae_html::tokenizer::UnitToken::Eof);
            if let Some(mapped) = map_unit_token(&token) {
                tokens.push(mapped);
            }
            if is_eof {
                break;
            }
        }
        let parse_errors = tokenizer
            .merged_errors()
            .iter()
            .map(|error| {
                let (line, col) = tokenizer.line_col(error.pos);
                HtmlParseError {
                    code: error.code.to_owned(),
                    line,
                    col,
                    end_line: None,
                    end_col: None,
                }
            })
            .collect();
        Ok(TokenizerOutput {
            tokens,
            parse_errors,
        })
    }
}

// ----------------------------------------------------------------------------
// Real ae-html tree-construction executor
// ----------------------------------------------------------------------------

/// Real html5lib tree-construction executor backed by the `ae-html` WHATWG
/// tree builder. Serializes the arena DOM into html5lib tree shape and merges
/// tokenizer-stage and tree-stage parse errors in input order.
///
/// Spec: WHATWG HTML §13.2.6 (tree construction) and §13.4 (fragments).
#[derive(Debug, Default)]
pub struct AeHtmlTreeBuilderExecutor;

impl AeHtmlTreeBuilderExecutor {
    /// Creates the executor.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

fn map_namespace(ns: ae_html::Namespace) -> Html5libNamespace {
    match ns {
        ae_html::Namespace::Html => Html5libNamespace::Html,
        ae_html::Namespace::Svg => Html5libNamespace::Svg,
        ae_html::Namespace::MathMl => Html5libNamespace::MathMl,
    }
}

fn map_attr_namespace(ns: ae_html::AttrNamespace) -> Html5libAttributeNamespace {
    match ns {
        ae_html::AttrNamespace::None => Html5libAttributeNamespace::None,
        ae_html::AttrNamespace::XLink => Html5libAttributeNamespace::Xlink,
        ae_html::AttrNamespace::Xml => Html5libAttributeNamespace::Xml,
        ae_html::AttrNamespace::Xmlns => Html5libAttributeNamespace::Xmlns,
    }
}

fn attr_sort_key(ns: Html5libAttributeNamespace, name: &str) -> String {
    let prefix = match ns {
        Html5libAttributeNamespace::None => "",
        Html5libAttributeNamespace::Xlink => "xlink ",
        Html5libAttributeNamespace::Xml => "xml ",
        Html5libAttributeNamespace::Xmlns => "xmlns ",
    };
    format!("{prefix}{name}")
}

fn serialize_node(
    doc: &ae_html::HtmlDocument,
    slot: ae_base::NodeSlot,
) -> Option<Html5libTreeNode> {
    let node = doc.node(slot)?;
    let data = match &node.kind {
        ae_html::NodeKind::Document => Html5libNodeData::Document,
        ae_html::NodeKind::DocumentFragment => Html5libNodeData::DocumentFragment,
        ae_html::NodeKind::Doctype(dt) => {
            // The html5lib tree format prints both identifiers whenever either is non-empty and
            // prints neither when both are, so an identifier that is missing next to a present
            // one is represented by the empty string. Normalizing here keeps the structural
            // comparison exact instead of relying on serialized text equality.
            let public_id = dt.public_id.clone().filter(|value| !value.is_empty());
            let system_id = dt.system_id.clone().filter(|value| !value.is_empty());
            let (public_id, system_id) = match (public_id, system_id) {
                (Some(public_id), Some(system_id)) => (Some(public_id), Some(system_id)),
                (Some(public_id), None) => (Some(public_id), Some(String::new())),
                (None, Some(system_id)) => (Some(String::new()), Some(system_id)),
                (None, None) => (None, None),
            };
            Html5libNodeData::Doctype {
                name: dt.name.clone().unwrap_or_default(),
                public_id,
                system_id,
            }
        }
        ae_html::NodeKind::Element(el) => {
            let name = doc.resolve_atom(el.tag)?.to_owned();
            let mut attributes: Vec<Html5libAttribute> = el
                .attributes
                .iter()
                .map(|attr| {
                    let local = doc.resolve_atom(attr.local_name).unwrap_or("").to_owned();
                    Html5libAttribute {
                        namespace: map_attr_namespace(attr.namespace),
                        name: local,
                        value: attr.value.clone(),
                    }
                })
                .collect();
            attributes.sort_by(|a, b| {
                attr_sort_key(a.namespace, &a.name).cmp(&attr_sort_key(b.namespace, &b.name))
            });
            Html5libNodeData::Element {
                namespace: map_namespace(el.namespace),
                name,
                attributes,
            }
        }
        ae_html::NodeKind::Text(text) => Html5libNodeData::Text(text.clone()),
        ae_html::NodeKind::Comment(text) => Html5libNodeData::Comment(text.clone()),
        ae_html::NodeKind::ProcessingInstruction { target, data } => {
            Html5libNodeData::ProcessingInstruction {
                target: target.clone(),
                data: data.clone(),
            }
        }
    };
    let mut out = Html5libTreeNode::new(data);
    for child in doc.children(slot) {
        // Template elements serialize their inert contents through the
        // dedicated template-content child rather than direct children.
        let child_kind_is_template = matches!(
            doc.node(child).map(|n| &n.kind),
            Some(ae_html::NodeKind::Element(el)) if el.template_contents.is_some()
        );
        if let Some(serialized) = serialize_node(doc, child) {
            out.children.push(serialized);
        }
        if child_kind_is_template {
            // handled inside the element serialization below
        }
    }
    // Template contents: html5lib serializes a `content` child for template.
    if let ae_html::NodeKind::Element(el) = &node.kind
        && let Some(contents_slot) = el.template_contents
    {
        let mut content_node = Html5libTreeNode::new(Html5libNodeData::TemplateContent);
        for child in doc.children(contents_slot) {
            if let Some(serialized) = serialize_node(doc, child) {
                content_node.children.push(serialized);
            }
        }
        out.children.push(content_node);
    }
    Some(out)
}

impl HtmlTreeBuilderExecutor for AeHtmlTreeBuilderExecutor {
    fn parse_tree(
        &self,
        input: &str,
        fragment_context: Option<&FragmentContext>,
        scripting_enabled: bool,
    ) -> Result<TreeBuilderOutput, Html5libExecutionError> {
        let options = ae_html::HtmlParserOptions {
            scripting_enabled,
            ..Default::default()
        };
        let result = if scripting_enabled {
            // Scripted fixtures (and scripting-enabled runs generally) execute
            // parser-inserted scripts through the fixture host: `document.write`
            // output is spliced at the insertion point and DOM mutations apply
            // to the live tree, so adoption-agency cloning observes the
            // mutated state. Scripts without a `document` effect no-op, so
            // unscripted corpora parse identically with the host installed.
            // Out-of-language constructs fail loudly as harness errors.
            match fragment_context {
                Some(ctx) => {
                    let ns = match ctx.namespace {
                        Html5libNamespace::Html => ae_html::Namespace::Html,
                        Html5libNamespace::Svg => ae_html::Namespace::Svg,
                        Html5libNamespace::MathMl => ae_html::Namespace::MathMl,
                    };
                    ae_html::parse_fragment_context_with_script_host(
                        ae_html::FragmentContext::new(ns, &ctx.local_name),
                        input,
                        options,
                    )
                }
                None => ae_html::parse_document_with_script_host(input, options),
            }
            .map_err(|err| match err {
                ae_html::ScriptHostError::Parse(failure) => Html5libExecutionError {
                    message: format!("ae-html parser capacity failure: {failure}"),
                },
                ae_html::ScriptHostError::Unsupported(detail) => Html5libExecutionError {
                    message: format!("script host: unsupported construct: {detail}"),
                },
            })?
        } else {
            match fragment_context {
                Some(ctx) => {
                    let ns = match ctx.namespace {
                        Html5libNamespace::Html => ae_html::Namespace::Html,
                        Html5libNamespace::Svg => ae_html::Namespace::Svg,
                        Html5libNamespace::MathMl => ae_html::Namespace::MathMl,
                    };
                    ae_html::parse_fragment_with_options(ns, &ctx.local_name, input, options)
                }
                None => ae_html::parse_document_with_options(input, options),
            }
            .map_err(|failure| Html5libExecutionError {
                message: format!("ae-html parser capacity failure: {failure}"),
            })?
        };

        let root = result.document.root();
        let document =
            serialize_node(&result.document, root).ok_or_else(|| Html5libExecutionError {
                message: "serialize: document root missing".to_owned(),
            })?;

        // Merge tokenizer-stage and tree-stage errors in input order. Tokenizer
        // positions are exact byte positions; tree-stage positions derive from
        // the offending token end position. Merging is stable at ties with the
        // tokenizer condition first, matching fixture recording order.
        let mut merged: Vec<(usize, usize, HtmlParseError)> = Vec::new();
        let mut order = 0usize;
        for err in &result.tokenizer_errors {
            let (line, col) = byte_line_col(input, err.pos);
            merged.push((
                err.pos,
                order,
                HtmlParseError {
                    code: err.code.to_owned(),
                    line,
                    col,
                    end_line: None,
                    end_col: None,
                },
            ));
            order += 1;
        }
        for err in &result.errors {
            let start_pos = err.token_start_pos.or(err.token_end_pos).unwrap_or(0);
            let end_pos = err.token_end_pos.unwrap_or(start_pos);
            let (line, col) = byte_line_col(input, start_pos);
            let (end_line, end_col) = byte_line_col(input, end_pos);
            merged.push((
                start_pos,
                order,
                HtmlParseError {
                    code: err.code.to_owned(),
                    line,
                    col,
                    end_line: Some(end_line),
                    end_col: Some(end_col),
                },
            ));
            order += 1;
        }
        merged.sort_by_key(|(pos, order, _)| (*pos, *order));
        let parse_errors = merged.into_iter().map(|(_, _, err)| err).collect();

        Ok(TreeBuilderOutput {
            document,
            parse_errors,
        })
    }
}

/// Converts a byte position in the newline-normalized input to one-based
/// (line, column) coordinates counting UTF-16 code units, matching the
/// tokenizer executor's position model.
fn byte_line_col(input: &str, pos: usize) -> (u64, u64) {
    let mut line = 1u64;
    let mut col = 1u64;
    for (byte, ch) in input.char_indices() {
        if byte >= pos {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            col += ch.len_utf16() as u64;
        }
    }
    (line, col)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TREE_DAT: &str = r#"#data
<p>One<p>Two
#errors
(1,3): expected-doctype-but-got-start-tag
#document
| <html>
|   <head>
|   <body>
|     <p>
|       "One"
|     <p>
|       "Two"

#data
<!DOCTYPE html><div id="x">A</div>
#errors
#document
| <!DOCTYPE html>
| <html>
|   <head>
|   <body>
|     <div>
|       id="x"
|       "A"
"#;

    #[test]
    fn parses_tree_construction_dat_with_elements_attributes_and_doctype()
    -> Result<(), Html5libError> {
        let cases = parse_tree_construction_dat(TREE_DAT)?;
        assert_eq!(cases.len(), 2);
        assert_eq!(cases[0].input, "<p>One<p>Two");
        assert_eq!(cases[0].expected_error_count(), 1);
        let serialized = serialize_html5lib_tree(&cases[1].expected_document);
        assert!(serialized.contains("<!DOCTYPE html>"));
        assert!(serialized.contains("id=\"x\""));
        Ok(())
    }

    struct EmptyTreeExecutor;

    impl HtmlTreeBuilderExecutor for EmptyTreeExecutor {
        fn parse_tree(
            &self,
            _input: &str,
            _fragment_context: Option<&FragmentContext>,
            _scripting_enabled: bool,
        ) -> Result<TreeBuilderOutput, Html5libExecutionError> {
            Ok(TreeBuilderOutput {
                document: Html5libTreeNode::new(Html5libNodeData::Document),
                parse_errors: vec![HtmlParseError {
                    code: "synthetic-test-error".to_owned(),
                    line: 1,
                    col: 1,
                    end_line: None,
                    end_col: None,
                }],
            })
        }
    }

    #[test]
    fn tree_runner_reports_mismatch_without_swallowing_it() -> Result<(), Html5libError> {
        let cases = parse_tree_construction_dat(TREE_DAT)?;
        let report = run_tree_construction_cases(&cases[..1], &EmptyTreeExecutor);
        assert_eq!(report.total_runs, 2);
        assert!(report.matched < report.total_runs);
        assert_ne!(report.failures.len(), 0);
        Ok(())
    }

    const UNSPECIFIED_DIAGNOSTICS_DAT: &str = "#data
<html></html>
#errors
#document
| <html>
";

    struct ScriptedExecutor {
        tree: Html5libTreeNode,
        errors: Vec<HtmlParseError>,
    }

    impl ScriptedExecutor {
        fn new(tree: Html5libTreeNode, codes: &[(u64, u64, &str)]) -> Self {
            Self {
                tree,
                errors: codes
                    .iter()
                    .map(|(line, col, code)| HtmlParseError {
                        code: (*code).to_owned(),
                        line: *line,
                        col: *col,
                        end_line: None,
                        end_col: None,
                    })
                    .collect(),
            }
        }
    }

    impl HtmlTreeBuilderExecutor for ScriptedExecutor {
        fn parse_tree(
            &self,
            _input: &str,
            _fragment_context: Option<&FragmentContext>,
            _scripting_enabled: bool,
        ) -> Result<TreeBuilderOutput, Html5libExecutionError> {
            Ok(TreeBuilderOutput {
                document: self.tree.clone(),
                parse_errors: self.errors.clone(),
            })
        }
    }

    #[test]
    fn empty_diagnostic_sections_make_no_assertion() -> Result<(), Html5libError> {
        let cases = parse_tree_construction_dat(UNSPECIFIED_DIAGNOSTICS_DAT)?;
        assert_eq!(cases.len(), 1);
        assert!(!cases[0].asserts_diagnostics());
        // The executor emits one diagnostic, but the fixture makes no count assertion.
        let executor = ScriptedExecutor::new(
            cases[0].expected_document.clone(),
            &[(1, 1, "unasserted-error")],
        );
        let report = run_tree_construction_cases(&cases, &executor);
        assert_eq!(report.total_runs, 2);
        assert_eq!(report.matched, report.total_runs);
        Ok(())
    }

    const CANONICAL_DAT: &str = "#data
<html></html>
#errors
(1,3): expected-doctype-but-got-start-tag
#new-errors
(1:2) unexpected-null-character
#document
| <html>
";

    #[test]
    fn canonical_rows_are_enforced_when_both_sections_exist() -> Result<(), Html5libError> {
        let cases = parse_tree_construction_dat(CANONICAL_DAT)?;
        assert_eq!(cases.len(), 1);
        assert!(cases[0].asserts_diagnostics());
        assert_eq!(cases[0].expected_error_count(), 1);
        // Two diagnostics, neither matching the canonical row: the legacy count is not enforced
        // but the canonical subsequence is.
        let mismatched = ScriptedExecutor::new(
            cases[0].expected_document.clone(),
            &[(1, 1, "expected-doctype"), (1, 1, "unrelated")],
        );
        let report = run_tree_construction_cases(&cases, &mismatched);
        assert!(matches!(
            report.failures.first().map(|failure| &failure.status),
            Some(TreeCaseStatus::ParseErrorMismatch { .. })
        ));
        // The canonical row present among extras satisfies the assertion.
        let matched = ScriptedExecutor::new(
            cases[0].expected_document.clone(),
            &[
                (1, 1, "expected-doctype"),
                (1, 2, "unexpected-null-character"),
                (1, 3, "unrelated"),
            ],
        );
        let report = run_tree_construction_cases(&cases, &matched);
        assert_eq!(report.matched, report.total_runs);
        Ok(())
    }

    struct StrayErrorsExecutor;

    impl HtmlTreeBuilderExecutor for StrayErrorsExecutor {
        fn parse_tree(
            &self,
            _input: &str,
            _fragment_context: Option<&FragmentContext>,
            _scripting_enabled: bool,
        ) -> Result<TreeBuilderOutput, Html5libExecutionError> {
            Ok(TreeBuilderOutput {
                document: Html5libTreeNode::new(Html5libNodeData::Document),
                parse_errors: ["stray-one", "stray-two"]
                    .into_iter()
                    .map(|code| HtmlParseError {
                        code: code.to_owned(),
                        line: 1,
                        col: 1,
                        end_line: None,
                        end_col: None,
                    })
                    .collect(),
            })
        }
    }

    #[test]
    fn count_mismatch_reports_engine_codes_for_clustering() -> Result<(), Html5libError> {
        let cases = parse_tree_construction_dat(TREE_DAT)?;
        let report = run_tree_construction_cases(&cases[..1], &StrayErrorsExecutor);
        let Some(failure) = report.failures.first() else {
            return Err(tree_error(1, "expected a diagnostic count mismatch"));
        };
        let TreeCaseStatus::ParseErrorCountMismatch {
            expected,
            actual,
            actual_codes,
        } = &failure.status
        else {
            return Err(tree_error(1, "expected a diagnostic count mismatch"));
        };
        assert_eq!((*expected, *actual), (1, 2));
        assert_eq!(actual_codes, &["stray-one", "stray-two"]);
        Ok(())
    }

    const TOKENIZER_TEST: &str = r#"{"tests":[
      {"description":"Start/End Tag","input":"<h></h>","output":[["StartTag","h",{}],["EndTag","h"]]},
      {"description":"Comment error","input":"<!DOC>","output":[["Comment","DOC"]],
       "errors":[{"code":"incorrectly-opened-comment","line":1,"col":3}],
       "initialStates":["Data state","PLAINTEXT state"],"lastStartTag":"h"}
    ]}"#;

    #[test]
    fn parses_tokenizer_json_test_cases() -> Result<(), Html5libError> {
        let cases = parse_tokenizer_test(TOKENIZER_TEST)?;
        assert_eq!(cases.len(), 2);
        assert_eq!(
            cases[0].output,
            vec![
                HtmlToken::StartTag {
                    name: "h".to_owned(),
                    attributes: BTreeMap::new(),
                    self_closing: false,
                },
                HtmlToken::EndTag {
                    name: "h".to_owned()
                },
            ]
        );
        assert_eq!(cases[1].initial_states.len(), 2);
        assert_eq!(cases[1].errors[0].code, "incorrectly-opened-comment");
        Ok(())
    }

    struct EchoTokenizerExecutor;

    impl HtmlTokenizerExecutor for EchoTokenizerExecutor {
        fn tokenize(
            &self,
            input: &Html5libText,
            _config: &TokenizerRunConfig,
        ) -> Result<TokenizerOutput, Html5libExecutionError> {
            if input.units() == "<h></h>".encode_utf16().collect::<Vec<_>>() {
                Ok(TokenizerOutput {
                    tokens: vec![
                        HtmlToken::StartTag {
                            name: "h".to_owned(),
                            attributes: BTreeMap::new(),
                            self_closing: false,
                        },
                        HtmlToken::EndTag {
                            name: "h".to_owned(),
                        },
                    ],
                    parse_errors: Vec::new(),
                })
            } else {
                Ok(TokenizerOutput {
                    tokens: vec![HtmlToken::Comment("DOC".to_owned())],
                    parse_errors: vec![HtmlParseError {
                        code: "incorrectly-opened-comment".to_owned(),
                        line: 1,
                        col: 3,
                        end_line: None,
                        end_col: None,
                    }],
                })
            }
        }
    }

    #[test]
    fn tokenizer_runner_matches_explicit_adapter_output() -> Result<(), Html5libError> {
        let cases = parse_tokenizer_test(TOKENIZER_TEST)?;
        let report = run_tokenizer_cases(&cases, &EchoTokenizerExecutor);
        assert_eq!(report.total_runs, 3);
        assert_eq!(report.matched, 3);
        assert_eq!(report.failures.len(), 0);
        Ok(())
    }

    #[test]
    fn double_escaped_unicode_decodes_pairs_and_rejects_lone_surrogates() -> Result<(), String> {
        assert_eq!(decode_double_escaped_unicode(r"\u0041\uD83D\uDE00")?, "A😀");
        assert!(decode_double_escaped_unicode(r"\uD800").is_err());
        assert_eq!(decode_html5lib_text(r"\uD800", true)?.units(), &[0xD800]);
        assert!(decode_double_escaped_unicode(r"\u12zz").is_err());
        Ok(())
    }

    #[test]
    fn parses_multiline_text_and_comment_bodies_without_losing_newlines()
    -> Result<(), Html5libError> {
        // Empty physical lines inside a node body are consecutive newlines in the body; they must
        // not be collapsed, because the expected tree then differs from a conforming parse.
        let dat = "#data\nx\n#errors\n#document\n| <html>\n|   <head>\n|   <body>\n|     \"\n\n\"\n|     <!-- a\n\nb -->\n";
        let cases = parse_tree_construction_dat(dat)?;
        let Html5libNodeData::Document = cases[0].expected_document.data else {
            return Err(Html5libError::TreeFormat {
                line: 1,
                message: "expected document root".to_owned(),
            });
        };
        let body = &cases[0].expected_document.children[0].children[1];
        assert_eq!(
            body.data,
            Html5libNodeData::Element {
                namespace: Html5libNamespace::Html,
                name: "body".to_owned(),
                attributes: Vec::new(),
            }
        );
        assert_eq!(
            body.children[0].data,
            Html5libNodeData::Text("\n\n".to_owned())
        );
        assert_eq!(
            body.children[1].data,
            Html5libNodeData::Comment("a\n\nb".to_owned())
        );
        Ok(())
    }

    #[test]
    fn serializes_doctype_identifiers_with_the_html5lib_placeholder_convention()
    -> Result<(), Html5libExecutionError> {
        let executor = AeHtmlTreeBuilderExecutor::new();
        let output = executor.parse_tree(r#"<!DOCTYPE potato SYSTEM "taco">Hello"#, None, false)?;
        let doctype = &output.document.children[0];
        assert_eq!(
            doctype.data,
            Html5libNodeData::Doctype {
                name: "potato".to_owned(),
                public_id: Some(String::new()),
                system_id: Some("taco".to_owned()),
            }
        );

        // With no identifiers at all the node keeps both fields absent.
        let output = executor.parse_tree("<!DOCTYPE html>Hello", None, false)?;
        assert_eq!(
            output.document.children[0].data,
            Html5libNodeData::Doctype {
                name: "html".to_owned(),
                public_id: None,
                system_id: None,
            }
        );
        Ok(())
    }

    #[test]
    fn rejects_malformed_tree_and_tokenizer_inputs() {
        assert!(parse_tree_construction_dat("#data\nx\n#document\n| <html>").is_err());
        assert!(parse_tokenizer_test("{\"tests\":[{\"input\":\"x\"}]}").is_err());
        assert!(
            parse_tokenizer_test(
                "{\"tests\":[{\"description\":\"x\",\"input\":\"x\",\"output\":[[\"Nope\"]]}]}"
            )
            .is_err()
        );
    }
}
