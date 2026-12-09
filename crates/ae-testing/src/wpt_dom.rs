//! First WPT execution harness for DOM tests over the JavaScript DOM bridge.
//!
//! Spec: WHATWG DOM §4 (nodes, attributes, selectors) and WHATWG HTML §7.3
//! (`Window.document`), exercised through [`ae_runtime::WindowProxy`]. Subtest
//! reporting follows the `web-platform-tests` `testharness.js` contract for the
//! synchronous surface plus `promise_test`.
//!
//! A run is one realm per test file: install the bridge, load the file's own
//! markup as the runtime document when it is an `.html` file, evaluate
//! [`HARNESS_PRELUDE`] (engine code, not vendored WPT), then evaluate the file's
//! scripts in document order. The prelude records subtest rows in
//! `__wpt.results`; the runner reads them back with `JSON.stringify` and parses
//! them with `ae-specgen`, so a harness bug cannot silently become a pass.
//!
//! HTML files are parsed by `ae-html`'s document algorithm and imported into
//! `ae-dom` before any script runs, so `document.getElementById("parentEl")` and
//! friends see the markup the test was written against. The doctype, `<html>`,
//! `<head>`, `<body>` attributes, `<title>`, text, and comments all survive; the
//! script elements the harness owns are removed from the markup and evaluated
//! from the extraction list instead. `.any.js` files keep the runtime's empty
//! `<html><body>` skeleton because they carry no markup of their own.
//!
//! # External scripts
//!
//! WPT DOM tests routinely depend on helper scripts: `<script src="...">` in an
//! `.html` test and `// META: script=...` comments in `.any.js` and `.html`
//! tests. This harness loads those includes from disk instead of silently
//! dropping them, with three rules:
//!
//! * Resolution is relative to the include's own test file, or to the
//!   `--tests` corpus root for a `/`-leading URL. Query strings and fragments
//!   are ignored, as the WPT server does.
//! * The corpus root is a hard boundary. The root is resolved to its canonical
//!   filesystem path, and every include is normalised lexically against it. Any
//!   include whose path would climb out of the root (`../..`), and any include
//!   with a URL scheme or protocol-relative host, is recorded as skipped and
//!   never read. Below the root the guard is lexical: symlinks inside the corpus
//!   are followed as the filesystem resolves them.
//! * The WPT harness files (`testharness.js`, `testharnessreport.js`) are
//!   supplied by [`HARNESS_PRELUDE`]; their includes are recorded as
//!   harness-provided and are not read from the corpus, so a real WPT checkout
//!   cannot replace the engine-owned harness mid-run.
//!
//! Every include produces one [`ExternalScript`] record with an explicit status,
//! including the ones that are not loaded; a missing helper is a note, never a
//! silent pass or a harness abort. Loaded scripts run at their document
//! position relative to inline blocks, so a helper in `<head>` is evaluated
//! before the inline block after it.
//!
//! Status policy, applied uniformly to every file:
//! * `PASS` — the prelude completed the subtest without an exception.
//! * `FAIL` — an assertion failed, a `promise_test` rejected, or a test body
//!   returned the wrong shape.
//! * `ERROR` — the harness itself could not run the subtest: an exception escaped
//!   a script block with no active test, the prelude could not be evaluated, or the
//!   results were unreadable.
//! * `UNSUPPORTED` — the subtest could not execute because the bridge lacks an
//!   API (`ReferenceError`/`TypeError` naming a missing global or callable), or
//!   the test declared an optional feature unsupported.
//!
//! `async_test` is reported `UNSUPPORTED` rather than faked, and a `promise_test`
//! that never settles is `FAIL`. Nothing is skipped silently: a file with no
//! inline script still gets a file row with `executed_scripts: 0` and a note.
//!
//! `missing_apis` is collected from `UNSUPPORTED` subtest rows only: those are the
//! rows where a test could not run because the bridge lacks the surface. An
//! `ERROR` row's full message is retained in the file row, so an uncaught
//! top-level `ReferenceError` is still visible; it is not folded into the API
//! list because an external helper that is skipped produces the same shape.
//!
//! Each file runs in the production `GcConfig` cage (the small embedder cage in
//! [`WindowProxy::new`] is too small for this corpus) with a finite instruction
//! budget, so a runaway test becomes a host-error row rather than a hang.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};

use ae_gc::GcConfig;
use ae_runtime::WindowProxy;
use ae_specgen::{JsonValue, parse_json, to_json_string_pretty};

/// Engine-owned `testharness.js` subset evaluated before every test file.
///
/// Kept as a JavaScript asset so the harness reads as one reviewable unit.
pub const HARNESS_PRELUDE: &str = include_str!("wpt_dom_prelude.js");

/// Per-script bytecode budget. Generous for any `dom/nodes` test, small enough
/// that a runaway loop becomes a deterministic host-error row instead of a hang.
pub const INSTRUCTION_FUEL: u64 = 50_000_000;

/// Machine-readable subtest status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SubtestStatus {
    /// Assertions passed and the subtest completed.
    Pass,
    /// An assertion failed or a promise rejected.
    Fail,
    /// The harness could not run the subtest.
    Error,
    /// The bridge surface needed by the subtest is absent.
    Unsupported,
}

impl SubtestStatus {
    /// Canonical uppercase spelling used in JSON evidence.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Error => "ERROR",
            Self::Unsupported => "UNSUPPORTED",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "PASS" => Some(Self::Pass),
            "FAIL" => Some(Self::Fail),
            "ERROR" => Some(Self::Error),
            "UNSUPPORTED" => Some(Self::Unsupported),
            _ => None,
        }
    }
}

/// One subtest row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtestResult {
    /// Test name as written by the test file.
    pub name: String,
    /// Outcome.
    pub status: SubtestStatus,
    /// Diagnostic message; empty for a clean pass.
    pub message: String,
    /// Thrown error's `name`, used only to classify missing bridge surface.
    pub error_name: String,
}

/// One executed (or deliberately not executed) test file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileResult {
    /// Path relative to the `--tests` root, with `/` separators.
    pub path: String,
    /// Number of inline script blocks evaluated.
    pub executed_scripts: usize,
    /// Number of external includes read from the corpus and evaluated.
    pub executed_externals: usize,
    /// Every external include named by the file, in source order, with its outcome.
    pub externals: Vec<ExternalScript>,
    /// Structural notes such as skipped module scripts, refused includes, or a
    /// missing inline script.
    pub notes: Vec<String>,
    /// Subtest rows in registration order, followed by harness rows.
    pub subtests: Vec<SubtestResult>,
}

impl FileResult {
    /// Count of rows with `status`.
    #[must_use]
    pub fn count(&self, status: SubtestStatus) -> usize {
        self.subtests
            .iter()
            .filter(|row| row.status == status)
            .count()
    }

    /// Include URLs that were not evaluated: missing, unreadable, remote, or
    /// escaping the corpus root.
    #[must_use]
    pub fn skipped_externals(&self) -> Vec<String> {
        self.externals
            .iter()
            .filter(|include| include.status.is_skipped())
            .map(|include| include.url.clone())
            .collect()
    }

    /// Include URLs satisfied by the engine-owned [`HARNESS_PRELUDE`].
    #[must_use]
    pub fn harness_externals(&self) -> Vec<String> {
        self.externals
            .iter()
            .filter(|include| include.status == ExternalStatus::HarnessProvided)
            .map(|include| include.url.clone())
            .collect()
    }
}

/// What the harness did with one external script include.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ExternalStatus {
    /// Read from the corpus root and evaluated at its document position.
    Loaded,
    /// Supplied by [`HARNESS_PRELUDE`] instead of the corpus.
    HarnessProvided,
    /// A URL with a scheme or a protocol-relative host; never fetched.
    Remote,
    /// Lexical resolution would climb out of the corpus root.
    EscapedRoot,
    /// No file at the resolved path.
    Missing,
    /// A file exists but could not be read as text.
    Unreadable,
}

impl ExternalStatus {
    /// Canonical uppercase spelling used in JSON evidence.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Loaded => "LOADED",
            Self::HarnessProvided => "HARNESS",
            Self::Remote => "REMOTE",
            Self::EscapedRoot => "ESCAPED_ROOT",
            Self::Missing => "MISSING",
            Self::Unreadable => "UNREADABLE",
        }
    }

    /// Whether the include was neither loaded nor supplied by the harness.
    #[must_use]
    pub const fn is_skipped(self) -> bool {
        matches!(
            self,
            Self::Remote | Self::EscapedRoot | Self::Missing | Self::Unreadable
        )
    }
}

/// One external script include named by a test file and what became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalScript {
    /// Include URL exactly as written in the file.
    pub url: String,
    /// 1-based `<script>` element ordinal, or `0` for a `// META: script=`
    /// directive, which always precedes the file body.
    pub ordinal: usize,
    /// Outcome.
    pub status: ExternalStatus,
    /// Corpus-relative path, `/`-separated; present only when loaded.
    pub path: Option<String>,
}

/// A missing bridge API observed by one or more subtests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingApi {
    /// Global or callable the tests expected to exist.
    pub name: String,
    /// Number of subtest rows that reported it.
    pub occurrences: usize,
    /// Files that reported it, sorted.
    pub files: Vec<String>,
}

/// Whole-run totals.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Totals {
    /// Files matched by `--filter`/`--limit` and selected for execution.
    pub files_selected: usize,
    /// Files that evaluated at least one script, inline or external.
    pub files_executed: usize,
    /// Files that produced at least one subtest row.
    pub files_with_subtests: usize,
    /// Total subtest rows.
    pub subtests: usize,
    /// `PASS` rows.
    pub pass: usize,
    /// `FAIL` rows.
    pub fail: usize,
    /// `ERROR` rows.
    pub error: usize,
    /// `UNSUPPORTED` rows.
    pub unsupported: usize,
    /// `UNSUPPORTED` rows whose missing API could not be named (the VM reports
    /// `Value is not a function` without the property that was absent).
    pub unresolved_unsupported: usize,
    /// Candidate files in the tests tree whose extension this harness does not run.
    pub skipped_by_extension: usize,
}

/// Aggregated run report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunReport {
    /// `--tests` path as supplied by the caller.
    pub tests: String,
    /// `--filter` substring, when supplied.
    pub filter: Option<String>,
    /// `--limit`, when supplied.
    pub limit: Option<usize>,
    /// Per-file rows sorted by path.
    pub files: Vec<FileResult>,
    /// Missing bridge surface, sorted by name.
    pub missing_apis: Vec<MissingApi>,
    /// Totals.
    pub totals: Totals,
}

/// Options for [`run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOptions {
    /// Directory or single file to execute.
    pub tests: PathBuf,
    /// Only run paths containing this substring.
    pub filter: Option<String>,
    /// Maximum number of files to execute after filtering.
    pub limit: Option<usize>,
}

/// Loader or usage failure. Conformance outcomes never produce an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WptDomError {
    /// The tests path could not be read.
    Io(String),
    /// The caller supplied an unusable path.
    Usage(String),
}

impl std::fmt::Display for WptDomError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) => write!(formatter, "WPT DOM I/O error: {message}"),
            Self::Usage(message) => write!(formatter, "WPT DOM usage error: {message}"),
        }
    }
}

impl std::error::Error for WptDomError {}

/// One inline script block extracted from a test file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptBlock {
    /// 1-based ordinal among all `<script>` elements in the file.
    pub ordinal: usize,
    /// 1-based line where the block's content begins.
    pub line: usize,
    /// JavaScript source of the block.
    pub source: String,
}

/// One external script include named by a test file, before resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalReference {
    /// 1-based `<script>` element ordinal, or `0` for a `// META: script=`
    /// directive.
    pub ordinal: usize,
    /// Include URL as written.
    pub url: String,
}

/// Result of extracting the runnable scripts of one test file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractedScripts {
    /// Runnable inline blocks in source order.
    pub blocks: Vec<ScriptBlock>,
    /// External includes in source order; [`ScriptBlock`]s and includes are
    /// interleaved by `ordinal` when evaluated.
    pub externals: Vec<ExternalReference>,
    /// Module scripts, which this lane does not load.
    pub skipped_modules: usize,
    /// Scripts with a non-JavaScript `type`.
    pub skipped_types: usize,
}

/// Extracts the runnable scripts of `path` from `source`.
///
/// `.any.js` files are one script block plus their `// META: script=` includes.
/// `.html` files contribute inline `<script>` blocks without `src` and their
/// external includes; module scripts and non-JavaScript `type` values are
/// recorded as skipped instead of being executed as classic scripts.
#[must_use]
pub fn extract_test_source(path: &Path, source: &str) -> ExtractedScripts {
    if is_any_js(path) {
        return ExtractedScripts {
            blocks: vec![ScriptBlock {
                ordinal: 1,
                line: 1,
                source: source.to_owned(),
            }],
            externals: meta_script_references(source, &[])
                .into_iter()
                .map(|url| ExternalReference { ordinal: 0, url })
                .collect(),
            ..ExtractedScripts::default()
        };
    }
    extract_html_scripts(source)
}

fn is_any_js(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".any.js"))
}

/// One `<script>` element located in an HTML test file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ScriptElement {
    /// Byte offset of the start tag's `<`.
    start: usize,
    /// Byte offset just past the end tag's `>`.
    end: usize,
    /// Byte offset of the first byte of element content.
    content_start: usize,
    /// Byte offset just past the last byte of element content.
    content_end: usize,
    /// Text between the tag name and the start tag's `>`, with the original case
    /// preserved: include URLs are filesystem paths and must not be folded.
    attributes: String,
}

/// How a `<script>` element is treated by the harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScriptKind<'a> {
    /// A `<script src>` element: resolved and loaded from the corpus, or recorded
    /// as skipped.
    External(&'a str),
    /// `type="module"`: skipped, since this lane has no module loader.
    Module,
    /// A non-JavaScript `type`: inert data, never executed.
    OtherType,
    /// An inline classic script: the runnable blocks of the file.
    Classic,
}

fn script_kind(attributes: &str) -> ScriptKind<'_> {
    if let Some(src) = attribute_value(attributes, "src") {
        return ScriptKind::External(src);
    }
    match attribute_value(attributes, "type") {
        Some(kind) if is_module_type(kind) => ScriptKind::Module,
        Some(kind) if !is_classic_script_type(kind) => ScriptKind::OtherType,
        _ => ScriptKind::Classic,
    }
}

/// Locates complete `<script>...</script>` elements in `source`.
///
/// The scan is deliberately text-level, matching [`extract_html_scripts`]: script
/// content is raw text in HTML, so a `<script>` substring inside markup is only
/// recognised by its start tag, and an unterminated element is left to the parser.
fn script_elements(source: &str) -> Vec<ScriptElement> {
    let lower = source.to_ascii_lowercase();
    let mut found = Vec::new();
    let mut cursor = 0usize;
    while let Some(offset) = lower[cursor..].find("<script") {
        let start = cursor + offset;
        let after_name = start + "<script".len();
        let is_tag = lower[after_name..]
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_whitespace() || ch == '>' || ch == '/');
        if !is_tag {
            cursor = after_name;
            continue;
        }
        let Some(open_end_offset) = lower[after_name..].find('>') else {
            break;
        };
        let open_end = after_name + open_end_offset;
        let Some(close_offset) = lower[open_end..].find("</script") else {
            break;
        };
        let close_start = open_end + close_offset;
        let Some(close_end_offset) = lower[close_start..].find('>') else {
            break;
        };
        let end = close_start + close_end_offset + 1;
        found.push(ScriptElement {
            start,
            end,
            content_start: open_end + 1,
            content_end: close_start,
            attributes: source[after_name..open_end].to_owned(),
        });
        cursor = end;
    }
    found
}

/// Extracts inline classic `<script>` blocks and external includes from an HTML
/// document.
#[must_use]
pub fn extract_html_scripts(source: &str) -> ExtractedScripts {
    let mut extracted = ExtractedScripts::default();
    let elements = script_elements(source);
    let script_ranges: Vec<(usize, usize)> = elements
        .iter()
        .map(|element| (element.content_start, element.content_end))
        .collect();
    for (index, element) in elements.into_iter().enumerate() {
        let content = &source[element.content_start..element.content_end];
        let content_line = 1 + source[..element.content_start]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count();
        match script_kind(&element.attributes) {
            ScriptKind::External(src) => extracted.externals.push(ExternalReference {
                ordinal: index + 1,
                url: src.to_owned(),
            }),
            ScriptKind::Module => extracted.skipped_modules += 1,
            ScriptKind::OtherType => extracted.skipped_types += 1,
            ScriptKind::Classic if !content.trim().is_empty() => {
                extracted.blocks.push(ScriptBlock {
                    ordinal: index + 1,
                    line: content_line,
                    source: content.to_owned(),
                });
            }
            ScriptKind::Classic => {}
        }
    }
    // `// META: script=` metadata in an HTML test lives in a comment; a
    // `META`-shaped line inside a `<script>` body is that script's own comment,
    // not metadata, so script content is masked out.
    extracted.externals.extend(
        meta_script_references(source, &script_ranges)
            .into_iter()
            .map(|url| ExternalReference { ordinal: 0, url }),
    );
    extracted
}

/// Returns the test file's markup with every script element the harness owns
/// removed, so the markup can be loaded as the runtime document.
///
/// Removed: inline classic scripts (they are evaluated afterwards from
/// [`ExtractedScripts`], and their source must not survive as document text) and
/// `<script src>` elements (they are evaluated separately by the external
/// loader, and an inert element for an include that was refused would only add
/// noise). Kept: module and non-JavaScript `type` scripts, which the harness
/// never executes and which tests sometimes use as data, and every other node
/// byte-for-byte, so the document parse sees the file's real attributes,
/// comments, doctype, and text.
#[must_use]
pub fn document_markup(source: &str) -> String {
    let mut markup = String::with_capacity(source.len());
    let mut cursor = 0usize;
    for element in script_elements(source) {
        if matches!(
            script_kind(&element.attributes),
            ScriptKind::Module | ScriptKind::OtherType
        ) {
            continue;
        }
        markup.push_str(&source[cursor..element.start]);
        cursor = element.end;
    }
    markup.push_str(&source[cursor..]);
    markup
}

fn is_module_type(kind: &str) -> bool {
    kind.eq_ignore_ascii_case("module")
}

fn is_classic_script_type(kind: &str) -> bool {
    let kind = kind.trim().to_ascii_lowercase();
    kind.is_empty()
        || kind == "text/javascript"
        || kind == "application/javascript"
        || kind == "text/ecmascript"
        || kind == "application/ecmascript"
        || kind == "application/x-javascript"
}

/// Returns the raw value of the `name` attribute in a tag's attribute list.
fn attribute_value<'a>(attributes: &'a str, name: &str) -> Option<&'a str> {
    let bytes = attributes.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() {
            return None;
        }
        if bytes[index] == b'/' {
            index += 1;
            continue;
        }
        let name_start = index;
        while index < bytes.len()
            && !bytes[index].is_ascii_whitespace()
            && bytes[index] != b'='
            && bytes[index] != b'/'
        {
            index += 1;
        }
        let attribute = &attributes[name_start..index];
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index < bytes.len() && bytes[index] == b'=' {
            index += 1;
            while index < bytes.len() && bytes[index].is_ascii_whitespace() {
                index += 1;
            }
            let value = if index < bytes.len() && (bytes[index] == b'"' || bytes[index] == b'\'') {
                let quote = bytes[index];
                index += 1;
                let value_start = index;
                while index < bytes.len() && bytes[index] != quote {
                    index += 1;
                }
                let value = &attributes[value_start..index.min(bytes.len())];
                if index < bytes.len() {
                    index += 1;
                }
                value
            } else {
                let value_start = index;
                while index < bytes.len() && !bytes[index].is_ascii_whitespace() {
                    index += 1;
                }
                &attributes[value_start..index]
            };
            if attribute.eq_ignore_ascii_case(name) {
                return Some(value);
            }
        } else if attribute.eq_ignore_ascii_case(name) {
            return Some("");
        }
    }
    None
}

/// Parses `META: script=...` directives out of a test file's metadata comments.
///
/// WPT metadata is a comma-separated directive list in a comment that starts with
/// `META:`. `script=` may repeat, and one metadata line may hold several
/// directives, so only `script=` entries are collected, in source order.
/// `skip_ranges` masks element content that is not metadata text (an HTML
/// `<script>` body), so a script's own comment cannot claim an include.
fn meta_script_references(source: &str, skip_ranges: &[(usize, usize)]) -> Vec<String> {
    let mut urls = Vec::new();
    let mut line_start = 0usize;
    for line in source.split_inclusive('\n') {
        let masked = skip_ranges
            .iter()
            .any(|(start, end)| line_start >= *start && line_start < *end);
        line_start += line.len();
        if masked {
            continue;
        }
        let Some(directives) = meta_directives(line.trim()) else {
            continue;
        };
        for directive in directives.split(',') {
            let directive = directive.trim();
            if let Some(url) = directive.strip_prefix("script=") {
                let url = url.trim();
                if !url.is_empty() {
                    urls.push(url.to_owned());
                }
            }
        }
    }
    urls
}

/// Returns the directive list of a `META:` comment line, without its delimiters.
///
/// Accepted forms are the ones WPT uses: `// META: ...` and `/* META: ... */` in
/// JavaScript, and `<!-- META: ... -->` in HTML.
fn meta_directives(line: &str) -> Option<&str> {
    let body = line
        .strip_prefix("//")
        .or_else(|| line.strip_prefix("/*"))
        .or_else(|| line.strip_prefix("<!--"))?;
    let body = body.trim_start().strip_prefix("META:")?;
    Some(body.trim_end_matches("*/").trim_end_matches("-->").trim())
}

/// One external include after resolution, with the source to evaluate.
#[derive(Debug, Clone)]
struct ResolvedInclude {
    reference: ExternalReference,
    outcome: ResolvedOutcome,
}

/// Outcome of resolving one include against the corpus.
#[derive(Debug, Clone)]
enum ResolvedOutcome {
    /// Source read from `relative`, a corpus-relative `/`-separated path.
    Loaded { relative: String, source: String },
    /// The engine-owned harness supplies this include.
    HarnessProvided,
    /// A URL with a scheme or a protocol-relative host.
    Remote,
    /// Lexical resolution would climb out of the corpus root.
    EscapedRoot,
    /// No file at the resolved path.
    Missing,
    /// A file exists but is not readable text.
    Unreadable,
}

impl ResolvedInclude {
    const fn status(&self) -> ExternalStatus {
        match self.outcome {
            ResolvedOutcome::Loaded { .. } => ExternalStatus::Loaded,
            ResolvedOutcome::HarnessProvided => ExternalStatus::HarnessProvided,
            ResolvedOutcome::Remote => ExternalStatus::Remote,
            ResolvedOutcome::EscapedRoot => ExternalStatus::EscapedRoot,
            ResolvedOutcome::Missing => ExternalStatus::Missing,
            ResolvedOutcome::Unreadable => ExternalStatus::Unreadable,
        }
    }

    fn record(&self) -> ExternalScript {
        let path = match &self.outcome {
            ResolvedOutcome::Loaded { relative, .. } => Some(relative.clone()),
            _ => None,
        };
        ExternalScript {
            url: self.reference.url.clone(),
            ordinal: self.reference.ordinal,
            status: self.status(),
            path,
        }
    }

    /// Note explaining a refused include; absent for includes that ran.
    fn note(&self) -> Option<String> {
        let reason = match self.outcome {
            ResolvedOutcome::Loaded { .. } | ResolvedOutcome::HarnessProvided => return None,
            ResolvedOutcome::Remote => "external-remote",
            ResolvedOutcome::EscapedRoot => "external-escaped-root",
            ResolvedOutcome::Missing => "external-missing",
            ResolvedOutcome::Unreadable => "external-unreadable",
        };
        Some(format!("{reason}: {}", self.reference.url))
    }

    const fn is_loaded(&self) -> bool {
        matches!(self.outcome, ResolvedOutcome::Loaded { .. })
    }
}

/// Resolves every include of one test file against `root`, in evaluation order.
///
/// The sort is stable, so `META: script=` includes (ordinal `0`) keep their
/// metadata order ahead of the file's own `<script>` elements.
fn resolve_includes(
    root: &Path,
    test_dir: &Path,
    references: &[ExternalReference],
) -> Vec<ResolvedInclude> {
    let mut resolved: Vec<ResolvedInclude> = references
        .iter()
        .map(|reference| ResolvedInclude {
            reference: reference.clone(),
            outcome: resolve_include(root, test_dir, reference),
        })
        .collect();
    resolved.sort_by_key(|include| include.reference.ordinal);
    resolved
}

/// Resolves one include, enforcing the corpus-root boundary.
fn resolve_include(root: &Path, test_dir: &Path, reference: &ExternalReference) -> ResolvedOutcome {
    let Some(target) = script_url_path(&reference.url) else {
        return ResolvedOutcome::Missing;
    };
    if is_remote_reference(target) {
        return ResolvedOutcome::Remote;
    }
    let base = if target.starts_with('/') {
        root
    } else {
        test_dir
    };
    let Some(path) = normalize_under(root, &base.join(target.trim_start_matches('/'))) else {
        return ResolvedOutcome::EscapedRoot;
    };
    if is_harness_resource(&path) {
        return ResolvedOutcome::HarnessProvided;
    }
    match fs::read_to_string(&path) {
        Ok(source) => ResolvedOutcome::Loaded {
            relative: relative_label(root, &path),
            source,
        },
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::NotADirectory
                    | std::io::ErrorKind::IsADirectory
            ) =>
        {
            ResolvedOutcome::Missing
        }
        Err(_) => ResolvedOutcome::Unreadable,
    }
}

/// Returns the path portion of an include URL, dropping the query string and
/// fragment that the WPT server ignores.
fn script_url_path(url: &str) -> Option<&str> {
    let trimmed = url.trim();
    let path = trimmed.split(['?', '#']).next().unwrap_or(trimmed).trim();
    if path.is_empty() { None } else { Some(path) }
}

/// Whether an include names another origin and so may never be read locally.
fn is_remote_reference(path: &str) -> bool {
    if path.starts_with("//") {
        return true;
    }
    path.find(':').is_some_and(|index| {
        let scheme = &path[..index];
        scheme.starts_with(|ch: char| ch.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
    })
}

/// WPT harness files that [`HARNESS_PRELUDE`] stands in for.
fn is_harness_resource(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|name| name.to_str()),
        Some("testharness.js" | "testharnessreport.js")
    )
}

/// Lexically normalises `path`, rejecting it when it climbs above its own root.
///
/// A path that normalises to the current directory yields an empty [`PathBuf`];
/// callers that need a boundary treat that as "the working directory".
fn normalize_path(path: &Path) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return None;
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    Some(normalized)
}

/// Normalises `path` lexically and refuses it when the result leaves
/// `boundary`.
fn normalize_under(boundary: &Path, path: &Path) -> Option<PathBuf> {
    let boundary = normalize_path(boundary)?;
    let resolved = normalize_path(path)?;
    if boundary.as_os_str().is_empty() {
        // A `.` corpus root: any relative path that normalised without climbing
        // out is inside it.
        return if resolved.is_absolute() {
            None
        } else {
            Some(resolved)
        };
    }
    if resolved.starts_with(&boundary) {
        Some(resolved)
    } else {
        None
    }
}

/// The directory that bounds `/`-leading include URLs and every `..` traversal.
fn corpus_root(tests: &Path) -> PathBuf {
    if tests.is_file() {
        return tests
            .parent()
            .map_or_else(|| tests.to_path_buf(), Path::to_path_buf);
    }
    tests.to_path_buf()
}

/// Executes every selected test file and aggregates the report.
///
/// # Errors
/// Returns [`WptDomError`] when `options.tests` cannot be read or is neither a
/// directory nor a file.
pub fn run(options: &RunOptions) -> Result<RunReport, WptDomError> {
    // The canonical root is the include boundary: it makes a relative `--tests`
    // path and a symlinked corpus resolve against the same baseline, so an
    // include can never be judged against a different spelling of the root.
    let tests = fs::canonicalize(&options.tests).unwrap_or_else(|_| options.tests.clone());
    let (mut files, skipped_by_extension) = collect_test_files(&tests)?;
    files.sort();
    let root = corpus_root(&tests);
    let mut selected: Vec<(PathBuf, String)> = Vec::new();
    for file in files {
        let label = relative_label(&tests, &file);
        if let Some(filter) = &options.filter
            && !label.contains(filter.as_str())
        {
            continue;
        }
        selected.push((file, label));
    }
    if let Some(limit) = options.limit {
        selected.truncate(limit);
    }

    let mut results = Vec::with_capacity(selected.len());
    for (path, label) in &selected {
        results.push(run_file(path, label, &root));
    }

    let mut totals = Totals {
        files_selected: results.len(),
        skipped_by_extension,
        ..Totals::default()
    };
    for result in &results {
        if result.executed_scripts > 0 || result.executed_externals > 0 {
            totals.files_executed += 1;
        }
        if !result.subtests.is_empty() {
            totals.files_with_subtests += 1;
        }
        totals.subtests += result.subtests.len();
        totals.pass += result.count(SubtestStatus::Pass);
        totals.fail += result.count(SubtestStatus::Fail);
        totals.error += result.count(SubtestStatus::Error);
        totals.unsupported += result.count(SubtestStatus::Unsupported);
        totals.unresolved_unsupported += result
            .subtests
            .iter()
            .filter(|row| {
                row.status == SubtestStatus::Unsupported && missing_api_name(&row.message).is_none()
            })
            .count();
    }

    Ok(RunReport {
        tests: options.tests.display().to_string(),
        filter: options.filter.clone(),
        limit: options.limit,
        missing_apis: collect_missing_apis(&results),
        files: results,
        totals,
    })
}

fn relative_label(root: &Path, file: &Path) -> String {
    if root.is_file() {
        return file.file_name().map_or_else(
            || file.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
    }
    let relative = file.strip_prefix(root).unwrap_or(file);
    relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn collect_test_files(root: &Path) -> Result<(Vec<PathBuf>, usize), WptDomError> {
    if root.is_file() {
        return Ok((vec![root.to_path_buf()], 0));
    }
    if !root.is_dir() {
        return Err(WptDomError::Usage(format!(
            "--tests path {} is neither a file nor a directory",
            root.display()
        )));
    }
    let mut tests = Vec::new();
    let mut other = 0usize;
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let entries = fs::read_dir(&directory)
            .map_err(|error| WptDomError::Io(format!("read {}: {error}", directory.display())))?;
        for entry in entries {
            let entry = entry.map_err(|error| {
                WptDomError::Io(format!("entry in {}: {error}", directory.display()))
            })?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if is_supported_test(&path) {
                tests.push(path);
            } else {
                other += 1;
            }
        }
    }
    Ok((tests, other))
}

fn is_supported_test(path: &Path) -> bool {
    if is_any_js(path) {
        return true;
    }
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("html"))
}

fn run_file(path: &Path, label: &str, root: &Path) -> FileResult {
    let mut result = FileResult {
        path: label.to_owned(),
        executed_scripts: 0,
        executed_externals: 0,
        externals: Vec::new(),
        notes: Vec::new(),
        subtests: Vec::new(),
    };
    let Some(source) = read_source(path, &mut result) else {
        return result;
    };
    let extracted = extract_test_source(path, &source);
    let test_dir = path.parent().unwrap_or(root);
    let includes = resolve_includes(root, test_dir, &extracted.externals);
    record_extraction(&mut result, &extracted, &includes);
    if extracted.blocks.is_empty() && !includes.iter().any(ResolvedInclude::is_loaded) {
        return result;
    }
    let Some(mut window) = open_window(&mut result) else {
        return result;
    };
    if !is_any_js(path) {
        load_document(&mut window, &source, &mut result);
    }
    if !install_harness(&mut window, &mut result, label) {
        return result;
    }
    let mut harness_rows = Vec::new();
    let steps = execution_plan(&extracted.blocks, &includes);
    evaluate_steps(&mut window, &steps, &mut result, &mut harness_rows);
    finish_harness(&mut window, &mut result, &mut harness_rows);
    result.subtests.extend(harness_rows);
    result
}

fn read_source(path: &Path, result: &mut FileResult) -> Option<String> {
    let Ok(bytes) = fs::read(path) else {
        result.notes.push("read-error".to_owned());
        result.subtests.push(harness_row(
            "<file>",
            SubtestStatus::Error,
            format!("cannot read {}", path.display()),
        ));
        return None;
    };
    match String::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(error) => {
            result.notes.push("invalid-utf8".to_owned());
            Some(String::from_utf8_lossy(error.as_bytes()).into_owned())
        }
    }
}

fn record_extraction(
    result: &mut FileResult,
    extracted: &ExtractedScripts,
    includes: &[ResolvedInclude],
) {
    result
        .externals
        .extend(includes.iter().map(ResolvedInclude::record));
    result
        .notes
        .extend(includes.iter().filter_map(ResolvedInclude::note));
    if extracted.skipped_modules > 0 {
        result.notes.push(format!(
            "skipped-module-scripts: {}",
            extracted.skipped_modules
        ));
    }
    if extracted.skipped_types > 0 {
        result.notes.push(format!(
            "skipped-non-js-scripts: {}",
            extracted.skipped_types
        ));
    }
    if extracted.blocks.is_empty() {
        let loaded = includes.iter().any(ResolvedInclude::is_loaded);
        result.notes.push(if loaded {
            "only-external-scripts".to_owned()
        } else if includes.is_empty() {
            "no-inline-scripts".to_owned()
        } else {
            "external-scripts-skipped".to_owned()
        });
    }
}

fn open_window(result: &mut FileResult) -> Option<WindowProxy> {
    let Ok(mut window) = WindowProxy::with_config(GcConfig::default()) else {
        result.subtests.push(harness_row(
            "<realm>",
            SubtestStatus::Error,
            "the JavaScript realm could not be created".to_owned(),
        ));
        return None;
    };
    window.set_instruction_fuel(INSTRUCTION_FUEL);
    if let Err(error) = window.install_dom() {
        result.subtests.push(harness_row(
            "<realm>",
            SubtestStatus::Error,
            format!("the DOM bridge could not be installed: {error}"),
        ));
        return None;
    }
    Some(window)
}

/// Loads an HTML test file's own markup into the runtime document.
///
/// Scripts are stripped from the markup by [`document_markup`]; they are evaluated
/// afterwards in source order. A parse failure is a harness error row, not a run
/// abort, so the test's scripts still report their own outcome against the skeleton.
fn load_document(window: &mut WindowProxy, source: &str, result: &mut FileResult) {
    let markup = document_markup(source);
    if let Err(error) = window.set_document_html(&markup) {
        result.notes.push("document-load-error".to_owned());
        result.subtests.push(harness_row(
            "<document>",
            SubtestStatus::Error,
            format!("the test document could not be parsed: {error}"),
        ));
    }
}

fn install_harness(window: &mut WindowProxy, result: &mut FileResult, label: &str) -> bool {
    if let Err(message) = evaluate(window, HARNESS_PRELUDE) {
        result.subtests.push(harness_row(
            "<harness>",
            SubtestStatus::Error,
            format!("harness prelude failed: {message}"),
        ));
        return false;
    }
    let set_file = format!("__wpt.file = {};", js_string_literal(label));
    if let Err(message) = evaluate(window, &set_file) {
        result.subtests.push(harness_row(
            "<harness>",
            SubtestStatus::Error,
            format!("harness prelude could not be named: {message}"),
        ));
        return false;
    }
    true
}

/// One entry of a file's execution plan.
#[derive(Debug, Clone, Copy)]
enum Step<'a> {
    /// An external include read from the corpus.
    External(&'a ResolvedInclude),
    /// An inline classic script block.
    Inline(&'a ScriptBlock),
}

impl Step<'_> {
    const fn ordinal(self) -> usize {
        match self {
            Self::External(include) => include.reference.ordinal,
            Self::Inline(block) => block.ordinal,
        }
    }
}

/// Interleaves a file's external includes and inline blocks in document order.
///
/// `META: script=` includes carry ordinal `0`, so they precede the file body; the
/// sort is stable, so includes that share an ordinal keep their source order.
fn execution_plan<'a>(blocks: &'a [ScriptBlock], includes: &'a [ResolvedInclude]) -> Vec<Step<'a>> {
    let mut steps = Vec::with_capacity(blocks.len() + includes.len());
    steps.extend(includes.iter().map(Step::External));
    steps.extend(blocks.iter().map(Step::Inline));
    steps.sort_by_key(|step| step.ordinal());
    steps
}

fn evaluate_steps(
    window: &mut WindowProxy,
    steps: &[Step<'_>],
    result: &mut FileResult,
    harness_rows: &mut Vec<SubtestResult>,
) {
    for step in steps {
        let (label, source) = match step {
            Step::Inline(block) => {
                result.executed_scripts += 1;
                (script_label(block), block.source.as_str())
            }
            Step::External(include) => {
                let ResolvedOutcome::Loaded { source, .. } = &include.outcome else {
                    continue;
                };
                result.executed_externals += 1;
                (
                    format!("<script src={}>", js_string_literal(&include.reference.url)),
                    source.as_str(),
                )
            }
        };
        let Err(error) = window.eval(source) else {
            continue;
        };
        let (name, message) = vm_error_parts(&error);
        let single = evaluate(window, "__wpt.single !== null").is_ok_and(|value| value == "true");
        if !single || fold_single_error(window, &name, &message).is_err() {
            harness_rows.push(harness_row(
                &label,
                SubtestStatus::Error,
                format!("{name}: {message}"),
            ));
        }
    }
}

fn fold_single_error(window: &mut WindowProxy, name: &str, message: &str) -> Result<(), String> {
    let script = format!(
        "__wpt.singleError({}, {});",
        js_string_literal(name),
        js_string_literal(message)
    );
    evaluate(window, &script).map(|_| ())
}

fn finish_harness(
    window: &mut WindowProxy,
    result: &mut FileResult,
    harness_rows: &mut Vec<SubtestResult>,
) {
    if let Err(message) = evaluate(window, "__wpt.finish()") {
        harness_rows.push(harness_row(
            "<harness>",
            SubtestStatus::Error,
            format!("harness could not finish: {message}"),
        ));
    }
    match evaluate(window, "JSON.stringify(__wpt.results)") {
        Ok(json) => match parse_results(&json) {
            Ok(rows) => result.subtests.extend(rows),
            Err(message) => harness_rows.push(harness_row(
                "<harness>",
                SubtestStatus::Error,
                format!("unreadable harness results: {message}"),
            )),
        },
        Err(message) => harness_rows.push(harness_row(
            "<harness>",
            SubtestStatus::Error,
            format!("unreadable harness results: {message}"),
        )),
    }
    if result.subtests.is_empty() && harness_rows.is_empty() {
        result.notes.push("no-subtests".to_owned());
    }
}

fn script_label(block: &ScriptBlock) -> String {
    format!("<script #{} line {}>", block.ordinal, block.line)
}

fn harness_row(name: &str, status: SubtestStatus, message: String) -> SubtestResult {
    SubtestResult {
        name: name.to_owned(),
        status,
        message,
        error_name: String::new(),
    }
}

fn evaluate(window: &mut WindowProxy, source: &str) -> Result<String, String> {
    window
        .eval(source)
        .map(|outcome| outcome.value)
        .map_err(|error| error.to_string())
}

/// Parses the prelude's `__wpt.results` JSON into subtest rows.
///
/// A `FAIL` row whose error names missing bridge surface becomes `UNSUPPORTED`;
/// this is the single place where that policy is applied.
fn parse_results(json: &str) -> Result<Vec<SubtestResult>, String> {
    let value = parse_json(json).map_err(|error| format!("JSON: {error}"))?;
    let rows = value
        .as_array()
        .ok_or_else(|| "harness results must be a JSON array".to_owned())?;
    let mut results = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let object = row
            .as_object()
            .ok_or_else(|| format!("results[{index}] must be an object"))?;
        let name = object
            .get("name")
            .and_then(JsonValue::as_str)
            .unwrap_or("<unnamed>")
            .to_owned();
        let raw_status = object
            .get("status")
            .and_then(JsonValue::as_str)
            .unwrap_or("ERROR");
        let message = object
            .get("message")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_owned();
        let error_name = object
            .get("error_name")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_owned();
        let mut status = SubtestStatus::parse(raw_status)
            .ok_or_else(|| format!("results[{index}] has unknown status '{raw_status}'"))?;
        if status == SubtestStatus::Fail && is_missing_surface(&error_name, &message) {
            status = SubtestStatus::Unsupported;
        }
        results.push(SubtestResult {
            name,
            status,
            message,
            error_name,
        });
    }
    Ok(results)
}

fn is_missing_surface(error_name: &str, message: &str) -> bool {
    matches!(error_name, "ReferenceError" | "TypeError") && has_missing_surface_pattern(message)
}

fn has_missing_surface_pattern(message: &str) -> bool {
    message.contains(" is not defined")
        || message.contains(" is not a function")
        || message.contains(" is not a constructor")
        || message.contains("Cannot read properties of null or undefined")
        || message.contains("Cannot set properties of null or undefined")
}

/// Extracts the named global or callable from a missing-surface message.
fn missing_api_name(message: &str) -> Option<String> {
    for suffix in [
        " is not defined",
        " is not a constructor",
        " is not a function",
    ] {
        if let Some(index) = message.find(suffix) {
            let prefix = message[..index].trim_end();
            let start = prefix
                .char_indices()
                .rev()
                .find(|(_, ch)| !is_identifier_char(*ch))
                .map_or(0, |(index, ch)| index + ch.len_utf8());
            let token = &prefix[start..];
            if token.is_empty() || token == "Value" {
                return None;
            }
            return Some(token.to_owned());
        }
    }
    None
}

fn is_identifier_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$' | '.')
}

fn collect_missing_apis(files: &[FileResult]) -> Vec<MissingApi> {
    let mut by_name: BTreeMap<String, (usize, Vec<String>)> = BTreeMap::new();
    for file in files {
        for row in &file.subtests {
            if row.status != SubtestStatus::Unsupported {
                continue;
            }
            let Some(name) = missing_api_name(&row.message) else {
                continue;
            };
            let entry = by_name.entry(name).or_insert_with(|| (0, Vec::new()));
            entry.0 += 1;
            if !entry.1.iter().any(|existing| existing == &file.path) {
                entry.1.push(file.path.clone());
            }
        }
    }
    by_name
        .into_iter()
        .map(|(name, (occurrences, mut files))| {
            files.sort();
            MissingApi {
                name,
                occurrences,
                files,
            }
        })
        .collect()
}

fn vm_error_parts(error: &ae_js_vm::VmError) -> (String, String) {
    match error {
        ae_js_vm::VmError::Exception { name, message } => (name.clone(), message.clone()),
        ae_js_vm::VmError::Syntax(message) => ("SyntaxError".to_owned(), message.clone()),
        ae_js_vm::VmError::Compile(message) => ("CompileError".to_owned(), message.clone()),
        ae_js_vm::VmError::Resolution(message) => ("ResolutionError".to_owned(), message.clone()),
        ae_js_vm::VmError::Host(message) => ("HostError".to_owned(), message.clone()),
    }
}

/// Escapes `text` as a JavaScript string literal, including quotes and newlines.
#[must_use]
pub fn js_string_literal(text: &str) -> String {
    let mut literal = String::with_capacity(text.len() + 2);
    literal.push('"');
    for ch in text.chars() {
        match ch {
            '"' => literal.push_str("\\\""),
            '\\' => literal.push_str("\\\\"),
            '\n' => literal.push_str("\\n"),
            '\r' => literal.push_str("\\r"),
            '\t' => literal.push_str("\\t"),
            other if u32::from(other) < 0x20 => {
                let _ = write!(literal, "\\u{:04x}", u32::from(other));
            }
            other => literal.push(other),
        }
    }
    literal.push('"');
    literal
}

/// Renders the report as deterministic pretty JSON.
#[must_use]
pub fn report_json(report: &RunReport) -> String {
    let mut root = BTreeMap::new();
    root.insert("schema".to_owned(), json_u64(1));
    root.insert(
        "harness".to_owned(),
        JsonValue::String("aux-engine/wpt-dom-testharness".to_owned()),
    );
    root.insert("tests".to_owned(), JsonValue::String(report.tests.clone()));
    root.insert(
        "filter".to_owned(),
        report
            .filter
            .as_ref()
            .map_or(JsonValue::Null, |value| JsonValue::String(value.clone())),
    );
    root.insert(
        "limit".to_owned(),
        report.limit.map_or(JsonValue::Null, json_u64),
    );
    root.insert(
        "files".to_owned(),
        JsonValue::Array(report.files.iter().map(file_json).collect()),
    );
    root.insert(
        "missing_apis".to_owned(),
        JsonValue::Array(
            report
                .missing_apis
                .iter()
                .map(|api| {
                    let mut row = BTreeMap::new();
                    row.insert("name".to_owned(), JsonValue::String(api.name.clone()));
                    row.insert("occurrences".to_owned(), json_u64(api.occurrences));
                    row.insert(
                        "files".to_owned(),
                        JsonValue::Array(
                            api.files
                                .iter()
                                .map(|file| JsonValue::String(file.clone()))
                                .collect(),
                        ),
                    );
                    JsonValue::Object(row)
                })
                .collect(),
        ),
    );
    let totals = &report.totals;
    let mut totals_object = BTreeMap::new();
    totals_object.insert("files_selected".to_owned(), json_u64(totals.files_selected));
    totals_object.insert("files_executed".to_owned(), json_u64(totals.files_executed));
    totals_object.insert(
        "files_with_subtests".to_owned(),
        json_u64(totals.files_with_subtests),
    );
    totals_object.insert("subtests".to_owned(), json_u64(totals.subtests));
    totals_object.insert("pass".to_owned(), json_u64(totals.pass));
    totals_object.insert("fail".to_owned(), json_u64(totals.fail));
    totals_object.insert("error".to_owned(), json_u64(totals.error));
    totals_object.insert("unsupported".to_owned(), json_u64(totals.unsupported));
    totals_object.insert(
        "unresolved_unsupported".to_owned(),
        json_u64(totals.unresolved_unsupported),
    );
    totals_object.insert(
        "skipped_by_extension".to_owned(),
        json_u64(totals.skipped_by_extension),
    );
    root.insert("totals".to_owned(), JsonValue::Object(totals_object));
    format!("{}\n", to_json_string_pretty(&JsonValue::Object(root)))
}

fn file_json(file: &FileResult) -> JsonValue {
    let mut object = BTreeMap::new();
    object.insert("path".to_owned(), JsonValue::String(file.path.clone()));
    object.insert(
        "executed_scripts".to_owned(),
        json_u64(file.executed_scripts),
    );
    object.insert(
        "executed_externals".to_owned(),
        json_u64(file.executed_externals),
    );
    object.insert(
        "skipped_external".to_owned(),
        JsonValue::Array(
            file.skipped_externals()
                .into_iter()
                .map(JsonValue::String)
                .collect(),
        ),
    );
    object.insert(
        "externals".to_owned(),
        JsonValue::Array(
            file.externals
                .iter()
                .map(|include| {
                    let mut row = BTreeMap::new();
                    row.insert("url".to_owned(), JsonValue::String(include.url.clone()));
                    row.insert("ordinal".to_owned(), json_u64(include.ordinal));
                    row.insert(
                        "status".to_owned(),
                        JsonValue::String(include.status.as_str().to_owned()),
                    );
                    if let Some(path) = &include.path {
                        row.insert("path".to_owned(), JsonValue::String(path.clone()));
                    }
                    JsonValue::Object(row)
                })
                .collect(),
        ),
    );
    object.insert(
        "notes".to_owned(),
        JsonValue::Array(
            file.notes
                .iter()
                .map(|note| JsonValue::String(note.clone()))
                .collect(),
        ),
    );
    let mut counts = BTreeMap::new();
    for status in [
        SubtestStatus::Pass,
        SubtestStatus::Fail,
        SubtestStatus::Error,
        SubtestStatus::Unsupported,
    ] {
        counts.insert(status.as_str().to_owned(), json_u64(file.count(status)));
    }
    object.insert("counts".to_owned(), JsonValue::Object(counts));
    object.insert(
        "subtests".to_owned(),
        JsonValue::Array(
            file.subtests
                .iter()
                .map(|row| {
                    let mut row_object = BTreeMap::new();
                    row_object.insert("name".to_owned(), JsonValue::String(row.name.clone()));
                    row_object.insert(
                        "status".to_owned(),
                        JsonValue::String(row.status.as_str().to_owned()),
                    );
                    row_object.insert("message".to_owned(), JsonValue::String(row.message.clone()));
                    if !row.error_name.is_empty() {
                        row_object.insert(
                            "error_name".to_owned(),
                            JsonValue::String(row.error_name.clone()),
                        );
                    }
                    JsonValue::Object(row_object)
                })
                .collect(),
        ),
    );
    JsonValue::Object(object)
}

#[allow(clippy::cast_precision_loss)]
fn json_u64(value: usize) -> JsonValue {
    JsonValue::Number(value as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<!doctype html>
<title>fixture</title>
<script src="/resources/testharness.js"></script>
<div id="log"></div>
<script>
test(function () { assert_true(true); }, "inline");
</script>
<script type="module">import "./helper.js";</script>
<script type="text/template"><b>not javascript</b></script>
<SCRIPT type="text/javascript">
test(function () { assert_true(true); }, "upper case tag");
</SCRIPT>
"#;

    fn block_sources(extracted: &ExtractedScripts) -> Vec<&str> {
        extracted
            .blocks
            .iter()
            .map(|block| block.source.as_str())
            .collect()
    }

    #[test]
    fn extracts_inline_classic_scripts_and_records_skips() {
        let extracted = extract_html_scripts(PAGE);
        assert_eq!(extracted.blocks.len(), 2);
        assert_eq!(
            extracted.externals,
            vec![ExternalReference {
                ordinal: 1,
                url: "/resources/testharness.js".to_owned(),
            }]
        );
        assert_eq!(extracted.skipped_modules, 1);
        assert_eq!(extracted.skipped_types, 1);
        let sources = block_sources(&extracted);
        assert!(sources[0].contains("inline"));
        assert!(sources[1].contains("upper case tag"));
        // Ordinals count every `<script>` element; the module and template
        // scripts are not renumbered away.
        assert_eq!(extracted.blocks[0].ordinal, 2);
        assert_eq!(extracted.blocks[1].ordinal, 5);
        assert!(extracted.blocks[1].line > extracted.blocks[0].line);
    }

    #[test]
    fn empty_inline_scripts_are_not_blocks() {
        let extracted = extract_html_scripts("<script>\n\n</script><script src='x.js'></script>");
        assert_eq!(extracted.blocks, []);
        assert_eq!(
            extracted.externals,
            vec![ExternalReference {
                ordinal: 2,
                url: "x.js".to_owned(),
            }]
        );
    }

    #[test]
    fn external_src_keeps_its_original_case() {
        let extracted = extract_html_scripts("<script src=\"Support/Helper.js\"></script>");
        assert_eq!(
            extracted.externals,
            vec![ExternalReference {
                ordinal: 1,
                url: "Support/Helper.js".to_owned(),
            }]
        );
    }

    #[test]
    fn meta_script_directives_are_parsed_in_source_order() {
        let source = "// META: global=window, script=support/a.js\n\
                      // META: timeout=long\n\
                      /* META: script=support/b.js */\n\
                      // not metadata: script=support/c.js\n\
                      test(function () {}, \"body\");\n";
        let extracted = extract_test_source(Path::new("case.any.js"), source);
        let urls: Vec<&str> = extracted
            .externals
            .iter()
            .map(|include| include.url.as_str())
            .collect();
        assert_eq!(urls, vec!["support/a.js", "support/b.js"]);
        assert!(
            extracted
                .externals
                .iter()
                .all(|include| include.ordinal == 0)
        );
    }

    #[test]
    fn html_meta_comments_are_parsed_but_script_bodies_are_not() {
        let source = "<!doctype html>\n\
                      <!-- META: script=support/a.js -->\n\
                      <script>\n\
                      // META: script=support/inside.js\n\
                      </script>\n";
        let extracted = extract_html_scripts(source);
        let urls: Vec<&str> = extracted
            .externals
            .iter()
            .map(|include| include.url.as_str())
            .collect();
        assert_eq!(urls, vec!["support/a.js"]);
    }

    #[test]
    fn reads_quoted_and_bare_attributes() {
        assert_eq!(
            attribute_value(" src = \"/a.js\" id=log", "src"),
            Some("/a.js")
        );
        assert_eq!(attribute_value(" src='/b.js'", "src"), Some("/b.js"));
        assert_eq!(attribute_value(" type=module", "type"), Some("module"));
        assert_eq!(attribute_value(" data-src=\"y\"", "src"), None);
        assert_eq!(attribute_value(" id=log", "src"), None);
        assert_eq!(attribute_value(" src", "src"), Some(""));
        assert_eq!(attribute_value(" srcdoc=\"<p>\"", "src"), None);
    }

    #[test]
    fn any_js_is_one_block_and_html_is_scanned() {
        let any = extract_test_source(Path::new("nodes/case.any.js"), "test(function () {});");
        assert_eq!(any.blocks.len(), 1);
        assert_eq!(any.externals.len(), 0);
        let html = extract_test_source(Path::new("nodes/case.html"), PAGE);
        assert_eq!(html.blocks.len(), 2);
        assert_eq!(html.externals.len(), 1);
    }

    #[test]
    fn normalize_under_stays_inside_its_base() {
        let root = Path::new("/corpus");
        let cases: &[(&str, Option<&str>)] = &[
            ("/corpus/support/a.js", Some("/corpus/support/a.js")),
            (
                "/corpus/support/../support/a.js",
                Some("/corpus/support/a.js"),
            ),
            ("/corpus/../outside/a.js", None),
            ("/outside/a.js", None),
            ("/corpus", Some("/corpus")),
            ("/corpus/../../etc/passwd", None),
        ];
        for (path, expected) in cases {
            assert_eq!(
                normalize_under(root, Path::new(path)),
                expected.map(PathBuf::from),
                "path {path}"
            );
        }
    }

    #[test]
    fn normalize_under_allows_dotdot_inside_the_base() {
        assert_eq!(
            normalize_under(
                Path::new("/corpus"),
                Path::new("/corpus/nested/../support/a.js")
            ),
            Some(PathBuf::from("/corpus/support/a.js"))
        );
    }

    #[test]
    fn current_directory_corpus_root_bounds_relative_includes() {
        assert_eq!(
            normalize_under(Path::new("."), Path::new("./support/a.js")),
            Some(PathBuf::from("support/a.js"))
        );
        assert_eq!(
            normalize_under(Path::new("."), Path::new("../outside.js")),
            None
        );
        assert_eq!(
            normalize_under(Path::new("."), Path::new("/etc/passwd")),
            None
        );
    }

    #[test]
    fn include_urls_lose_query_strings_and_fragments() {
        assert_eq!(script_url_path(" a.js?cache=1 "), Some("a.js"));
        assert_eq!(script_url_path("a.js#frag"), Some("a.js"));
        assert_eq!(script_url_path("?only-query"), None);
        assert_eq!(script_url_path("   "), None);
    }

    #[test]
    fn remote_includes_are_recognised_by_scheme_or_host() {
        for url in [
            "https://example.com/a.js",
            "http://example.com/a.js",
            "data:text/javascript,0",
            "//cdn.example.com/a.js",
        ] {
            assert!(is_remote_reference(url), "{url}");
        }
        for url in ["/support/a.js", "support/a.js", "a.js", "../a.js"] {
            assert!(!is_remote_reference(url), "{url}");
        }
    }

    #[test]
    fn harness_resources_are_recognised_by_name() {
        assert!(is_harness_resource(Path::new(
            "/corpus/resources/testharness.js"
        )));
        assert!(is_harness_resource(Path::new(
            "/corpus/resources/testharnessreport.js"
        )));
        assert!(!is_harness_resource(Path::new(
            "/corpus/resources/helpers.js"
        )));
    }

    #[test]
    fn resolve_include_classifies_each_outcome_against_the_fixtures()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = fixtures_root()?;
        let nested = root.join("nested");
        let outcomes: Vec<ResolvedOutcome> = [
            "/support/helper.js",
            "/resources/testharness.js",
            "https://example.com/helper.js",
            "../../outside.js",
            "../support/helper.js",
            "support/missing.js",
        ]
        .iter()
        .map(|url| {
            resolve_include(
                &root,
                &nested,
                &ExternalReference {
                    ordinal: 1,
                    url: (*url).to_owned(),
                },
            )
        })
        .collect();
        assert!(matches!(outcomes[0], ResolvedOutcome::Loaded { .. }));
        assert!(matches!(outcomes[1], ResolvedOutcome::HarnessProvided));
        assert!(matches!(outcomes[2], ResolvedOutcome::Remote));
        assert!(matches!(outcomes[3], ResolvedOutcome::EscapedRoot));
        assert!(matches!(outcomes[4], ResolvedOutcome::Loaded { .. }));
        assert!(matches!(outcomes[5], ResolvedOutcome::Missing));
        let ResolvedOutcome::Loaded { relative, .. } = &outcomes[0] else {
            return Err("helper.js must resolve".into());
        };
        assert_eq!(relative, "support/helper.js");
        Ok(())
    }

    #[test]
    fn external_references_and_blocks_are_interleaved_by_ordinal() {
        let blocks = vec![
            ScriptBlock {
                ordinal: 2,
                line: 1,
                source: "inline".to_owned(),
            },
            ScriptBlock {
                ordinal: 5,
                line: 3,
                source: "later".to_owned(),
            },
        ];
        let includes = vec![
            ResolvedInclude {
                reference: ExternalReference {
                    ordinal: 0,
                    url: "meta.js".to_owned(),
                },
                outcome: ResolvedOutcome::HarnessProvided,
            },
            ResolvedInclude {
                reference: ExternalReference {
                    ordinal: 3,
                    url: "src.js".to_owned(),
                },
                outcome: ResolvedOutcome::Missing,
            },
        ];
        let plan = execution_plan(&blocks, &includes);
        let order: Vec<usize> = plan.iter().map(|step| step.ordinal()).collect();
        assert_eq!(order, vec![0, 2, 3, 5]);
    }

    fn fixtures_root() -> Result<PathBuf, Box<dyn std::error::Error>> {
        let root =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/wpt-dom-external");
        if !root.is_dir() {
            return Err(format!("missing fixture root {}", root.display()).into());
        }
        Ok(root)
    }

    #[test]
    fn document_markup_drops_harness_scripts_and_keeps_the_rest() {
        let markup = document_markup(PAGE);
        assert!(!markup.contains("testharness.js"));
        assert!(!markup.contains("assert_true(true)"));
        assert!(!markup.contains("<SCRIPT"));
        assert!(!markup.contains("type=\"text/javascript\""));
        assert!(markup.starts_with("<!doctype html>"));
        assert!(markup.contains("<title>fixture</title>"));
        assert!(markup.contains("<div id=\"log\"></div>"));
        // Module and non-JavaScript scripts are inert data and survive.
        assert!(markup.contains("type=\"module\""));
        assert!(markup.contains("type=\"text/template\""));
        assert!(markup.contains("<b>not javascript</b>"));
    }

    #[test]
    fn document_markup_preserves_attributes_comments_and_text() {
        let source = "<!DOCTYPE html><html lang=\"en\"><!-- before --><body class=\"main\">\
                      <div id=\"parentEl\" data-role=\"host\">text</div></body></html>";
        let markup = document_markup(source);
        assert_eq!(markup, source);
    }

    #[test]
    fn parses_prelude_rows_and_upgrades_missing_surface_to_unsupported()
    -> Result<(), Box<dyn std::error::Error>> {
        let json = r#"[
            {"name": "passes", "status": "PASS", "message": "", "error_name": ""},
            {"name": "asserts", "status": "FAIL", "message": "assert_equals: expected 1 but got 2", "error_name": "AssertionError"},
            {"name": "missing global", "status": "FAIL", "message": "ReferenceError: Element is not defined", "error_name": "ReferenceError"},
            {"name": "missing method", "status": "FAIL", "message": "TypeError: Value is not a function", "error_name": "TypeError"},
            {"name": "missing member", "status": "FAIL", "message": "TypeError: Cannot read properties of null or undefined", "error_name": "TypeError"},
            {"name": "optional", "status": "UNSUPPORTED", "message": "assert_implements_optional: optional feature is not implemented", "error_name": "OptionalFeatureUnsupportedError"}
        ]"#;
        let rows = parse_results(json)?;
        assert_eq!(rows[0].status, SubtestStatus::Pass);
        assert_eq!(rows[1].status, SubtestStatus::Fail);
        assert_eq!(rows[2].status, SubtestStatus::Unsupported);
        assert_eq!(rows[3].status, SubtestStatus::Unsupported);
        assert_eq!(rows[4].status, SubtestStatus::Unsupported);
        assert_eq!(rows[5].status, SubtestStatus::Unsupported);
        assert_eq!(rows[2].error_name, "ReferenceError");
        Ok(())
    }

    #[test]
    fn rejects_malformed_harness_results() {
        assert!(parse_results("{}").is_err());
        assert!(parse_results("[1]").is_err());
        assert!(parse_results(r#"[{"name": "x", "status": "PENDING"}]"#).is_err());
        assert!(parse_results("not json").is_err());
    }

    #[test]
    fn names_the_missing_global_from_a_reference_error() {
        assert_eq!(
            missing_api_name("ReferenceError: DocumentFragment is not defined"),
            Some("DocumentFragment".to_owned())
        );
        assert_eq!(
            missing_api_name("Text is not defined"),
            Some("Text".to_owned())
        );
        assert_eq!(
            missing_api_name("window.DOMParser is not a constructor"),
            Some("window.DOMParser".to_owned())
        );
        // The VM reports a callee-less message for a missing method; there is no
        // name to attribute, and the row stays visible but unnamed.
        assert_eq!(missing_api_name("Value is not a function"), None);
        assert_eq!(
            missing_api_name("Cannot read properties of null or undefined"),
            None
        );
        assert_eq!(
            missing_api_name("assert_equals: expected 1 but got 2"),
            None
        );
    }

    #[test]
    fn aggregates_missing_apis_by_name_and_file() {
        let files = vec![
            FileResult {
                path: "a.html".to_owned(),
                executed_scripts: 1,
                executed_externals: 0,
                externals: Vec::new(),
                notes: Vec::new(),
                subtests: vec![
                    subtest(
                        "x",
                        SubtestStatus::Unsupported,
                        "ReferenceError: Text is not defined",
                    ),
                    subtest(
                        "y",
                        SubtestStatus::Unsupported,
                        "TypeError: Value is not a function",
                    ),
                ],
            },
            FileResult {
                path: "b.html".to_owned(),
                executed_scripts: 1,
                executed_externals: 0,
                externals: Vec::new(),
                notes: Vec::new(),
                subtests: vec![
                    subtest(
                        "z",
                        SubtestStatus::Unsupported,
                        "ReferenceError: Text is not defined",
                    ),
                    subtest(
                        "w",
                        SubtestStatus::Fail,
                        "ReferenceError: Element is not defined",
                    ),
                ],
            },
        ];
        let apis = collect_missing_apis(&files);
        assert_eq!(apis.len(), 1);
        assert_eq!(apis[0].name, "Text");
        assert_eq!(apis[0].occurrences, 2);
        assert_eq!(
            apis[0].files,
            vec!["a.html".to_owned(), "b.html".to_owned()]
        );
    }

    fn subtest(name: &str, status: SubtestStatus, message: &str) -> SubtestResult {
        SubtestResult {
            name: name.to_owned(),
            status,
            message: message.to_owned(),
            error_name: String::new(),
        }
    }

    #[test]
    fn json_string_literal_escapes_javascript_hazards() {
        assert_eq!(js_string_literal("plain"), "\"plain\"");
        assert_eq!(js_string_literal("a\"b"), "\"a\\\"b\"");
        assert_eq!(js_string_literal("a\\b"), "\"a\\\\b\"");
        assert_eq!(js_string_literal("a\nb\tc\rd"), "\"a\\nb\\tc\\rd\"");
        assert_eq!(js_string_literal("\u{1}"), "\"\\u0001\"");
        assert_eq!(js_string_literal("資料"), "\"資料\"");
    }

    #[test]
    fn report_json_is_deterministic_and_complete() {
        let report = RunReport {
            tests: "corpus".to_owned(),
            filter: Some("nodes".to_owned()),
            limit: Some(2),
            files: vec![FileResult {
                path: "a.html".to_owned(),
                executed_scripts: 1,
                executed_externals: 1,
                externals: vec![
                    ExternalScript {
                        url: "/resources/testharness.js".to_owned(),
                        ordinal: 1,
                        status: ExternalStatus::HarnessProvided,
                        path: None,
                    },
                    ExternalScript {
                        url: "support/helper.js".to_owned(),
                        ordinal: 2,
                        status: ExternalStatus::Loaded,
                        path: Some("support/helper.js".to_owned()),
                    },
                ],
                notes: vec!["no-inline-scripts".to_owned()],
                subtests: vec![
                    subtest("passes", SubtestStatus::Pass, ""),
                    subtest("fails", SubtestStatus::Fail, "assert_equals"),
                ],
            }],
            missing_apis: vec![MissingApi {
                name: "Text".to_owned(),
                occurrences: 1,
                files: vec!["a.html".to_owned()],
            }],
            totals: Totals {
                files_selected: 1,
                files_executed: 1,
                files_with_subtests: 1,
                subtests: 2,
                pass: 1,
                fail: 1,
                error: 0,
                unsupported: 0,
                unresolved_unsupported: 0,
                skipped_by_extension: 3,
            },
        };
        let first = report_json(&report);
        let second = report_json(&report);
        assert_eq!(first, second);
        assert!(first.ends_with("}\n"));
        for needle in [
            "\"schema\": 1",
            "\"subtests\": 2",
            "\"pass\": 1",
            "\"fail\": 1",
            "\"unsupported\": 0",
            "\"unresolved_unsupported\": 0",
            "\"skipped_by_extension\": 3",
            "\"path\": \"a.html\"",
            "\"executed_externals\": 1",
            "\"skipped_external\": []",
            "\"externals\"",
            "\"status\": \"HARNESS\"",
            "\"status\": \"LOADED\"",
            "\"path\": \"support/helper.js\"",
            "\"counts\"",
            "\"missing_apis\"",
            "\"Text\"",
        ] {
            assert!(first.contains(needle), "missing {needle} in\n{first}");
        }
    }

    #[test]
    fn external_scripts_load_from_the_corpus() -> Result<(), Box<dyn std::error::Error>> {
        let report = run(&RunOptions {
            tests: fixtures_root()?,
            filter: None,
            limit: None,
        })?;
        let totals = &report.totals;
        assert_eq!(totals.files_selected, 7, "fixture files");
        assert_eq!(totals.files_executed, 7, "files with any script executed");
        assert_eq!(totals.skipped_by_extension, 4, "helper .js files");
        assert_eq!(totals.subtests, 7);
        assert_eq!(totals.pass, 7);
        assert_eq!(totals.fail, 0);
        assert_eq!(totals.error, 0);
        assert_eq!(totals.unsupported, 0);

        // Harness includes are satisfied by the prelude, not read from disk.
        let root_absolute = file(&report, "root-absolute-src.html")?;
        assert_eq!(root_absolute.executed_scripts, 1);
        assert_eq!(root_absolute.executed_externals, 1);
        assert_eq!(root_absolute.harness_externals().len(), 2);
        assert_eq!(root_absolute.externals.len(), 3);
        assert_eq!(root_absolute.externals[2].status, ExternalStatus::Loaded);
        assert_eq!(
            root_absolute.externals[2].path.as_deref(),
            Some("support/helper.js")
        );
        assert_eq!(root_absolute.skipped_externals(), Vec::<String>::new());

        // A body carried entirely by an external script still runs.
        let external_body = file(&report, "external-test-body.html")?;
        assert_eq!(external_body.executed_scripts, 0);
        assert_eq!(external_body.executed_externals, 2);
        assert!(
            external_body
                .notes
                .iter()
                .any(|note| note == "only-external-scripts")
        );

        // Relative, dot-dot, and META includes all resolve.
        let nested = file(&report, "nested/deep-src.html")?;
        let loaded: Vec<&str> = nested
            .externals
            .iter()
            .filter_map(|include| include.path.as_deref())
            .collect();
        assert_eq!(
            loaded,
            vec!["nested/dir/deep-helper.js", "support/helper.js"]
        );

        let meta_comment = file(&report, "nested/meta-comment.html")?;
        assert_eq!(
            meta_comment
                .externals
                .iter()
                .find(|include| include.url == "dir/deep-helper.js")
                .and_then(|include| include.path.as_deref()),
            Some("nested/dir/deep-helper.js")
        );

        let meta_any = file(&report, "meta-script.any.js")?;
        assert_eq!(meta_any.executed_scripts, 1);
        assert_eq!(meta_any.executed_externals, 1);
        Ok(())
    }

    #[test]
    fn external_script_guard_refuses_escapes_and_remote_includes()
    -> Result<(), Box<dyn std::error::Error>> {
        let report = run(&RunOptions {
            tests: fixtures_root()?,
            filter: None,
            limit: None,
        })?;

        // Refused includes are recorded with their reason and never executed.
        let guarded = file(&report, "guard-blocked.html")?;
        let statuses: Vec<ExternalStatus> = guarded
            .externals
            .iter()
            .map(|include| include.status)
            .collect();
        assert_eq!(
            statuses,
            vec![
                ExternalStatus::HarnessProvided,
                ExternalStatus::Remote,
                ExternalStatus::EscapedRoot,
                ExternalStatus::Missing,
            ]
        );
        assert_eq!(guarded.executed_externals, 0);
        assert_eq!(
            guarded.skipped_externals(),
            vec![
                "https://example.com/remote.js".to_owned(),
                "../../outside-corpus.js".to_owned(),
                "support/missing.js".to_owned(),
            ]
        );
        for note in [
            "external-remote: https://example.com/remote.js",
            "external-escaped-root: ../../outside-corpus.js",
            "external-missing: support/missing.js",
        ] {
            assert!(
                guarded.notes.iter().any(|existing| existing == note),
                "missing note {note}: {:?}",
                guarded.notes
            );
        }
        assert_eq!(guarded.count(SubtestStatus::Pass), 1);

        // A run repeats byte-for-byte.
        let repeat = run(&RunOptions {
            tests: fixtures_root()?,
            filter: None,
            limit: None,
        })?;
        assert_eq!(report_json(&report), report_json(&repeat));

        // A relative --tests path canonicalises to the same corpus root and the
        // same document-order plan.
        let relative = run(&RunOptions {
            tests: PathBuf::from("tests/fixtures/wpt-dom-external"),
            filter: None,
            limit: None,
        })?;
        assert_eq!(relative.files, report.files);
        assert_eq!(relative.totals, report.totals);
        Ok(())
    }

    fn file<'a>(report: &'a RunReport, path: &str) -> Result<&'a FileResult, String> {
        report
            .files
            .iter()
            .find(|file| file.path == path)
            .ok_or_else(|| format!("report is missing {path}"))
    }

    fn empty_file_result() -> FileResult {
        FileResult {
            path: "a.html".to_owned(),
            executed_scripts: 0,
            executed_externals: 0,
            externals: Vec::new(),
            notes: Vec::new(),
            subtests: Vec::new(),
        }
    }

    #[test]
    fn files_without_inline_scripts_report_why() {
        let extracted = ExtractedScripts::default();

        let mut none = empty_file_result();
        record_extraction(&mut none, &extracted, &[]);
        assert_eq!(none.notes, vec!["no-inline-scripts"]);

        let refused_includes = [ResolvedInclude {
            reference: ExternalReference {
                ordinal: 1,
                url: "missing.js".to_owned(),
            },
            outcome: ResolvedOutcome::Missing,
        }];
        let mut refused = empty_file_result();
        record_extraction(&mut refused, &extracted, &refused_includes);
        assert_eq!(
            refused.notes,
            vec!["external-missing: missing.js", "external-scripts-skipped"]
        );
        assert_eq!(refused.skipped_externals(), vec!["missing.js".to_owned()]);
    }

    #[test]
    fn prelude_exposes_the_documented_surface() {
        for symbol in [
            "function test(",
            "function promise_test(",
            "function async_test(",
            "function setup(",
            "function done(",
            "function assert_true(",
            "function assert_false(",
            "function assert_equals(",
            "function assert_not_equals(",
            "function assert_array_equals(",
            "function assert_throws_js(",
            "function assert_throws_dom(",
            "function assert_unreached(",
            "function assert_own_property(",
            "function assert_inherits(",
            "function assert_idl_attribute(",
            "function assert_readonly(",
            "function assert_exists(",
            "function assert_implements(",
            "function assert_implements_optional(",
            "function format_value(",
            "window.__wpt = state",
            "state.singleError",
            "state.finish",
            "window.test = test",
            "window.assert_equals = assert_equals",
            "window.assert_throws_dom = assert_throws_dom",
        ] {
            assert!(
                HARNESS_PRELUDE.contains(symbol),
                "prelude is missing {symbol}"
            );
        }
    }
}
