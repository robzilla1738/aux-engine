//! First WPT execution harness for DOM tests over the JavaScript DOM bridge.
//!
//! Spec: WHATWG DOM §4 (nodes, attributes, selectors) and WHATWG HTML §7.3
//! (`Window.document`), exercised through [`ae_runtime::WindowProxy`]. Subtest
//! reporting follows the `web-platform-tests` `testharness.js` contract for the
//! synchronous surface, `promise_test`, and `async_test` with a deterministic
//! zero-delay step queue.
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
//! * `FAIL` — an assertion failed, a `promise_test` rejected, an `async_test`
//!   step threw, or a test body returned the wrong shape.
//! * `ERROR` — the harness itself could not run the subtest: an exception escaped
//!   a script block with no active test, the prelude could not be evaluated, the
//!   results were unreadable, or a queued step ran after its test settled.
//! * `UNSUPPORTED` — the subtest could not execute because the bridge lacks an
//!   API (`ReferenceError`/`TypeError` naming a missing global or callable), or
//!   the test declared an optional feature unsupported.
//!
//! `async_test` runs on a deterministic queue and clock: zero-delay
//! `step_timeout` steps are microtasks, drained by `__wpt.pump()` after every
//! script block and before `finish()`, so ordering never depends on wall-clock
//! time. Positive delays go through the realm's `setTimeout` queue
//! (WHATWG HTML §8.6), which this harness pumps by advancing a virtual clock to
//! the earliest pending deadline; nothing sleeps, and timers fire in
//! `(deadline, id)` order exactly as the VM's deterministic queue defines. An
//! async test that is still pending when both queues drain is `FAIL`, never
//! `PASS`; a queued step whose test already settled becomes a visible harness
//! `ERROR` row rather than being dropped. A `promise_test` that never settles is
//! `FAIL`. An uncaught exception from a timer callback is a harness `ERROR` row,
//! matching the policy for an exception that escapes a script block. Nothing is
//! skipped silently: a file with no inline script still gets a file row with
//! `executed_scripts: 0` and a note.
//!
//! `requestAnimationFrame` runs on the runtime's virtual clock: after every
//! script block, and again around the async step queue, the harness pumps one
//! rendering opportunity so callbacks get a deterministic `DOMHighResTimeStamp`
//! and a test awaiting a frame settles. Frames run before the async step queue,
//! matching update the rendering's place ahead of timer tasks.
//!
//! `test_driver` (WPT `resources/testdriver.js`) is installed as a thin delegate
//! to `window.test_driver_internal`, the same contract a WPT vendor build uses.
//! The prelude installs only the hooks the DOM bridge can perform: `click` is an
//! element-targeted `click` event dispatch (no pointer input or activation), and
//! `get_computed_label`/`get_computed_role` compute HTML-AAM/AccName semantics
//! over the live document tree. `send_keys` stays absent because the bridge has
//! no focused key input; a call is `UNSUPPORTED` and names
//! `test_driver_internal.<method>` in
//! `missing_apis`. The delegate resolves the hook on every call, so a test or an
//! embedder that installs `window.test_driver_internal` is honored.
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
//!
//! # Ratchet evidence
//!
//! Every report carries [`DirectoryCounts`] for each directory of the test tree
//! (the file's parent path relative to `--tests`, `.` for root files), so the
//! evidence shows where passes, failures, errors, and unsupported rows live
//! rather than only run-wide totals. [`baseline_json`] serialises those counts as
//! a deterministic baseline document; [`parse_baseline`] and [`compare_ratchet`]
//! turn a committed baseline into a merge gate that blocks any per-directory
//! `PASS` drop, directory disappearance, file loss, or subtest-denominator shrink.
//!
//! Spec: `SPEC.md` §1 (North-Star Targets, "WPT per directory": any regression
//! blocks merge) and §29 rule 5 (ratchet-only CI).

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

/// Harness identity written into every report and baseline document.
pub const HARNESS_NAME: &str = "aux-engine/wpt-dom-testharness";

/// Version of the per-directory counts and ratchet baseline schema.
pub const RATCHET_SCHEMA: usize = 1;

/// Per-script bytecode budget. Generous for any `dom/nodes` test, small enough
/// that a runaway loop becomes a deterministic host-error row instead of a hang.
pub const INSTRUCTION_FUEL: u64 = 50_000_000;

/// Multiplier applied once when a file exhausts [`INSTRUCTION_FUEL`].
///
/// One cheap retry only: a file this corpus has that needs more than ~400M
/// instructions takes an hour at that budget, so the deeper cases stay `ERROR`
/// (with the fuel message naming the cause) and are reached with `--fuel` when
/// they are being worked on.
pub const FUEL_ESCALATION: u64 = 2;

/// Ceiling for the escalated budget.
pub const MAX_INSTRUCTION_FUEL: u64 = 200_000_000;

/// Heap shape for one corpus document.
///
/// The default 8 MiB nursery is sized for a page, not for generated test data:
/// `html/dom/reflection-original.html` loads ~10 generated element tables in one
/// document and fails a scavenge with `OutOfMemory` at the default. The
/// reservation stays the 32 GiB default, so nothing is committed up front.
#[must_use]
pub fn gc_config() -> GcConfig {
    GcConfig {
        nursery_semi_space_bytes: 128 * 1024 * 1024,
        ..GcConfig::default()
    }
}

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

/// Subtest status counts for one directory of the test tree.
///
/// The directory is the file's parent path relative to `--tests`, with `.` for
/// files at the root, so the key stays stable whether a run selects one file or
/// the whole tree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DirectoryCounts {
    /// Files selected in this directory.
    pub files: usize,
    /// Subtest rows across those files.
    pub subtests: usize,
    /// `PASS` rows.
    pub pass: usize,
    /// `FAIL` rows.
    pub fail: usize,
    /// `ERROR` rows.
    pub error: usize,
    /// `UNSUPPORTED` rows.
    pub unsupported: usize,
}

impl DirectoryCounts {
    /// `true` when the four status totals add up to [`Self::subtests`].
    #[must_use]
    pub const fn is_consistent(self) -> bool {
        self.pass + self.fail + self.error + self.unsupported == self.subtests
    }
}

/// Aggregates per-file rows into per-directory status counts.
///
/// Directories are sorted, so iteration and JSON output are deterministic.
#[must_use]
pub fn directory_counts(files: &[FileResult]) -> BTreeMap<String, DirectoryCounts> {
    let mut directories: BTreeMap<String, DirectoryCounts> = BTreeMap::new();
    for file in files {
        let counts = directories
            .entry(directory_of(&file.path).to_owned())
            .or_default();
        counts.files += 1;
        counts.subtests += file.subtests.len();
        counts.pass += file.count(SubtestStatus::Pass);
        counts.fail += file.count(SubtestStatus::Fail);
        counts.error += file.count(SubtestStatus::Error);
        counts.unsupported += file.count(SubtestStatus::Unsupported);
    }
    directories
}

/// Returns the directory part of a `/`-separated test label, or `.` at the root.
fn directory_of(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some((directory, _)) if !directory.is_empty() => directory,
        _ => ".",
    }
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
    /// Per-directory status counts, sorted by directory.
    pub directories: BTreeMap<String, DirectoryCounts>,
    /// Missing bridge surface, sorted by name.
    pub missing_apis: Vec<MissingApi>,
    /// Totals.
    pub totals: Totals,
}

/// Options for [`run`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunOptions {
    /// Directory or single file to execute.
    pub tests: PathBuf,
    /// Optional WPT corpus root used to resolve `/`-leading helper scripts and
    /// stylesheets when `tests` selects a subdirectory such as `css/css-color`.
    pub corpus_root: Option<PathBuf>,
    /// Only run paths containing this substring.
    pub filter: Option<String>,
    /// Maximum number of files to execute after filtering.
    pub limit: Option<usize>,
    /// Only collect candidate files directly inside `tests` (do not recurse).
    pub top_level_only: bool,
    /// Only run `.any.js` files and HTML files that include `testharness.js`
    /// (skipping reftests, reference files, and manual/visual/crash HTML files).
    pub testharness_only: bool,
    /// Per-script instruction budget; [`INSTRUCTION_FUEL`] when `None`, and the
    /// starting point for the one-shot escalation on exhaustion.
    pub fuel: Option<u64>,
}

/// Loader or usage failure. Conformance outcomes never produce an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WptDomError {
    /// The tests path could not be read.
    Io(String),
    /// The caller supplied an unusable path.
    Usage(String),
    /// A ratchet baseline document is malformed or incompatible.
    Baseline(String),
}

impl std::fmt::Display for WptDomError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) => write!(formatter, "WPT DOM I/O error: {message}"),
            Self::Usage(message) => write!(formatter, "WPT DOM usage error: {message}"),
            Self::Baseline(message) => write!(formatter, "WPT DOM baseline error: {message}"),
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
/// `.any.js` and `.window.js` files are one script block plus their
/// `// META: script=` includes.
/// `.html` files contribute inline `<script>` blocks without `src` and their
/// external includes; module scripts and non-JavaScript `type` values are
/// recorded as skipped instead of being executed as classic scripts.
#[must_use]
pub fn extract_test_source(path: &Path, source: &str) -> ExtractedScripts {
    if is_single_script_test(path) {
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

fn is_single_script_test(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            let name = name.to_ascii_lowercase();
            // `.window.js` is the window-only variant of the same WPT shape:
            // the file is one testharness script served inside a generated
            // document (WPT "multi-global tests"); this runner executes the
            // window scope, which is the only scope a `.window.js` test has.
            name.ends_with(".any.js") || name.ends_with(".window.js")
        })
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

/// Returns the test file's markup with every harness-owned script body emptied
/// while keeping the `<script>` elements in place so DOM child indices match
/// HTML parsing (e.g. `document.body.childNodes` in range tests).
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
        markup.push_str(&source[cursor..element.content_start]);
        cursor = element.content_end;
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
    let requested = base.join(target.trim_start_matches('/'));
    // Current WPT checkouts ship the parser implementation as
    // `resources/webidl2/lib/webidl2.js`, while many tests still include the
    // historical `/resources/WebIDLParser.js` compatibility path (see
    // [`corpus_server_rewrite`]).
    let mapped = if target.starts_with('/') {
        corpus_server_rewrite(target).map_or(requested, |rewritten| {
            root.join(rewritten.trim_start_matches('/'))
        })
    } else {
        requested
    };
    let Some(path) = normalize_under(root, &mapped) else {
        return ResolvedOutcome::EscapedRoot;
    };
    if is_harness_resource(&path) {
        return ResolvedOutcome::HarnessProvided;
    }
    match fs::read_to_string(&path) {
        Ok(source) => ResolvedOutcome::Loaded {
            relative: relative_label(root, &path),
            source: substitute_origin(&path, source),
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

/// The corpus file that marks a WPT server root, next to the harness resources.
const HARNESS_ANCHOR: &str = "resources/testharness.js";

/// WPT harness files that [`HARNESS_PRELUDE`] stands in for.
fn is_harness_resource(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|name| name.to_str()),
        Some("testharness.js" | "testharnessreport.js" | "testdriver.js" | "testdriver-vendor.js")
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
///
/// Without an explicit `--corpus-root`, the WPT server root is inferred: the nearest
/// directory at or above the suite that ships `resources/testharness.js`. WPT treats
/// `src="/css/support/…"` as root-relative, so bounding them at the suite directory
/// itself would resolve `/css/support/parsing-testcommon.js` (and every other shared
/// support script) as missing. A suite outside any checkout keeps the old bounding.
fn corpus_root(tests: &Path) -> PathBuf {
    let suite = if tests.is_file() {
        tests
            .parent()
            .map_or_else(|| tests.to_path_buf(), Path::to_path_buf)
    } else {
        tests.to_path_buf()
    };
    let mut candidate = Some(suite.as_path());
    while let Some(directory) = candidate {
        if directory.join(HARNESS_ANCHOR).is_file() {
            return directory.to_path_buf();
        }
        candidate = directory.parent();
    }
    suite
}

fn resolve_corpus_root(tests: &Path, explicit: Option<&Path>) -> Result<PathBuf, WptDomError> {
    let Some(explicit) = explicit else {
        return Ok(corpus_root(tests));
    };
    let root = fs::canonicalize(explicit).unwrap_or_else(|_| explicit.to_path_buf());
    if !root.is_dir() {
        return Err(WptDomError::Usage(format!(
            "--corpus-root {} is not a directory",
            root.display()
        )));
    }
    if normalize_under(&root, tests).is_none() {
        return Err(WptDomError::Usage(format!(
            "--tests {} is outside --corpus-root {}",
            tests.display(),
            root.display()
        )));
    }
    Ok(root)
}

/// Whether `path` is a runnable `testharness.js` test file (`.any.js`,
/// `.window.js`, or an HTML document that includes `testharness.js`).
fn is_testharness_candidate(path: &Path) -> bool {
    if is_single_script_test(path) {
        return true;
    }
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    let source = String::from_utf8_lossy(&bytes);
    extract_html_scripts(&source)
        .externals
        .iter()
        .filter_map(|reference| script_url_path(&reference.url))
        .any(|url_path| {
            Path::new(url_path)
                .file_name()
                .and_then(|name| name.to_str())
                == Some("testharness.js")
        })
}

/// Options for [`run_wptserve`].
#[derive(Debug, Clone)]
pub struct WptServeRunOptions {
    /// Full live `wptserve` test URL (HTTP, HTTPS, or HTTP/2).
    pub url: String,
    /// Local `wptserve` endpoints and trusted test CA certificate path.
    pub server: crate::wpt_server::WptServeConfig,
    /// Optional WPT corpus root used for local layout assets (not test fetches).
    pub corpus_root: Option<PathBuf>,
    /// Per-script instruction budget; [`INSTRUCTION_FUEL`] when `None`.
    pub fuel: Option<u64>,
}

/// Executes a single WPT test URL against a live local `wptserve` instance.
///
/// Fetches the test document, external classic `<script>` dependencies, and all
/// runtime `fetch()` calls through [`crate::wpt_server::WptServeClient`] over
/// real HTTP/1.1, HTTPS (CA-verified), and HTTP/2, with per-test cookie storage
/// and nonce-scoped `test_driver` cookie commands.
///
/// # Errors
/// Returns [`WptDomError::Usage`] when `options.url` is invalid or the TLS CA
/// configuration cannot be loaded.
#[allow(clippy::too_many_lines)]
pub fn run_wptserve(options: &WptServeRunOptions) -> Result<RunReport, WptDomError> {
    let parsed_url = ae_url::Url::parse(&options.url)
        .map_err(|err| WptDomError::Usage(format!("invalid --wptserve-url: {err}")))?;
    let label = format!("{}{}", parsed_url.pathname(), parsed_url.search());
    let fuel = options.fuel.unwrap_or(INSTRUCTION_FUEL);
    let mut client = crate::wpt_server::WptServeClient::new(options.server.clone())
        .map_err(WptDomError::Usage)?;
    let mut result = FileResult {
        path: label.clone(),
        executed_scripts: 0,
        executed_externals: 0,
        externals: Vec::new(),
        notes: Vec::new(),
        subtests: Vec::new(),
    };

    let doc_req = crate::wpt_server::WptRequest {
        url: options.url.clone(),
        method: "GET".to_owned(),
        headers: Vec::new(),
        body: Vec::new(),
        include_credentials: true,
        is_top_level_navigation: true,
        document_origin: Some(options.url.clone()),
        follow_redirects: true,
    };
    let doc_resp = match client.fetch(&doc_req) {
        Ok(resp) => resp,
        Err(err) => {
            result.notes.push("wptserve-fetch-error".to_owned());
            result.subtests.push(harness_row(
                "<file>",
                SubtestStatus::Error,
                format!("wptserve fetch {}: {err}", options.url),
            ));
            return Ok(single_file_report(options.url.clone(), result));
        }
    };
    if !(200..300).contains(&doc_resp.status) {
        result
            .notes
            .push(format!("wptserve-status: {}", doc_resp.status));
        result.subtests.push(harness_row(
            "<file>",
            SubtestStatus::Error,
            format!(
                "wptserve {} returned HTTP {}",
                doc_resp.url, doc_resp.status
            ),
        ));
        return Ok(single_file_report(options.url.clone(), result));
    }
    let source = match String::from_utf8(doc_resp.body) {
        Ok(text) => text,
        Err(err) => {
            result.notes.push("invalid-utf8".to_owned());
            String::from_utf8_lossy(err.as_bytes()).into_owned()
        }
    };
    let final_url = ae_url::Url::parse(&doc_resp.url).unwrap_or(parsed_url);
    let doc_path = final_url.pathname();
    let doc_origin = final_url.origin();
    let extracted = extract_test_source(Path::new(&doc_path), &source);
    let includes = resolve_wptserve_includes(&mut client, &final_url, &extracted.externals);
    record_extraction(&mut result, &extracted, &includes);
    if extracted.blocks.is_empty() && !includes.iter().any(ResolvedInclude::is_loaded) {
        return Ok(single_file_report(options.url.clone(), result));
    }

    let Ok(mut window) = WindowProxy::with_config(gc_config()) else {
        result.subtests.push(harness_row(
            "<realm>",
            SubtestStatus::Error,
            "the JavaScript realm could not be created".to_owned(),
        ));
        return Ok(single_file_report(options.url.clone(), result));
    };
    window.set_instruction_fuel(fuel);
    let dom_install = match &options.corpus_root {
        Some(root) => {
            let view = std::rc::Rc::new(ae_runtime::dom::FileDocumentView::new(
                Some(root.clone()),
                Some(root.clone()),
            ));
            window.install_dom_with_view(view)
        }
        None => window.install_dom(),
    };
    if let Err(error) = dom_install {
        result.subtests.push(harness_row(
            "<realm>",
            SubtestStatus::Error,
            format!("the DOM bridge could not be installed: {error}"),
        ));
        return Ok(single_file_report(options.url.clone(), result));
    }
    if let Err(error) = window
        .set_url_base(&final_url.href())
        .map_err(|error| error.to_string())
        .and_then(|()| install_storage(&mut window, &final_url.href()))
    {
        result.subtests.push(harness_row(
            "<realm>",
            SubtestStatus::Error,
            format!("failed to set document URL base: {error}"),
        ));
        return Ok(single_file_report(options.url.clone(), result));
    }

    let td_prefix = format!("http://test-driver.invalid/{}/", next_test_driver_nonce());
    let shared_client = std::rc::Rc::new(std::cell::RefCell::new(client));
    let client_for_fetch = std::rc::Rc::clone(&shared_client);
    let td_prefix_for_fetch = td_prefix.clone();
    let doc_url_for_fetch = final_url.href();
    window.set_fetch_handler(move |request| {
        let mut client = client_for_fetch.borrow_mut();
        if let Some(op) = request.url.strip_prefix(&td_prefix_for_fetch) {
            return Ok(handle_test_driver_request(
                &mut client,
                &doc_url_for_fetch,
                op,
            ));
        }
        let req_origin = ae_url::Url::parse(&request.url).ok().map(|u| u.origin());
        let include_credentials = match request.credentials.as_str() {
            "include" => true,
            "omit" => false,
            _ => req_origin.as_ref() == Some(&doc_origin),
        };
        let wpt_req = crate::wpt_server::WptRequest {
            url: request.url.clone(),
            method: request.method.clone(),
            headers: request.headers.clone(),
            body: request.body.clone(),
            include_credentials,
            is_top_level_navigation: false,
            document_origin: Some(doc_url_for_fetch.clone()),
            follow_redirects: false,
        };
        let resp = client.fetch(&wpt_req)?;
        Ok(ae_runtime::HostFetchResponse {
            url: resp.url,
            status: resp.status,
            status_text: resp.status_text,
            headers: resp.headers,
            body: resp.body,
            redirected: resp.redirected,
        })
    });

    if !is_single_script_test(Path::new(&doc_path)) {
        load_document(&mut window, &source, &mut result);
    }
    let uses_testharness = is_single_script_test(Path::new(&doc_path))
        || includes
            .iter()
            .any(|inc| inc.status() == ExternalStatus::HarnessProvided);
    if !install_harness(&mut window, &mut result, &label, uses_testharness) {
        return Ok(single_file_report(options.url.clone(), result));
    }
    let td_setup = format!(
        "(function(){{var f=window.fetch.bind(window);var base={};\
        var call=function(op){{return f(base+op,{{credentials:'omit'}}).then(function(r){{\
        if(!r.ok)throw new Error('test_driver '+op+' HTTP '+r.status);return r.text();}});}};\
        window.test_driver_internal=Object.assign(window.test_driver_internal||{{}},{{\
        delete_all_cookies:function(){{return call('delete_all_cookies').then(function(){{}});}},\
        get_all_cookies:function(){{return call('get_all_cookies').then(JSON.parse);}},\
        get_named_cookie:function(n){{return call('get_named_cookie?name='+encodeURIComponent(String(n))).then(JSON.parse);}},\
        set_test_context:function(){{return Promise.resolve();}}\
        }});}})();",
        js_string_literal(&td_prefix)
    );
    if let Err(error) = evaluate(&mut window, &td_setup) {
        result.subtests.push(harness_row(
            "<test_driver>",
            SubtestStatus::Error,
            format!("failed to install test_driver hooks: {error}"),
        ));
    }

    let mut harness_rows = Vec::new();
    let frame_root = options
        .corpus_root
        .clone()
        .unwrap_or_else(|| PathBuf::from("/nonexistent-wpt-root"));
    let frame_dir = frame_root.clone();
    if options.corpus_root.is_some() {
        let boot_loaded = attach_nested_frames(&mut window, &frame_root, &frame_dir);
        finish_frame_navigation(&mut window, &boot_loaded);
    }
    let steps = execution_plan(&extracted.blocks, &includes);
    publish_named_elements(&mut window);
    evaluate_steps(
        &mut window,
        &steps,
        &mut result,
        &mut harness_rows,
        &frame_root,
        &frame_dir,
    );
    fire_window_load(&mut window, &mut harness_rows, &frame_root, &frame_dir);
    finish_harness(&mut window, &mut result, &mut harness_rows);
    result.subtests.extend(harness_rows);
    Ok(single_file_report(options.url.clone(), result))
}

fn single_file_report(tests: String, result: FileResult) -> RunReport {
    let files = vec![result];
    let mut totals = Totals {
        files_selected: files.len(),
        ..Totals::default()
    };
    for file in &files {
        if file.executed_scripts > 0 || file.executed_externals > 0 {
            totals.files_executed += 1;
        }
        if !file.subtests.is_empty() {
            totals.files_with_subtests += 1;
        }
        totals.subtests += file.subtests.len();
        totals.pass += file.count(SubtestStatus::Pass);
        totals.fail += file.count(SubtestStatus::Fail);
        totals.error += file.count(SubtestStatus::Error);
        totals.unsupported += file.count(SubtestStatus::Unsupported);
        totals.unresolved_unsupported += file
            .subtests
            .iter()
            .filter(|row| {
                row.status == SubtestStatus::Unsupported && missing_api_name(&row.message).is_none()
            })
            .count();
    }
    RunReport {
        tests,
        filter: None,
        limit: None,
        directories: directory_counts(&files),
        missing_apis: collect_missing_apis(&files),
        files,
        totals,
    }
}

fn resolve_wptserve_includes(
    client: &mut crate::wpt_server::WptServeClient,
    doc_url: &ae_url::Url,
    references: &[ExternalReference],
) -> Vec<ResolvedInclude> {
    let mut resolved: Vec<ResolvedInclude> = references
        .iter()
        .map(|reference| ResolvedInclude {
            reference: reference.clone(),
            outcome: resolve_wptserve_include(client, doc_url, reference),
        })
        .collect();
    resolved.sort_by_key(|include| include.reference.ordinal);
    resolved
}

fn resolve_wptserve_include(
    client: &mut crate::wpt_server::WptServeClient,
    doc_url: &ae_url::Url,
    reference: &ExternalReference,
) -> ResolvedOutcome {
    let target = reference.url.trim();
    if target.is_empty() {
        return ResolvedOutcome::Missing;
    }
    let Ok(resolved) = ae_url::Url::parse_with_base(target, Some(doc_url)) else {
        return ResolvedOutcome::Missing;
    };
    if !matches!(resolved.scheme(), "http" | "https") {
        return ResolvedOutcome::Remote;
    }
    if is_harness_resource(Path::new(&resolved.pathname())) {
        return ResolvedOutcome::HarnessProvided;
    }
    let req = crate::wpt_server::WptRequest {
        url: resolved.href(),
        method: "GET".to_owned(),
        headers: Vec::new(),
        body: Vec::new(),
        include_credentials: true,
        is_top_level_navigation: false,
        document_origin: Some(doc_url.href()),
        follow_redirects: true,
    };
    match client.fetch(&req) {
        Ok(resp) if (200..300).contains(&resp.status) => match String::from_utf8(resp.body) {
            Ok(source) => ResolvedOutcome::Loaded {
                relative: resolved.pathname(),
                source,
            },
            Err(err) => ResolvedOutcome::Loaded {
                relative: resolved.pathname(),
                source: String::from_utf8_lossy(err.as_bytes()).into_owned(),
            },
        },
        Ok(resp) if resp.status == 404 => ResolvedOutcome::Missing,
        Ok(_) | Err(_) => ResolvedOutcome::Unreadable,
    }
}

fn next_test_driver_nonce() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{:x}-{:x}-{seq:x}", std::process::id(), nanos)
}

fn handle_test_driver_request(
    client: &mut crate::wpt_server::WptServeClient,
    doc_url: &str,
    op: &str,
) -> ae_runtime::HostFetchResponse {
    let (status, status_text, body) = if op == "delete_all_cookies" {
        client.clear_cookies();
        (200, "OK", "{}".to_owned())
    } else if op == "get_all_cookies" {
        (200, "OK", client.all_cookies_json(doc_url))
    } else if let Some(encoded_name) = op.strip_prefix("get_named_cookie?name=") {
        let name = ae_url::percent_decode_str(encoded_name);
        (200, "OK", client.named_cookie_json(doc_url, &name))
    } else {
        (404, "Not Found", "null".to_owned())
    };
    ae_runtime::HostFetchResponse {
        url: format!("http://test-driver.invalid/{op}"),
        status,
        status_text: status_text.to_owned(),
        headers: vec![
            ("content-type".to_owned(), "application/json".to_owned()),
            ("access-control-allow-origin".to_owned(), "*".to_owned()),
        ],
        body: body.into_bytes(),
        redirected: false,
    }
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
    let root = resolve_corpus_root(&tests, options.corpus_root.as_deref())?;
    let (mut files, skipped_by_extension) = collect_test_files(&tests, options.top_level_only)?;
    files.sort();
    let mut selected: Vec<(PathBuf, String)> = Vec::new();
    for file in files {
        let label = relative_label(&tests, &file);
        if let Some(filter) = &options.filter
            && !label.contains(filter.as_str())
        {
            continue;
        }
        if options.testharness_only && !is_testharness_candidate(&file) {
            continue;
        }
        selected.push((file, label));
    }
    if let Some(limit) = options.limit {
        selected.truncate(limit);
    }

    let fuel = options.fuel.unwrap_or(INSTRUCTION_FUEL);
    let mut results = Vec::with_capacity(selected.len());
    for (path, label) in &selected {
        results.push(run_file_with_fuel(path, label, &root, fuel, None));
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
        directories: directory_counts(&results),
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

fn collect_test_files(
    root: &Path,
    top_level_only: bool,
) -> Result<(Vec<PathBuf>, usize), WptDomError> {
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
                if !top_level_only {
                    stack.push(path);
                }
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
    if is_single_script_test(path) {
        return true;
    }
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("html"))
}

/// Executes one test file in a fresh realm and returns its rows.
///
/// The idlharness runner reuses this executor so both runners agree on script
/// extraction, include resolution, the harness prelude, and status policy.
#[must_use]
pub fn run_file(path: &Path, label: &str, root: &Path) -> FileResult {
    run_file_with_fuel(path, label, root, INSTRUCTION_FUEL, None)
}

/// [`run_file`] with an explicit per-script instruction budget.
///
/// The idlharness runner needs a larger budget than the DOM runner: one
/// `idl_test()` call parses and instantiates a whole specification's worth of
/// tests synchronously, so `html.idl` alone builds thousands of `IdlInterface`
/// objects inside a single script evaluation.
#[must_use]
pub fn run_file_with_fuel(
    path: &Path,
    label: &str,
    root: &Path,
    fuel: u64,
    suffix: Option<&str>,
) -> FileResult {
    // A file that runs out of budget is not a conformance failure: the corpus has
    // files that build tens of thousands of nodes from a generated table, and the
    // cut lands wherever the counter happened to be. Retry such a file once with a
    // bigger budget. The retry is a fresh realm and a deterministic replay, so the
    // only thing that changes is where the ceiling sits. One step, capped, so a
    // genuinely runaway file still ends.
    let mut result = run_once(path, label, root, fuel, suffix);
    if !fuel_exhausted(&result) {
        return result;
    }
    let escalated = fuel
        .saturating_mul(FUEL_ESCALATION)
        .min(MAX_INSTRUCTION_FUEL);
    if escalated == fuel {
        return result;
    }
    let mut retried = run_once(path, label, root, escalated, suffix);
    retried
        .notes
        .push(format!("fuel-escalated: {fuel}->{escalated}"));
    result = retried;
    result
}

fn fuel_exhausted(result: &FileResult) -> bool {
    result
        .subtests
        .iter()
        .any(|row| row.message.contains("instruction fuel exhausted"))
}

fn run_once(path: &Path, label: &str, root: &Path, fuel: u64, suffix: Option<&str>) -> FileResult {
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
    // A suffix is appended to the file's own source, so for a `.any.js` document
    // it becomes the tail of the single script block: still strict-mode code,
    // still before the harness drains promise jobs.
    let source = match suffix {
        Some(suffix) => format!("{source}\n{suffix}"),
        None => source,
    };
    let extracted = extract_test_source(path, &source);
    let test_dir = path.parent().unwrap_or(root);
    let includes = resolve_includes(root, test_dir, &extracted.externals);
    record_extraction(&mut result, &extracted, &includes);
    if extracted.blocks.is_empty() && !includes.iter().any(ResolvedInclude::is_loaded) {
        return result;
    }
    let Some(mut window) = open_window(&mut result, path, root, fuel) else {
        return result;
    };
    if !is_single_script_test(path) {
        load_document(&mut window, &source, &mut result);
    }
    let uses_testharness = is_single_script_test(path)
        || includes
            .iter()
            .any(|inc| inc.status() == ExternalStatus::HarnessProvided);
    if !install_harness(&mut window, &mut result, label, uses_testharness) {
        return result;
    }
    let mut harness_rows = Vec::new();
    // Markup frames have their content before the first script runs, so a test
    // that reads `contentDocument` in its first block already has it.
    let test_dir_boot = path.parent().unwrap_or(root).to_path_buf();
    let boot_loaded = attach_nested_frames(&mut window, root, &test_dir_boot);
    finish_frame_navigation(&mut window, &boot_loaded);
    let steps = execution_plan(&extracted.blocks, &includes);
    publish_named_elements(&mut window);
    let test_dir = path.parent().unwrap_or(root).to_path_buf();
    evaluate_steps(
        &mut window,
        &steps,
        &mut result,
        &mut harness_rows,
        root,
        &test_dir,
    );
    fire_window_load(&mut window, &mut harness_rows, root, &test_dir);
    finish_harness(&mut window, &mut result, &mut harness_rows);
    result.subtests.extend(harness_rows);
    result
}

// WPT server substitution syntax for origin components in .sub resources.
// Use non-default ports so URL serialization preserves explicit port fields.
const HTTP_ORIGIN: &str = "http://web-platform.test:8000";
const HTTPS_ORIGIN: &str = "https://web-platform.test:8443";

fn substitute_origin(path: &Path, source: String) -> String {
    if !path
        .file_name()
        .is_some_and(|name| name.to_string_lossy().contains(".sub."))
    {
        return source;
    }
    source
        .replace("{{host}}", "web-platform.test")
        .replace("{{ports[http][0]}}", "8000")
        .replace("{{ports[https][0]}}", "8443")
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
        Ok(text) => Some(substitute_origin(path, text)),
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

fn open_window(
    result: &mut FileResult,
    path: &Path,
    root: &Path,
    fuel: u64,
) -> Option<WindowProxy> {
    let Ok(mut window) = WindowProxy::with_config(gc_config()) else {
        result.subtests.push(harness_row(
            "<realm>",
            SubtestStatus::Error,
            "the JavaScript realm could not be created".to_owned(),
        ));
        return None;
    };
    window.set_instruction_fuel(fuel);
    let view = std::rc::Rc::new(ae_runtime::dom::FileDocumentView::new(
        Some(path.parent().unwrap_or(root).to_path_buf()),
        Some(root.to_path_buf()),
    ));
    if let Err(error) = window.install_dom_with_view(view) {
        result.subtests.push(harness_row(
            "<realm>",
            SubtestStatus::Error,
            format!("the DOM bridge could not be installed: {error}"),
        ));
        return None;
    }
    if let Err(error) = install_corpus_fetch(&mut window, path, root) {
        result
            .subtests
            .push(harness_row("<realm>", SubtestStatus::Error, error));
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

/// Gives the document its storage, as an embedder does: an empty ephemeral
/// partition per test file, behind `localStorage` and `indexedDB`.
fn install_storage(window: &mut WindowProxy, url: &str) -> Result<(), String> {
    let storage = ae_runtime::WebStorageRuntime::in_memory(
        ae_base::StoragePartitionId::new(1),
        ae_runtime::DEFAULT_STORAGE_QUOTA,
        ae_runtime::WEB_STORAGE_BOTTLE_QUOTA,
    );
    let context = storage
        .create_top_level_context(url)
        .map_err(|error| error.to_string())?;
    window
        .install_web_storage(&context)
        .map_err(|error| error.to_string())
}

/// Give each test a document URL and serve static resources through the real
/// Fetch bindings. Only regular files within the canonical corpus are readable.
fn install_corpus_fetch(window: &mut WindowProxy, path: &Path, root: &Path) -> Result<(), String> {
    let secure = path
        .file_name()
        .is_some_and(|name| name.to_string_lossy().contains(".https."));
    let mut base = ae_url::Url::parse(if secure { HTTPS_ORIGIN } else { HTTP_ORIGIN })
        .map_err(|e| e.to_string())?;
    let relative = path.strip_prefix(root).map_or_else(
        |_| {
            format!(
                "/{}",
                path.file_name().unwrap_or_default().to_string_lossy()
            )
        },
        |relative| relative.to_string_lossy().into_owned(),
    );
    base.set_pathname(&relative.replace('%', "%25"));
    window
        .set_url_base(&base.href())
        .map_err(|e| e.to_string())?;
    install_storage(window, &base.href())?;
    let root = root.to_path_buf();
    window.set_fetch_handler(move |request| {
        let url = ae_url::Url::parse(&request.url).map_err(|e| e.to_string())?;
        if url.origin() != base.origin() {
            return Err("Unsupported offline request".to_owned());
        }
        let name = ae_url::percent_decode_str(&url.serialize_path());
        if std::path::Path::new(&name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("py"))
        {
            return Err("Unsupported offline dynamic WPT handler".to_owned());
        }
        let name = corpus_server_rewrite(&name).map_or(name, str::to_owned);
        let file = normalize_under(&root, &root.join(name.trim_start_matches('/')))
            .and_then(|path| fs::canonicalize(path).ok())
            .filter(|path| path.starts_with(&root) && path.is_file());
        let (status, status_text, headers, body) = match file {
            Some(path) => {
                let mut hdrs = Vec::new();
                if let Some(ct) = corpus_content_type(&path) {
                    hdrs.push(("content-type".to_owned(), ct.to_owned()));
                }
                let body = if request.method == "HEAD" {
                    Vec::new()
                } else {
                    fs::read(&path).map_err(|e| e.to_string())?
                };
                (200, "OK", hdrs, body)
            }
            None => (404, "Not Found", Vec::new(), Vec::new()),
        };
        Ok(ae_runtime::HostFetchResponse {
            url: url.serialize(true),
            status,
            status_text: status_text.to_owned(),
            headers,
            body,
            redirected: false,
        })
    });
    Ok(())
}

/// WPT `serve` rewrites applied before a fetch touches the corpus.
///
/// `.idlharness.*.js` files still import `/resources/WebIDLParser.js`, but the
/// pinned corpus ships the parser only as `resources/webidl2/lib/webidl2.js`.
/// The WPT server aliases the old URL onto the new one
/// (`tools/serve/serve.py`, `rewrites`), so the offline bridge must do the same
/// or every idlharness test loads no parser at all.
fn corpus_server_rewrite(path: &str) -> Option<&'static str> {
    if path == "/resources/WebIDLParser.js" {
        return Some("/resources/webidl2/lib/webidl2.js");
    }
    None
}

fn corpus_content_type(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    match ext.to_ascii_lowercase().as_str() {
        "json" => Some("application/json"),
        "html" | "htm" => Some("text/html;charset=utf-8"),
        "txt" | "idl" => Some("text/plain;charset=utf-8"),
        "js" | "mjs" => Some("text/javascript;charset=utf-8"),
        "css" => Some("text/css;charset=utf-8"),
        "xml" => Some("application/xml"),
        "svg" => Some("image/svg+xml"),
        "png" => Some("image/png"),
        _ => None,
    }
}

fn install_harness(
    window: &mut WindowProxy,
    result: &mut FileResult,
    label: &str,
    install_globals: bool,
) -> bool {
    if !install_globals && let Err(message) = evaluate(window, "window.wptInstallGlobals = false;")
    {
        result.subtests.push(harness_row(
            "<harness>",
            SubtestStatus::Error,
            format!("harness global flag failed: {message}"),
        ));
        return false;
    }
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

/// Publishes named elements as `Window` properties (WHATWG HTML §7.3.3,
/// named access on the `Window` object).
///
/// Many DOM tests address `<div id=container>` or `<iframe id=target>` as a
/// bare global (`container`, `target`, `scroller`, ...). The engine resolves
/// those through the live document; this harness approximates that by copying
/// every `[id]`/`[name]` element onto the realm global when no property of that
/// name exists yet, once after the harness is installed and again after every
/// script block so dynamically inserted ids become visible too. Names that
/// already exist (builtins, helper globals, test-declared bindings) are never
/// overwritten, matching the rule that named access yields to real properties.
/// A failing snapshot is ignored: it can only make later rows `UNSUPPORTED`
/// with a named global, never invent a pass.
///
/// An `iframe`/`object`/`embed` name resolves to a nested-context view object
/// (see the function body) so cross-realm helper globals such as
/// `eventListenerGlobalObject.Object` reach the engine's real intrinsics.
fn publish_named_elements(window: &mut WindowProxy) {
    // Spec: WHATWG HTML §7.3.3 "named access on the Window object". An `id` (or
    // `name`) becomes a window property, except that the name of an
    // `iframe`/`object`/`embed` resolves to that element's *nested browsing
    // context* rather than to the element. This harness is one realm, so the
    // nested context is a view object whose `[[Prototype]]` is the realm's
    // window: the intrinsics (`Object`, `TypeError`, …) are the engine's real
    // ones, which is what the cross-realm tests actually probe, and `document`
    // is the same document the bridge owns.
    const SNAPSHOT: &str = ";(function(){try{\
        var list=document.querySelectorAll('[id],[name]');\
        for(var i=0;i<list.length;i++){var el=list[i];\
        var names=[el.id,el.getAttribute('name')];\
        for(var n=0;n<names.length;n++){var name=names[n];\
        if(!name||name in window)continue;\
        var tag=String(el.localName||'').toLowerCase();\
        if(tag==='iframe'||tag==='object'||tag==='embed'){\
        var nested=Object.create(window);nested.document=document;\
        window[name]=nested;}\
        else{window[name]=el;}}}}catch(e){}})();";
    let _ = window.eval(SNAPSHOT);
}

/// Largest number of nested documents one file may attach.
///
/// A frame pointing at itself, or a `srcdoc` frame that re-attaches on every
/// sync, would otherwise fill the host's document table.
const MAX_NESTED_FRAMES: usize = 32;

/// The markup a frame with no loadable source gets: the built-in empty document
/// (WHATWG HTML §4.8.5, `about:blank` / `about:srcdoc`).
const EMPTY_FRAME_DOCUMENT: &str = "<!doctype html><html><head></head><body></body></html>";

/// One nested document attached during a frame sync, with the classic scripts
/// its markup names, already resolved and read in document order.
pub(crate) struct LoadedFrame {
    /// The frame element's slot in the parent document.
    slot: ae_base::NodeSlot,
    /// The child document's runnable classic scripts, `(label, source)`.
    scripts: Vec<(String, String)>,
}

/// Collects the runnable classic scripts of a nested frame document.
///
/// Spec: WHATWG HTML §4.8.5: a frame's document runs its own scripts before its
/// `load` event fires. The bridge is one realm, so the runner evaluates these
/// through the prelude's frame scope (`__wpt.runFrameScripts`), which resolves
/// `window`/`document`/`self` to the frame's view and nested document. External
/// includes resolve against the child document's own directory; harness,
/// remote, and missing includes are skipped exactly as they are for a test
/// file's own includes.
fn frame_document_scripts(root: &Path, child_dir: &Path, html: &str) -> Vec<(String, String)> {
    let extracted = extract_test_source(Path::new("frame.html"), html);
    if extracted.blocks.is_empty() && extracted.externals.is_empty() {
        return Vec::new();
    }
    let includes = resolve_includes(root, child_dir, &extracted.externals);
    execution_plan(&extracted.blocks, &includes)
        .into_iter()
        .filter_map(|step| match step {
            Step::Inline(block) => Some((script_label(block), block.source.clone())),
            Step::External(include) => {
                let ResolvedOutcome::Loaded { source, .. } = &include.outcome else {
                    return None;
                };
                Some((
                    format!("<script src={}>", include.reference.url),
                    source.clone(),
                ))
            }
        })
        .collect()
}

/// Attaches a nested document to every newly connected frame element.
///
/// Spec: WHATWG HTML §4.8.5 (`iframe`) and §4.8.7 (`object`): a frame navigates
/// its nested browsing context to the `srcdoc` markup, else to the resource its
/// `src`/`data` names, else to the built-in empty document. This bridge is one
/// realm, so a child document is a real `Document` in the parent's own document
/// table and the child's scripts do not get a realm of their own: the prelude's
/// frame decoration hands `contentWindow` the realm's intrinsics instead, so code
/// driving a frame from the parent sees the document and constructors it expects.
///
/// A frame reloads when its source changes and is left alone while it does not
/// (`WindowProxy::has_nested_source`), so repeated syncs do not thrash the table.
/// Returns the slots that were newly loaded, in document order.
fn attach_nested_frames(
    window: &mut WindowProxy,
    root: &Path,
    test_dir: &Path,
) -> Vec<LoadedFrame> {
    let mut candidates = Vec::new();
    {
        // The document borrow must end before `attach_nested_document` takes the
        // window mutably.
        let Some(document) = window.document() else {
            return Vec::new();
        };
        let scanned = document.visit_shadow_including_elements(|slot, _| {
            if document.element_namespace_uri(slot)? != Some("http://www.w3.org/1999/xhtml") {
                return Ok(());
            }
            if let Some(candidate) = frame_candidate(&document, slot, root, test_dir)? {
                candidates.push(candidate);
            }
            Ok(())
        });
        if scanned.is_err() {
            return Vec::new();
        }
    }
    let mut loaded = Vec::new();
    for (slot, source, html, child_dir) in candidates {
        if loaded.len() >= MAX_NESTED_FRAMES || window.has_nested_source(slot, &source) {
            continue;
        }
        let Ok(mut child) = ae_dom::Document::new() else {
            continue;
        };
        if child.set_document_html(&html).is_err() {
            continue;
        }
        let child = std::rc::Rc::new(std::cell::RefCell::new(child));
        if window
            .attach_nested_document(slot, &source, child)
            .is_ok_and(|(_, newly_loaded)| newly_loaded)
        {
            loaded.push(LoadedFrame {
                slot,
                scripts: frame_document_scripts(root, &child_dir, &html),
            });
        }
    }
    loaded
}

/// The frame's deduplication key and the markup to load, or `None` for a plain
/// container element.
fn frame_candidate(
    document: &ae_dom::Document,
    slot: ae_base::NodeSlot,
    root: &Path,
    test_dir: &Path,
) -> Result<Option<(ae_base::NodeSlot, String, String, PathBuf)>, ae_dom::DomError> {
    let html_for = |source: &str| frame_source_html(root, test_dir, source);
    match document.element_local_name(slot)? {
        "iframe" => {
            if let Some(srcdoc) = document.attribute(slot, "srcdoc")? {
                return Ok(Some((
                    slot,
                    format!("srcdoc\0{srcdoc}"),
                    srcdoc.to_owned(),
                    test_dir.to_path_buf(),
                )));
            }
            let src = document
                .attribute(slot, "src")?
                .map(str::trim)
                .filter(|source| !source.is_empty());
            match src {
                Some(src) => {
                    let (html, child_dir) = html_for(src);
                    Ok(Some((slot, src.to_owned(), html, child_dir)))
                }
                // Spec: a frame with no source still navigates its nested
                // browsing context, to the initial `about:blank` document.
                None => Ok(Some((
                    slot,
                    "about:blank".to_owned(),
                    EMPTY_FRAME_DOCUMENT.to_owned(),
                    test_dir.to_path_buf(),
                ))),
            }
        }
        "object" => {
            let Some(data) = document
                .attribute(slot, "data")?
                .map(str::trim)
                .filter(|source| !source.is_empty())
            else {
                return Ok(None);
            };
            let (html, child_dir) = html_for(data);
            Ok(Some((slot, data.to_owned(), html, child_dir)))
        }
        _ => Ok(None),
    }
}

/// Markup for a frame source URL, with the loaded document's own directory
/// (the base its relative script includes resolve against).
///
/// There is no network here, so `about:blank`/`about:srcdoc` and every remote URL
/// get the built-in empty document, while a corpus-relative path is read from
/// disk: the common `src="resources/frame.html"` shape stays real.
fn frame_source_html(root: &Path, test_dir: &Path, source: &str) -> (String, PathBuf) {
    let base = source.split(['?', '#']).next().unwrap_or("").trim();
    if base.is_empty()
        || base.eq_ignore_ascii_case("about:blank")
        || base.eq_ignore_ascii_case("about:srcdoc")
        || base.contains("://")
        || base.starts_with("//")
    {
        return (EMPTY_FRAME_DOCUMENT.to_owned(), test_dir.to_path_buf());
    }
    let joined = if let Some(absolute) = base.strip_prefix('/') {
        root.join(absolute)
    } else {
        test_dir.join(base)
    };
    normalize_under(root, &joined)
        .and_then(|path| {
            let html = fs::read_to_string(&path).ok()?;
            let child_dir = path
                .parent()
                .map_or_else(|| test_dir.to_path_buf(), Path::to_path_buf);
            Some((html, child_dir))
        })
        .unwrap_or_else(|| (EMPTY_FRAME_DOCUMENT.to_owned(), test_dir.to_path_buf()))
}

/// Runs each new frame document's scripts, then fires the frame's `load` event
/// and refreshes the prelude's frame view.
///
/// Spec: WHATWG HTML §4.8.5: a frame's document executes its classic scripts
/// before the frame's `load` event fires. The scripts run through the
/// prelude's frame scope (`__wpt.runFrameScripts`), so `window`, `document`,
/// and `self` resolve to the frame's own view and nested document, and the
/// declarations they make appear on `contentWindow` rather than on the parent
/// global. A script failure is the child page's own error (real pages report
/// it to the child's console); the parent's rows are unaffected.
fn finish_frame_navigation(window: &mut WindowProxy, loaded: &[LoadedFrame]) {
    if loaded.is_empty() {
        return;
    }
    publish_named_elements(window);
    // Decorate before the load event: a frame's own `onload` runs code against
    // its `contentWindow`, so the window object must already carry `eval` and the
    // intrinsics by then.
    let _ = evaluate(window, "__wpt.syncFrames()");
    let ordinals: Vec<Option<usize>> = {
        let Some(document) = window.document() else {
            return;
        };
        loaded
            .iter()
            .map(|frame| frame_ordinal(&document, frame.slot))
            .collect()
    };
    for (frame, ordinal) in loaded.iter().zip(ordinals) {
        if let Some(ordinal) = ordinal {
            if !frame.scripts.is_empty() {
                let entries = frame
                    .scripts
                    .iter()
                    .map(|(label, source)| {
                        format!(
                            "{{label:{},source:{}}}",
                            js_string_literal(label),
                            js_string_literal(source)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                let call = format!("__wpt.runFrameScripts({ordinal},[{entries}])");
                let _ = evaluate(window, &call);
            }
            // The child body's `onload` content attribute runs in the frame's
            // scope once its scripts have (WHATWG HTML §8.1.8.1).
            let _ = evaluate(window, &format!("__wpt.runFrameBodyLoad({ordinal})"));
        }
        let _ = window.fire_element_load(frame.slot);
    }
}

/// The position of `slot` among the parent document's `iframe`/`object`/`embed`
/// elements in tree order, matching the order the prelude's
/// `document.querySelectorAll("iframe, object, embed")` yields (the light tree:
/// `querySelectorAll` does not pierce shadow roots).
fn frame_ordinal(document: &ae_dom::Document, slot: ae_base::NodeSlot) -> Option<usize> {
    let mut ordinal = 0usize;
    let mut stack = vec![document.root()];
    while let Some(node) = stack.pop() {
        if document.node_type(node).ok() == Some(1)
            && matches!(
                document.element_local_name(node).ok()?,
                "iframe" | "object" | "embed"
            )
        {
            if node == slot {
                return Some(ordinal);
            }
            ordinal += 1;
        }
        // Push children in reverse so the stack pops them in document order.
        let mut children = Vec::new();
        let mut child = document.first_child(node).ok().flatten();
        while let Some(next) = child {
            children.push(next);
            child = document.next_sibling(next).ok().flatten();
        }
        while let Some(next) = children.pop() {
            stack.push(next);
        }
    }
    None
}

/// Fires a `load` event on the window after the test scripts run (WHATWG HTML
/// §7.3, "fire the load event").
///
/// Test scripts register `load` listeners during parsing; with no subresource
/// pipeline the load step runs once the scripts have. Without this,
/// load-gated files (shadow-range tests, `Document-createElement`) define no
/// subtests or never settle. The event is a script dispatch (untrusted), and
/// a follow-up pump lets listener-scheduled timers and async tests settle.
/// A failing dispatch is ignored: a realm without `Event` reports its own
/// missing-API rows.
fn fire_window_load(
    window: &mut WindowProxy,
    harness_rows: &mut Vec<SubtestResult>,
    root: &Path,
    test_dir: &Path,
) {
    if window.fire_trusted_dom_content_loaded_and_load().is_err() {
        return;
    }
    pump_async_steps(window, harness_rows, Some((root, test_dir)));
}

fn evaluate_steps(
    window: &mut WindowProxy,
    steps: &[Step<'_>],
    result: &mut FileResult,
    harness_rows: &mut Vec<SubtestResult>,
    root: &Path,
    test_dir: &Path,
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
        let evaluated = window.eval(source);
        // Named elements inserted by this block become globals before the next
        // block runs, mirroring live named access for the common case where
        // the id is set in an earlier block than the bare reference.
        publish_named_elements(window);
        // Frames the block connected get their nested document now, so a `load`
        // listener registered after `appendChild` still runs with
        // `contentDocument` already populated.
        let loaded = attach_nested_frames(window, root, test_dir);
        finish_frame_navigation(window, &loaded);
        // Update the rendering precedes the task queues, so a frame requested by
        // the block that just ran is delivered before any queued step.
        pump_animation_frames(window, harness_rows);
        let Err(error) = evaluated else {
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
        // Steps queued by a block that then threw still belong to the file.
        pump_async_steps(window, harness_rows, Some((root, test_dir)));
    }
}

/// Timer callbacks one file may run through the virtual clock before the pump
/// stops. A `setTimeout` chain that keeps rescheduling is a test bug; the bound
/// makes it one visible harness row instead of a hang.
const TIMER_PUMP_LIMIT: usize = 10_000;

/// Drains the frame pump, the prelude's zero-delay queue, and the realm's timer
/// queue.
///
/// Spec ordering: WHATWG HTML "update the rendering" step 1 runs before the
/// event loop dequeues a task, so one update-the-rendering frame pump runs
/// before the step queue and again after it, and the timer pump runs last. A
/// step that requests a frame (a `promise_test` awaiting
/// `requestAnimationFrame`, for example) settles inside the same pump.
///
/// The prelude also schedules a microtask drain, so this is not the only path;
/// calling it between script blocks is what makes the order deterministic and
/// independent of the realm's promise-job checkpoint. Zero-delay steps run
/// first, then every timer due at the earliest pending deadline, repeating
/// until no test is pending or the timer queue is empty. The clock is virtual:
/// `next_timer_deadline` names the instant to advance to, so a positive
/// `step_timeout` delay is observed without sleeping (WHATWG HTML §8.6.1). A
/// timer can only change a pending row, so once every row has settled the
/// remaining timers are abandoned exactly as a closed test page abandons them.
/// The prelude bounds its own queue and the timer count is bounded here, so a
/// runaway chain is one harness row, not a hang. A failure to run the fixed
/// pump source, the pending check, or the timer queue is a host failure,
/// reported rather than swallowed.
fn pump_async_steps(
    window: &mut WindowProxy,
    harness_rows: &mut Vec<SubtestResult>,
    frames: Option<(&Path, &Path)>,
) {
    pump_animation_frames(window, harness_rows);
    let mut fired = 0usize;
    let mut render_frames = 0usize;
    loop {
        if let Err(message) = evaluate(window, "__wpt.pump()") {
            harness_rows.push(harness_row(
                "<async queue>",
                SubtestStatus::Error,
                format!("the async step queue could not run: {message}"),
            ));
            return;
        }
        pump_animation_frames(window, harness_rows);
        if let Some((root, test_dir)) = frames {
            // A callback can connect a frame; attach it before the next step so
            // its `contentDocument` is there for the listener that follows.
            let loaded = attach_nested_frames(window, root, test_dir);
            finish_frame_navigation(window, &loaded);
        }
        // A timer callback can only affect a test that has not settled. Once
        // every row is settled the file is finished, so leftover timers are
        // abandoned rather than run (and count against the fuel bound).
        match evaluate(window, "__wpt.hasPending()") {
            Ok(pending) if pending == "true" => {}
            Ok(_) => return,
            Err(message) => {
                harness_rows.push(harness_row(
                    "<timer queue>",
                    SubtestStatus::Error,
                    format!("the pending-test check could not run: {message}"),
                ));
                return;
            }
        }
        let deadline = match window.next_timer_deadline() {
            Ok(Some(deadline)) => deadline,
            Ok(None) => {
                if window.has_pending_rendering_work() && render_frames < 1_000 {
                    render_frames = render_frames.saturating_add(1);
                    continue;
                }
                return;
            }
            Err(error) => {
                harness_rows.push(harness_row(
                    "<timer queue>",
                    SubtestStatus::Error,
                    format!("the timer queue could not be read: {error}"),
                ));
                return;
            }
        };
        let outcome = match window.run_due_timers(deadline) {
            Ok(outcome) => outcome,
            Err(error) => {
                harness_rows.push(harness_row(
                    "<timer queue>",
                    SubtestStatus::Error,
                    format!("the timer queue could not run: {error}"),
                ));
                return;
            }
        };
        for error in outcome.errors {
            harness_rows.push(harness_row("<timer callback>", SubtestStatus::Error, error));
        }
        fired = fired.saturating_add(outcome.fired);
        if fired >= TIMER_PUMP_LIMIT {
            harness_rows.push(harness_row(
                "<timer queue>",
                SubtestStatus::Error,
                format!(
                    "the timer queue exceeded {TIMER_PUMP_LIMIT} callbacks and the remaining timers were dropped"
                ),
            ));
            return;
        }
        if outcome.fired == 0 {
            // `next_timer_deadline` named a deadline but nothing was due at it;
            // stopping keeps the pump from spinning if the queue ever changes
            // shape between the two calls.
            return;
        }
    }
}

/// Runs one update-the-rendering animation-frame step on the host's virtual clock.
///
/// A host failure is one harness row, never a silent frame drop.
fn pump_animation_frames(window: &mut WindowProxy, harness_rows: &mut Vec<SubtestResult>) {
    if let Err(error) = window.pump_animation_frames() {
        harness_rows.push(harness_row(
            "<animation frames>",
            SubtestStatus::Error,
            format!("the animation frame callbacks could not run: {error}"),
        ));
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
    // `__wpt.finish()` pumps as well; pumping first keeps the ordering explicit
    // for the file-level rows that follow.
    pump_async_steps(window, harness_rows, None);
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
        if matches!(status, SubtestStatus::Fail | SubtestStatus::Error)
            && is_missing_surface(&error_name, &message)
        {
            // A bridge capability that is absent or explicitly refused is an
            // unsupported surface even when it aborts a file's setup.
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
    if error_name == "NotSupportedError" {
        return true;
    }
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

/// A per-directory counts baseline used by the ratchet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RatchetBaseline {
    /// Baseline counts keyed by directory, sorted.
    pub directories: BTreeMap<String, DirectoryCounts>,
}

/// A directory whose `PASS` count dropped below its baseline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryRegression {
    /// Directory whose pass count dropped.
    pub directory: String,
    /// Baseline `PASS` count.
    pub baseline_pass: usize,
    /// Current `PASS` count.
    pub current_pass: usize,
}

/// A structural ratchet violation that is not a `PASS`-count drop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RatchetViolation {
    /// Machine-stable violation kind.
    pub kind: &'static str,
    /// Directory concerned.
    pub directory: String,
    /// Deterministic human-readable detail.
    pub detail: String,
}

/// Deterministic comparison of a run against a baseline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RatchetOutcome {
    /// Baseline that was applied.
    pub baseline: RatchetBaseline,
    /// Current per-directory counts.
    pub current: BTreeMap<String, DirectoryCounts>,
    /// Directories whose `PASS` count dropped.
    pub regressions: Vec<DirectoryRegression>,
    /// Structural violations: missing directories and shrunken denominators.
    pub violations: Vec<RatchetViolation>,
}

impl RatchetOutcome {
    /// `true` when nothing blocks the merge.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.regressions.is_empty() && self.violations.is_empty()
    }
}

/// Serialises per-directory counts as a deterministic baseline document.
#[must_use]
pub fn baseline_json(directories: &BTreeMap<String, DirectoryCounts>) -> String {
    let mut root = BTreeMap::new();
    root.insert("schema".to_owned(), json_u64(RATCHET_SCHEMA));
    root.insert(
        "harness".to_owned(),
        JsonValue::String(HARNESS_NAME.to_owned()),
    );
    root.insert("directories".to_owned(), directory_counts_json(directories));
    format!("{}\n", to_json_string_pretty(&JsonValue::Object(root)))
}

/// Parses and validates a baseline document produced by [`baseline_json`].
///
/// # Errors
/// Returns [`WptDomError::Baseline`] when the document is not JSON, carries a
/// different harness or schema, has unknown or missing fields, uses non-integer
/// counts, or has status counts that do not sum to its subtest total.
pub fn parse_baseline(json: &str) -> Result<RatchetBaseline, WptDomError> {
    let root = parse_json(json).map_err(|error| baseline_error(format!("JSON: {error}")))?;
    let object = root
        .as_object()
        .ok_or_else(|| baseline_error("baseline must be a JSON object"))?;
    for key in object.keys() {
        if !matches!(key.as_str(), "schema" | "harness" | "directories") {
            return Err(baseline_error(format!(
                "baseline has unknown field '{key}'"
            )));
        }
    }
    match object.get("schema").and_then(JsonValue::as_u64) {
        Some(value) if usize::try_from(value).ok() == Some(RATCHET_SCHEMA) => {}
        Some(other) => {
            return Err(baseline_error(format!(
                "unsupported baseline schema {other}, expected {RATCHET_SCHEMA}"
            )));
        }
        None => return Err(baseline_error("baseline schema must be an integer")),
    }
    match object.get("harness").and_then(JsonValue::as_str) {
        Some(HARNESS_NAME) => {}
        Some(other) => {
            return Err(baseline_error(format!(
                "baseline harness '{other}' is not '{HARNESS_NAME}'"
            )));
        }
        None => return Err(baseline_error("baseline harness must be a string")),
    }
    let directories = object
        .get("directories")
        .and_then(JsonValue::as_object)
        .ok_or_else(|| baseline_error("baseline directories must be an object"))?;
    let mut parsed = BTreeMap::new();
    for (directory, value) in directories {
        if directory.is_empty() {
            return Err(baseline_error("baseline directory names must be nonempty"));
        }
        parsed.insert(directory.clone(), parse_directory_counts(directory, value)?);
    }
    Ok(RatchetBaseline {
        directories: parsed,
    })
}

fn baseline_error(message: impl Into<String>) -> WptDomError {
    WptDomError::Baseline(message.into())
}

/// Fields of one baseline directory row; any other field is a typo, not data.
const DIRECTORY_FIELDS: [&str; 6] = ["error", "fail", "files", "pass", "subtests", "unsupported"];

fn parse_directory_counts(
    directory: &str,
    value: &JsonValue,
) -> Result<DirectoryCounts, WptDomError> {
    let object = value.as_object().ok_or_else(|| {
        baseline_error(format!(
            "baseline directory '{directory}' must be an object"
        ))
    })?;
    for key in object.keys() {
        if !DIRECTORY_FIELDS.contains(&key.as_str()) {
            return Err(baseline_error(format!(
                "baseline directory '{directory}' has unknown field '{key}'"
            )));
        }
    }
    let counts = DirectoryCounts {
        files: baseline_count(directory, "files", object.get("files"))?,
        subtests: baseline_count(directory, "subtests", object.get("subtests"))?,
        pass: baseline_count(directory, "pass", object.get("pass"))?,
        fail: baseline_count(directory, "fail", object.get("fail"))?,
        error: baseline_count(directory, "error", object.get("error"))?,
        unsupported: baseline_count(directory, "unsupported", object.get("unsupported"))?,
    };
    if !counts.is_consistent() {
        return Err(baseline_error(format!(
            "baseline directory '{directory}' status counts do not sum to its subtest total"
        )));
    }
    Ok(counts)
}

fn baseline_count(
    directory: &str,
    field: &str,
    value: Option<&JsonValue>,
) -> Result<usize, WptDomError> {
    let value = value.ok_or_else(|| {
        baseline_error(format!(
            "baseline directory '{directory}' is missing '{field}'"
        ))
    })?;
    let number = value.as_u64().ok_or_else(|| {
        baseline_error(format!(
            "baseline directory '{directory}' field '{field}' must be a non-negative integer"
        ))
    })?;
    usize::try_from(number).map_err(|_| {
        baseline_error(format!(
            "baseline directory '{directory}' field '{field}' is out of range"
        ))
    })
}

/// Compares current per-directory counts against a baseline.
///
/// Every baseline directory must still exist. Its file count, subtest
/// denominator, and `PASS` count may not shrink; new directories and improved
/// counts are allowed. Failures, errors, and unsupported rows are already
/// reflected in the `PASS` count, so a change that keeps passes level is not a
/// conformance regression. Record and compare with the same `--tests`,
/// `--filter`, and `--limit` selection: a narrower run shrinks denominators.
#[must_use]
pub fn compare_ratchet(
    baseline: &RatchetBaseline,
    current: &BTreeMap<String, DirectoryCounts>,
) -> RatchetOutcome {
    let mut regressions = Vec::new();
    let mut violations = Vec::new();
    for (directory, base) in &baseline.directories {
        let Some(counts) = current.get(directory) else {
            violations.push(RatchetViolation {
                kind: "missing-directory",
                directory: directory.clone(),
                detail: format!(
                    "baseline directory with {} files and {} subtests is absent",
                    base.files, base.subtests
                ),
            });
            if base.pass > 0 {
                regressions.push(DirectoryRegression {
                    directory: directory.clone(),
                    baseline_pass: base.pass,
                    current_pass: 0,
                });
            }
            continue;
        };
        if counts.files < base.files {
            violations.push(RatchetViolation {
                kind: "file-count-shrink",
                directory: directory.clone(),
                detail: format!("files shrank from {} to {}", base.files, counts.files),
            });
        }
        if counts.subtests < base.subtests {
            violations.push(RatchetViolation {
                kind: "denominator-shrink",
                directory: directory.clone(),
                detail: format!(
                    "subtests shrank from {} to {}",
                    base.subtests, counts.subtests
                ),
            });
        }
        if counts.pass < base.pass {
            regressions.push(DirectoryRegression {
                directory: directory.clone(),
                baseline_pass: base.pass,
                current_pass: counts.pass,
            });
        }
    }
    violations.sort_by(|left, right| {
        (left.kind, &left.directory, &left.detail).cmp(&(
            right.kind,
            &right.directory,
            &right.detail,
        ))
    });
    RatchetOutcome {
        baseline: baseline.clone(),
        current: current.clone(),
        regressions,
        violations,
    }
}

/// Serialises a ratchet outcome as deterministic pretty JSON for CI evidence.
#[must_use]
pub fn ratchet_json(outcome: &RatchetOutcome) -> String {
    let mut root = BTreeMap::new();
    root.insert("schema".to_owned(), json_u64(RATCHET_SCHEMA));
    root.insert(
        "harness".to_owned(),
        JsonValue::String(HARNESS_NAME.to_owned()),
    );
    root.insert("clean".to_owned(), JsonValue::Bool(outcome.is_clean()));
    root.insert(
        "baseline".to_owned(),
        directory_counts_json(&outcome.baseline.directories),
    );
    root.insert(
        "current".to_owned(),
        directory_counts_json(&outcome.current),
    );
    root.insert(
        "regressions".to_owned(),
        JsonValue::Array(
            outcome
                .regressions
                .iter()
                .map(|regression| {
                    let mut row = BTreeMap::new();
                    row.insert(
                        "directory".to_owned(),
                        JsonValue::String(regression.directory.clone()),
                    );
                    row.insert(
                        "baseline_pass".to_owned(),
                        json_u64(regression.baseline_pass),
                    );
                    row.insert("current_pass".to_owned(), json_u64(regression.current_pass));
                    JsonValue::Object(row)
                })
                .collect(),
        ),
    );
    root.insert(
        "violations".to_owned(),
        JsonValue::Array(
            outcome
                .violations
                .iter()
                .map(|violation| {
                    let mut row = BTreeMap::new();
                    row.insert(
                        "kind".to_owned(),
                        JsonValue::String(violation.kind.to_owned()),
                    );
                    row.insert(
                        "directory".to_owned(),
                        JsonValue::String(violation.directory.clone()),
                    );
                    row.insert(
                        "detail".to_owned(),
                        JsonValue::String(violation.detail.clone()),
                    );
                    JsonValue::Object(row)
                })
                .collect(),
        ),
    );
    format!("{}\n", to_json_string_pretty(&JsonValue::Object(root)))
}

fn directory_counts_json(directories: &BTreeMap<String, DirectoryCounts>) -> JsonValue {
    let rows = directories
        .iter()
        .map(|(directory, counts)| {
            let mut row = BTreeMap::new();
            row.insert("files".to_owned(), json_u64(counts.files));
            row.insert("subtests".to_owned(), json_u64(counts.subtests));
            row.insert("pass".to_owned(), json_u64(counts.pass));
            row.insert("fail".to_owned(), json_u64(counts.fail));
            row.insert("error".to_owned(), json_u64(counts.error));
            row.insert("unsupported".to_owned(), json_u64(counts.unsupported));
            (directory.clone(), JsonValue::Object(row))
        })
        .collect();
    JsonValue::Object(rows)
}

/// Renders the report as deterministic pretty JSON.
#[must_use]
pub fn report_json(report: &RunReport) -> String {
    let mut root = BTreeMap::new();
    root.insert("schema".to_owned(), json_u64(1));
    root.insert(
        "harness".to_owned(),
        JsonValue::String(HARNESS_NAME.to_owned()),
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
        "directories".to_owned(),
        directory_counts_json(&report.directories),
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
    fn corpus_root_infers_the_directory_above_the_harness_resources()
    -> Result<(), Box<dyn std::error::Error>> {
        // Root-relative WPT includes (`src="/css/support/…"`) are served from the
        // checkout root, not from the suite directory, so the inferred root is the
        // nearest ancestor that ships `resources/testharness.js`.
        let scratch = std::env::temp_dir().join("ae-wpt-corpus-root");
        let suite = scratch.join("css/css-shadow");
        std::fs::create_dir_all(scratch.join("resources"))?;
        std::fs::create_dir_all(&suite)?;
        std::fs::write(scratch.join(HARNESS_ANCHOR), "// harness")?;

        assert_eq!(corpus_root(&suite), scratch);
        // A single file resolves through its directory.
        let file = suite.join("case.html");
        std::fs::write(&file, "<!doctype html>")?;
        assert_eq!(corpus_root(&file), scratch);

        // Without any harness resource the suite directory stays the boundary.
        let orphan = std::env::temp_dir().join("ae-wpt-corpus-root-orphan/suite");
        std::fs::create_dir_all(&orphan)?;
        assert_eq!(corpus_root(&orphan), orphan);

        std::fs::remove_dir_all(&scratch)?;
        std::fs::remove_dir_all(std::env::temp_dir().join("ae-wpt-corpus-root-orphan"))?;
        Ok(())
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
        assert!(is_harness_resource(Path::new(
            "/corpus/resources/testdriver.js"
        )));
        assert!(is_harness_resource(Path::new(
            "/corpus/resources/testdriver-vendor.js"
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
        assert!(!markup.contains("assert_true(true)"));
        // Placeholder `<script>` elements stay in place so `childNodes` indices
        // match the parsed HTML document; only classic script bodies are emptied.
        assert!(markup.contains("<script src=\"/resources/testharness.js\"></script>"));
        assert!(markup.contains("<SCRIPT"));
        assert!(markup.contains("type=\"text/javascript\""));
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
        let files = vec![FileResult {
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
        }];
        let report = RunReport {
            tests: "corpus".to_owned(),
            filter: Some("nodes".to_owned()),
            limit: Some(2),
            directories: directory_counts(&files),
            files,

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
            "\"directories\"",
            "\"missing_apis\"",
            "\"Text\"",
        ] {
            assert!(first.contains(needle), "missing {needle} in\n{first}");
        }
        // The directory projection mirrors the file rows.
        assert!(first.contains("\".\": {"), "root directory counts");
        assert_eq!(
            report.directories.get("."),
            Some(&DirectoryCounts {
                files: 1,
                subtests: 2,
                pass: 1,
                fail: 1,
                error: 0,
                unsupported: 0,
            })
        );
    }

    /// Runs `source` through the same prelude, pump, and finish path as a real
    /// test file, so async-harness behavior is testable without a fixture.
    // Requires `WindowProxy` / `ae_gc::cage` (`PROT_NONE` `mmap`), which Miri does not support.
    #[cfg(not(miri))]
    fn run_inline_harness(source: &str) -> Result<Vec<SubtestResult>, String> {
        let mut window =
            WindowProxy::with_config(GcConfig::default()).map_err(|error| error.to_string())?;
        window.install_dom().map_err(|error| error.to_string())?;
        evaluate(&mut window, HARNESS_PRELUDE)?;
        evaluate(&mut window, "__wpt.file = \"inline\";")?;
        evaluate(&mut window, source)?;
        let mut harness_rows = Vec::new();
        pump_async_steps(&mut window, &mut harness_rows, None);
        evaluate(&mut window, "__wpt.finish()")?;
        let json = evaluate(&mut window, "JSON.stringify(__wpt.results)")?;
        let mut rows = parse_results(&json)?;
        rows.extend(harness_rows);
        Ok(rows)
    }

    #[cfg(not(miri))]
    #[test]
    fn async_tests_run_zero_delay_steps_in_registration_order() -> Result<(), String> {
        let rows = run_inline_harness(
            r#"
            var order = [];
            async_test(function (t) {
              t.step_timeout(function () {
                order.push("one");
              }, 0);
              t.step_timeout(function () {
                order.push("two");
                assert_array_equals(order, ["one", "two"]);
                t.done();
              });
            }, "async: zero delay steps");
            "#,
        )?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "async: zero delay steps");
        assert_eq!(rows[0].status, SubtestStatus::Pass);
        assert_eq!(rows[0].message, "");
        Ok(())
    }

    /// Spec: WHATWG HTML, "update the rendering" step 1. The harness pumps a
    /// frame after the file's scripts and before the async step queue, so a
    /// callback that schedules a zero-delay step is observed first and a
    /// `promise_test` that awaits a frame settles.
    #[cfg(not(miri))]
    #[test]
    fn animation_frames_pump_before_the_async_step_queue() -> Result<(), String> {
        let rows = run_inline_harness(
            r#"
            var order = [];
            async_test(function (t) {
              requestAnimationFrame(function (now) {
                order.push("frame:" + (now > 0));
                t.step_timeout(function () {
                  order.push("step");
                  assert_array_equals(order, ["frame:true", "step"]);
                  t.done();
                }, 0);
              });
            }, "frame callback runs before the queued step");
            promise_test(function () {
              return new Promise(function (resolve) {
                requestAnimationFrame(function (now) { resolve(now); });
              }).then(function (now) {
                assert_true(now > 0, "the frame timestamp comes from the virtual clock");
              });
            }, "promise_test can await a frame");
            "#,
        )?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "frame callback runs before the queued step");
        assert_eq!(rows[0].status, SubtestStatus::Pass, "{}", rows[0].message);
        assert_eq!(rows[1].name, "promise_test can await a frame");
        assert_eq!(rows[1].status, SubtestStatus::Pass, "{}", rows[1].message);
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn async_tests_run_positive_delays_on_the_virtual_clock() -> Result<(), String> {
        let rows = run_inline_harness(
            r#"
            var order = [];
            async_test(function (t) {
              t.step_timeout(function () {
                order.push("late");
                assert_array_equals(order, ["early", "late"]);
                t.done();
              }, 20);
              t.step_timeout(function () {
                order.push("early");
              }, 5);
            }, "async: positive delays");
            "#,
        )?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "async: positive delays");
        assert_eq!(rows[0].status, SubtestStatus::Pass);
        assert_eq!(rows[0].message, "");
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn global_timers_run_with_arguments_and_window_this() -> Result<(), String> {
        let rows = run_inline_harness(
            r#"
            async_test(function (t) {
              setTimeout(function (a, b) {
                assert_true(this === window);
                assert_equals(a, 1);
                assert_equals(b, "two");
                t.done();
              }, 1, 1, "two");
            }, "setTimeout arguments");
            "#,
        )?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, SubtestStatus::Pass);
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn clear_timeout_cancels_a_pending_callback() -> Result<(), String> {
        let rows = run_inline_harness(
            r#"
            async_test(function (t) {
              var cancelled = false;
              var id = setTimeout(function () { cancelled = true; }, 1);
              clearTimeout(id);
              setTimeout(function () {
                assert_false(cancelled);
                t.done();
              }, 2);
            }, "clearTimeout");
            "#,
        )?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, SubtestStatus::Pass);
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn async_tests_that_never_settle_fail() -> Result<(), String> {
        let rows = run_inline_harness(
            r#"async_test(function (t) { assert_true(true); }, "async: pending");"#,
        )?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, SubtestStatus::Fail);
        assert!(
            rows[0].message.contains("did not settle"),
            "pending async row must say so: {}",
            rows[0].message
        );
        assert_eq!(rows[0].error_name, "AssertionError");
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn async_step_failures_and_step_func_done_settle_the_row() -> Result<(), String> {
        let failing = run_inline_harness(
            r#"
            async_test(function (t) {
              t.step_timeout(function () {
                assert_equals(1, 2);
                t.done();
              }, 0);
            }, "async: failing step");
            "#,
        )?;
        assert_eq!(failing.len(), 1);
        assert_eq!(failing[0].status, SubtestStatus::Fail);
        assert!(
            failing[0].message.contains("expected 2 but got 1"),
            "unexpected message: {}",
            failing[0].message
        );

        let passing = run_inline_harness(
            r#"
            async_test(function (t) {
              t.step_timeout(t.step_func_done(function () {
                assert_true(true);
              }), 0);
            }, "async: step_func_done");
            "#,
        )?;
        assert_eq!(passing.len(), 1);
        assert_eq!(passing[0].status, SubtestStatus::Pass);
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn steps_queued_after_settlement_are_discarded_visibly() -> Result<(), String> {
        let rows = run_inline_harness(
            r#"
            async_test(function (t) {
              t.done();
              t.step_timeout(function () {
                assert_unreached("a late step must not run");
              }, 0);
            }, "async: late step");
            "#,
        )?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].status, SubtestStatus::Pass);
        assert_eq!(rows[1].status, SubtestStatus::Error);
        assert_eq!(rows[1].name, "step_timeout(async: late step)");
        assert!(
            rows[1].message.contains("discarded"),
            "unexpected message: {}",
            rows[1].message
        );
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn global_step_timeout_runs_steps_and_reports_its_failures() -> Result<(), String> {
        let quiet = run_inline_harness(
            r"
            var ran = false;
            step_timeout(function () { ran = true; }, 0);
            assert_true(ran === false);
            ",
        )?;
        assert!(quiet.is_empty(), "a clean global step adds no row");

        let failing =
            run_inline_harness(r#"step_timeout(function () { throw new Error("boom"); }, 0);"#)?;
        assert_eq!(failing.len(), 1);
        assert_eq!(failing[0].status, SubtestStatus::Fail);
        assert_eq!(failing[0].name, "step_timeout()");
        assert!(
            failing[0].message.contains("boom"),
            "unexpected message: {}",
            failing[0].message
        );

        // A positive delay reaches the realm's timer queue, which the pump
        // advances; a clean step adds no row and the global step still runs.
        let delayed = run_inline_harness(r"step_timeout(function () {}, 5);")?;
        assert!(
            delayed.is_empty(),
            "a clean delayed global step adds no row: {delayed:?}"
        );
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn a_runaway_step_chain_becomes_one_harness_error() -> Result<(), String> {
        let rows = run_inline_harness(
            r#"
            __wpt.stepLimit = 5;
            async_test(function (t) {
              function again() { t.step_timeout(again, 0); }
              again();
            }, "async: runaway chain");
            "#,
        )?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "async: runaway chain");
        assert_eq!(rows[0].status, SubtestStatus::Fail);
        assert_eq!(rows[1].name, "async step queue");
        assert_eq!(rows[1].status, SubtestStatus::Error);
        assert!(
            rows[1].message.contains("exceeded 5 steps"),
            "unexpected message: {}",
            rows[1].message
        );
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn corpus_fetch_uses_the_test_directory_and_real_responses()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = fixtures_root()?.canonicalize()?;
        let path = root.join("nested/deep-src.html");
        let mut result = empty_file_result();
        let mut window = open_window(&mut result, &path, &root, INSTRUCTION_FUEL)
            .ok_or("window setup failed")?;
        evaluate(
            &mut window,
            r"
            var fetched = [];
            fetch('../support/helper.js?version=1').then(function (response) {
                fetched.push(response instanceof Response, response.status);
                return response.text();
            }).then(function (text) { fetched.push(text.length > 0); });
        ",
        )?;
        assert_eq!(evaluate(&mut window, "fetched.join(',')")?, "true,200,true");
        evaluate(
            &mut window,
            "fetch('/missing').then(r => fetched.push(r.status))",
        )?;
        assert_eq!(evaluate(&mut window, "fetched.pop()")?, "404");
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn external_scripts_load_from_the_corpus() -> Result<(), Box<dyn std::error::Error>> {
        let report = run(&RunOptions {
            tests: fixtures_root()?,
            ..RunOptions::default()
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

    #[cfg(not(miri))]
    #[test]
    fn external_script_guard_refuses_escapes_and_remote_includes()
    -> Result<(), Box<dyn std::error::Error>> {
        let report = run(&RunOptions {
            tests: fixtures_root()?,
            ..RunOptions::default()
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
            ..RunOptions::default()
        })?;
        assert_eq!(report_json(&report), report_json(&repeat));

        // A relative --tests path canonicalises to the same corpus root and the
        // same document-order plan.
        let relative = run(&RunOptions {
            tests: PathBuf::from("tests/fixtures/wpt-dom-external"),
            ..RunOptions::default()
        })?;
        assert_eq!(relative.files, report.files);
        assert_eq!(relative.totals, report.totals);
        Ok(())
    }

    #[cfg(not(miri))]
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
            "function step_timeout(",
            "step_timeout: function (func, timeout)",
            "function setup(",
            "function done(",
            "function assert_true(",
            "function assert_false(",
            "function assert_equals(",
            "function assert_not_equals(",
            "function assert_array_equals(",
            "function assert_throws_js(",
            "function assert_throws_exactly(",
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
            "state.pump",
            "state.stepLimit",
            "window.step_timeout = step_timeout",
            "window.test = test",
            "window.assert_equals = assert_equals",
            "window.assert_throws_exactly = assert_throws_exactly",
            "window.assert_throws_dom = assert_throws_dom",
            "window.test_driver = test_driver",
            "window.test_driver_internal = test_driver_internal",
            "function unsupported_hook(",
            "function test_driver_call(",
            "bless: function (description, callback)",
            "click: function (element)",
            "send_keys: function (element, keys)",
            "get_computed_label: function (element)",
            "get_computed_role: function (element)",
        ] {
            assert!(
                HARNESS_PRELUDE.contains(symbol),
                "prelude is missing {symbol}"
            );
        }
    }

    /// Runs `source` as one test file's scripts through the real bridge and the
    /// committed prelude, returning the parsed subtest rows.
    ///
    /// Mirrors [`run_file`] without a document file: empty skeleton, prelude,
    /// scripts, finish, results. A script that escapes with an uncaught exception
    /// is reported the way [`evaluate_blocks`] reports it, so a test body cannot
    /// fail silently.
    #[cfg(not(miri))]
    fn run_scripts(source: &str) -> Result<Vec<SubtestResult>, String> {
        let mut window = WindowProxy::with_config(gc_config())
            .map_err(|error| format!("realm could not be created: {error}"))?;
        window.set_instruction_fuel(INSTRUCTION_FUEL);
        window
            .install_dom()
            .map_err(|error| format!("DOM bridge could not be installed: {error}"))?;
        evaluate(&mut window, HARNESS_PRELUDE)?;
        evaluate(&mut window, "__wpt.file = \"harness-test\";")?;
        if let Err(error) = window.eval(source) {
            let (name, message) = vm_error_parts(&error);
            return Err(format!("script threw: {name}: {message}"));
        }
        evaluate(&mut window, "__wpt.finish()")?;
        parse_results(&evaluate(&mut window, "JSON.stringify(__wpt.results)")?)
    }

    #[cfg(not(miri))]
    #[test]
    fn named_frame_exposes_the_realms_intrinsics() -> Result<(), Box<dyn std::error::Error>> {
        // Spec: WHATWG HTML §7.3.3: a named `iframe` resolves to a nested
        // browsing context, not to the element. Cross-realm tests then read
        // `name.Object` / `name.TypeError`; this realm is the engine's only one,
        // so the view delegates to it.
        let mut window = WindowProxy::with_config(gc_config())
            .map_err(|error| format!("realm could not be created: {error}"))?;
        window.set_instruction_fuel(INSTRUCTION_FUEL);
        window
            .install_dom()
            .map_err(|error| format!("DOM bridge could not be installed: {error}"))?;
        window
            .set_document_html(
                r#"<iframe name="child"></iframe><div id="box" name="boxName"></div>"#,
            )
            .map_err(|error| format!("document could not be set: {error}"))?;
        publish_named_elements(&mut window);
        let answer = evaluate(
            &mut window,
            "child.Object === Object && child.TypeError === TypeError && child.document === document",
        )?;
        assert_eq!(answer, "true");
        // A named element that is not a nested context is the element itself.
        assert_eq!(evaluate(&mut window, "boxName.nodeName")?, "DIV");
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn step_func_runs_the_callback_with_the_test_as_this() -> Result<(), Box<dyn std::error::Error>>
    {
        // Spec: testharness.js `Test.prototype.step_func(func, this_obj)` binds
        // `this_obj`, defaulting to the test. Event-listener tests rely on it:
        // the wrapper is handed to `addEventListener`, so the harness must not
        // inherit the listener's `this` (the event target).
        let rows = run_scripts(
            r#"
async_test(function () {
  var test = this;
  var handler = this.step_func(function () { assert_equals(this, test, "step_func this"); });
  handler.call({ foreign: true });
  var last = this.step_func_done(function () { assert_equals(this, test, "step_func_done this"); });
  last.call({ foreign: true });
}, "bound this");
"#,
        )?;
        let row = single_row(&rows);
        assert_eq!(row.status, SubtestStatus::Pass, "{row:?}");
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn async_test_without_a_body_waits_for_its_first_step() -> Result<(), Box<dyn std::error::Error>>
    {
        // `async_test()` with no arguments is the same shape as
        // `async_test(name)`: the body arrives through `t.step`.
        let rows = run_scripts(
            r"
var t = async_test();
t.step(function () {
  assert_true(true);
  t.done();
});
",
        )?;
        let row = single_row(&rows);
        assert_eq!(row.status, SubtestStatus::Pass, "{row:?}");
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn event_watcher_resolves_after_the_waited_sequence() -> Result<(), Box<dyn std::error::Error>>
    {
        // Spec: testharness.js `EventWatcher`. The sequence is resolved by the
        // dispatched events, in order; `record: 'all'` returns every one of them.
        let rows = run_scripts(
            r#"
promise_test(function (t) {
  var target = document.createElement("div");
  document.body.appendChild(target);
  var watcher = new EventWatcher(t, target, ["animationstart", "animationend"]);
  var waiting = watcher.wait_for(["animationstart", "animationend"], { record: "all" });
  target.dispatchEvent(new Event("animationstart"));
  target.dispatchEvent(new Event("animationend"));
  return waiting.then(function (events) {
    assert_equals(events.length, 2);
    assert_equals(events[0].type, "animationstart");
    assert_equals(events[1].type, "animationend");
    watcher.stop_watching();
  });
}, "watcher");
"#,
        )?;
        let row = single_row(&rows);
        assert_eq!(row.status, SubtestStatus::Pass, "{row:?}");
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn generate_tests_registers_one_test_per_entry() -> Result<(), Box<dyn std::error::Error>> {
        // Entries are `[name, ...arguments]` and the body is applied to them
        // with the test as `this`; a body that returns a value must still pass.
        let rows = run_scripts(
            r#"
generate_tests(function (left, right) {
  assert_equals(this.name.indexOf("->") > -1, true);
  return left + right;
}, [
  ["first->adds", 1, 2],
  ["second->adds", 2, 2],
]);
"#,
        )?;
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].name, "first->adds");
        assert_eq!(rows[1].name, "second->adds");
        assert!(
            rows.iter().all(|row| row.status == SubtestStatus::Pass),
            "{rows:?}"
        );
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn format_value_describes_an_error_instead_of_printing_braces()
    -> Result<(), Box<dyn std::error::Error>> {
        // `assert_throws_js` reports the caught value through `format_value`;
        // an error object has no own enumerable keys and used to print `{}`.
        let rows = run_scripts(
            r#"
test(function () {
  assert_equals(format_value(new TypeError("boom")), "TypeError: boom");
  assert_equals(format_value(new Error()), "Error");
  assert_equals(format_value({ message: "plain" }), "{message: \"plain\"}");
  assert_equals(format_value({ name: "DOMException", message: "nope" }), "DOMException: nope");
}, "format");
"#,
        )?;
        let row = single_row(&rows);
        assert_eq!(row.status, SubtestStatus::Pass, "{row:?}");
        Ok(())
    }

    /// One realm with `markup` loaded, ready for frame tests.
    ///
    /// Spec: WHATWG HTML §4.8.5 — the runner attaches nested documents after the
    /// document is parsed and after every script block, so a test can read
    /// `contentDocument` in its first block.
    #[cfg(not(miri))]
    fn frame_realm(markup: &str) -> Result<WindowProxy, Box<dyn std::error::Error>> {
        let mut window = WindowProxy::with_config(gc_config())
            .map_err(|error| format!("realm could not be created: {error}"))?;
        window.set_instruction_fuel(INSTRUCTION_FUEL);
        window
            .install_dom()
            .map_err(|error| format!("DOM bridge could not be installed: {error}"))?;
        window
            .set_document_html(markup)
            .map_err(|error| format!("document could not be set: {error}"))?;
        evaluate(&mut window, HARNESS_PRELUDE)?;
        Ok(window)
    }

    #[cfg(not(miri))]
    fn sync_frames(window: &mut WindowProxy, root: &Path) {
        let loaded = attach_nested_frames(window, root, root);
        finish_frame_navigation(window, &loaded);
    }

    #[cfg(not(miri))]
    #[test]
    fn frame_srcdoc_attaches_a_real_child_document() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join("ae-wpt-frame-srcdoc");
        std::fs::create_dir_all(&root)?;
        let mut window =
            frame_realm("<!doctype html><iframe id=f srcdoc=\"<p id=x>hello</p>\"></iframe>")?;
        sync_frames(&mut window, &root);
        let seen = evaluate(
            &mut window,
            "(function(){var f=document.getElementById('f');\
             return [f.contentDocument !== null,\
             f.contentDocument.getElementById('x').textContent,\
             f.contentWindow.document === f.contentDocument,\
             typeof f.contentWindow.Object].join();})()",
        )?;
        assert_eq!(seen, "true,hello,true,function");
        // A second sync over an unchanged source must not attach again.
        sync_frames(&mut window, &root);
        assert!(window.has_nested_source(slot_of(&window, "f")?, "srcdoc\0<p id=x>hello</p>"));
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn frame_without_a_source_still_gets_the_empty_document()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join("ae-wpt-frame-blank");
        std::fs::create_dir_all(&root)?;
        let mut window = frame_realm("<!doctype html><iframe id=f></iframe>")?;
        sync_frames(&mut window, &root);
        let seen = evaluate(
            &mut window,
            "(function(){var f=document.getElementById('f');\
             return [f.contentDocument.body.tagName, window.frames.length].join();})()",
        )?;
        assert_eq!(seen, "BODY,1");
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn frame_src_reads_the_corpus_file() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join("ae-wpt-frame-src");
        std::fs::create_dir_all(root.join("resources"))?;
        std::fs::write(
            root.join("resources/child.html"),
            "<!doctype html><p id=from-file>loaded</p>",
        )?;
        let mut window =
            frame_realm("<!doctype html><iframe id=f src=\"/resources/child.html\"></iframe>")?;
        sync_frames(&mut window, &root);
        let text = evaluate(
            &mut window,
            "document.getElementById('f').contentDocument.getElementById('from-file').textContent",
        )?;
        assert_eq!(text, "loaded");
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn frame_post_message_reaches_the_child_onmessage() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join("ae-wpt-frame-postmessage");
        std::fs::create_dir_all(&root)?;
        let mut window = frame_realm("<!doctype html><iframe id=f></iframe>")?;
        sync_frames(&mut window, &root);
        evaluate(
            &mut window,
            "window.seen = null; document.getElementById('f').contentWindow.onmessage =\
             function (e) { window.seen = e.data; };",
        )?;
        evaluate(
            &mut window,
            "document.getElementById('f').contentWindow.postMessage('ping', '*')",
        )?;
        // No row is pending, so the pump returns before the timer queue: drive the
        // delivery deadline directly.
        if let Ok(Some(deadline)) = window.next_timer_deadline() {
            let _ = window.run_due_timers(deadline);
        }
        assert_eq!(evaluate(&mut window, "String(window.seen)")?, "ping");
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn frame_location_navigation_reloads_the_document() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join("ae-wpt-frame-nav");
        std::fs::create_dir_all(root.join("resources"))?;
        std::fs::write(
            root.join("resources/other.html"),
            "<!doctype html><p id=other>second</p>",
        )?;
        let mut window =
            frame_realm("<!doctype html><iframe id=f srcdoc=\"<p>first</p>\"></iframe>")?;
        sync_frames(&mut window, &root);
        evaluate(
            &mut window,
            "document.getElementById('f').contentWindow.location.href = '/resources/other.html'",
        )?;
        sync_frames(&mut window, &root);
        let text = evaluate(
            &mut window,
            "String(document.getElementById('f').contentDocument.getElementById('other').textContent)",
        )?;
        assert_eq!(text, "second");
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn frame_view_is_decorated_once() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join("ae-wpt-frame-once");
        std::fs::create_dir_all(&root)?;
        let mut window = frame_realm("<!doctype html><iframe id=f></iframe>")?;
        sync_frames(&mut window, &root);
        // A second sync must not replace the view's own `postMessage` (a re-run
        // over a static fixture would otherwise throw away a test's wiring).
        let seen = evaluate(
            &mut window,
            "(function(){var w=document.getElementById('f').contentWindow;\
             var first=w.postMessage; window.__wpt.syncFrames();\
             return [first === w.postMessage, typeof w.__wptFrame].join();})()",
        )?;
        assert_eq!(seen, "true,boolean");
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[cfg(not(miri))]
    fn slot_of(window: &WindowProxy, id: &str) -> Result<ae_base::NodeSlot, String> {
        let document = window.document().ok_or("no document")?;
        let root = document.root();
        let mut found = None;
        document
            .visit_shadow_including_elements(|slot, _| {
                if document.attribute(slot, "id")? == Some(id) {
                    found = Some(slot);
                }
                Ok(())
            })
            .map_err(|error| error.to_string())?;
        let _ = root;
        found.ok_or_else(|| format!("no element with id {id}"))
    }

    #[cfg(not(miri))]
    #[test]
    fn fuel_exhaustion_retries_once_at_a_bigger_budget() -> Result<(), Box<dyn std::error::Error>> {
        // A file cut off by the budget is not a conformance failure: the replay
        // runs at 8x and records that it escalated.
        let root = std::env::temp_dir().join("ae-wpt-fuel-escalation");
        std::fs::create_dir_all(&root)?;
        let file = root.join("loop.any.js");
        std::fs::write(
            &file,
            "test(function () { var n = 0; for (var i = 0; i < 900000; i++) { n += i; } assert_true(n > 0); }, \"loop\");\n",
        )?;
        let tight = run_file_with_fuel(&file, "loop.any.js", &root, 10_000, None);
        assert!(
            tight
                .subtests
                .iter()
                .any(|row| row.message.contains("instruction fuel exhausted")),
            "{tight:?}"
        );
        // The escalation replays from the starting budget, so the same file with a
        // budget that is already large enough passes and never escalates.
        let roomy = run_file_with_fuel(&file, "loop.any.js", &root, 50_000_000, None);
        assert!(
            roomy
                .subtests
                .iter()
                .all(|row| !row.message.contains("fuel exhausted")),
            "{roomy:?}"
        );
        assert!(
            roomy
                .notes
                .iter()
                .all(|note| !note.starts_with("fuel-escalated"))
        );
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[cfg(not(miri))]
    fn single_row(rows: &[SubtestResult]) -> &SubtestResult {
        assert_eq!(rows.len(), 1, "expected one subtest row: {rows:?}");
        &rows[0]
    }

    #[cfg(not(miri))]
    #[test]
    fn test_driver_click_dispatches_one_bubbling_click_event()
    -> Result<(), Box<dyn std::error::Error>> {
        let rows = run_scripts(
            r#"
test(function () {
  var host = document.createElement("div");
  document.body.appendChild(host);
  var seen = [];
  var record = null;
  document.addEventListener("click", function (event) {
    seen.push("document");
    record = event;
  });
  host.addEventListener("click", function (event) {
    seen.push("host");
    event.preventDefault();
  });
  var result = test_driver.click(host);
  assert_array_equals(seen, ["host", "document"], "capture order is target then root");
  assert_true(record !== null, "the click reached the document listener");
  assert_equals(record.type, "click");
  assert_equals(record.target, host);
  assert_true(record.bubbles, "click bubbles");
  assert_true(record.cancelable, "click is cancelable");
  assert_true(record.defaultPrevented, "preventDefault is honored");
  assert_false(record.isTrusted, "the bridge dispatches, it does not inject input");
  assert_true(result !== undefined && typeof result.then === "function", "the driver contract is asynchronous");
}, "test_driver.click dispatches one bubbled click at the element");
"#,
        )?;
        let row = single_row(&rows);
        assert_eq!(row.status, SubtestStatus::Pass, "{row:?}");
        assert_eq!(row.message, "");
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn test_driver_click_requires_an_element() -> Result<(), Box<dyn std::error::Error>> {
        let rows = run_scripts(
            r#"
test(function () {
  test_driver.click(null);
}, "a null target is a programming error, not an absent capability");
test(function () {
  test_driver.click({ nodeType: 1 });
}, "an object that only looks like a node is rejected");
"#,
        )?;
        assert_eq!(rows.len(), 2, "{rows:?}");
        for row in &rows {
            assert_eq!(row.status, SubtestStatus::Fail, "{row:?}");
            assert_eq!(row.error_name, "TypeError");
            assert!(
                row.message
                    .contains("test_driver.click requires an Element"),
                "{row:?}"
            );
        }
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn computed_roles_and_labels_use_document_tree_semantics()
    -> Result<(), Box<dyn std::error::Error>> {
        let rows = run_scripts(
            r#"
promise_test(function () {
  var label = document.createElement("span");
  label.id = "shared-label";
  label.style.display = "contents";
  label.appendChild(document.createTextNode("shared"));
  var button = document.createElement("button");
  button.style.display = "contents";
  button.setAttribute("aria-labelledby", "shared-label");
  var heading = document.createElement("h3");
  heading.style.display = "contents";
  heading.appendChild(document.createTextNode("heading name"));
  var row = document.createElement("tr");
  row.style.display = "contents";
  var gridCell = document.createElement("div");
  gridCell.setAttribute("role", "gridcell");
  gridCell.style.display = "contents";
  document.body.appendChild(label);
  document.body.appendChild(button);
  document.body.appendChild(heading);
  document.body.appendChild(row);
  document.body.appendChild(gridCell);
  return test_driver.get_computed_label(button).then(function (value) {
    assert_equals(value, "shared", "aria-labelledby uses a display:contents source");
    return test_driver.get_computed_role(button);
  }).then(function (value) {
    assert_equals(value, "button", "button role survives display:contents");
    return test_driver.get_computed_label(heading);
  }).then(function (value) {
    assert_equals(value, "heading name", "headings are named from contents");
    return test_driver.get_computed_role(row);
  }).then(function (value) {
    assert_equals(value, "row", "tr keeps its implicit row role");
    return test_driver.get_computed_role(gridCell);
  }).then(function (value) {
    assert_equals(value, "gridcell", "explicit ARIA role wins");
  });
}, "computed roles and labels use document-tree semantics");
"#,
        )?;
        let row = single_row(&rows);
        assert_eq!(row.status, SubtestStatus::Pass, "{row:?}");
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn absent_test_driver_hooks_are_unsupported_and_named() -> Result<(), Box<dyn std::error::Error>>
    {
        let rows = run_scripts(
            r#"
test(function () {
  test_driver.send_keys(document.createElement("input"), "abc");
}, "send_keys needs focused key input");
"#,
        )?;
        assert_eq!(rows.len(), 1, "{rows:?}");
        let expected = ["test_driver_internal.send_keys"];
        for (row, name) in rows.iter().zip(expected) {
            assert_eq!(row.status, SubtestStatus::Unsupported, "{row:?}");
            assert_eq!(row.error_name, "TypeError");
            assert_eq!(
                missing_api_name(&row.message),
                Some(name.to_owned()),
                "{row:?}"
            );
        }
        let file = FileResult {
            path: "fixture.html".to_owned(),
            executed_scripts: 1,
            executed_externals: 0,
            externals: Vec::new(),
            notes: Vec::new(),
            subtests: rows.clone(),
        };
        let apis = collect_missing_apis(&[file]);
        let names: Vec<&str> = apis.iter().map(|api| api.name.as_str()).collect();
        assert_eq!(names, expected.to_vec(), "every absent hook is reported");
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn a_host_installed_test_driver_internal_is_honored() -> Result<(), Box<dyn std::error::Error>>
    {
        let rows = run_scripts(
            r#"
test_driver_internal.get_computed_label = function (element) {
  return element.textContent;
};
test_driver_internal.get_computed_role = function (element) {
  return element.getAttribute("role");
};
test_driver_internal.send_keys = function (element, keys) {
  element.setAttribute("data-keys", keys);
};
promise_test(function () {
  var button = document.createElement("button");
  button.setAttribute("role", "button");
  button.appendChild(document.createTextNode("Save"));
  return test_driver.get_computed_label(button).then(function (label) {
    assert_equals(label, "Save");
    return test_driver.get_computed_role(button);
  }).then(function (role) {
    assert_equals(role, "button");
    return test_driver.send_keys(button, "abc");
  }).then(function () {
    assert_equals(button.getAttribute("data-keys"), "abc");
  });
}, "the delegate resolves the installed hook at call time");
"#,
        )?;
        let row = single_row(&rows);
        assert_eq!(row.status, SubtestStatus::Pass, "{row:?}");
        Ok(())
    }

    fn file_with(path: &str, statuses: &[SubtestStatus]) -> FileResult {
        FileResult {
            path: path.to_owned(),
            executed_scripts: 1,
            executed_externals: 0,
            externals: Vec::new(),
            notes: Vec::new(),
            subtests: statuses
                .iter()
                .enumerate()
                .map(|(index, status)| subtest(&format!("case {index}"), *status, ""))
                .collect(),
        }
    }

    fn counts(
        files: usize,
        subtests: usize,
        pass: usize,
        fail: usize,
        error: usize,
        unsupported: usize,
    ) -> DirectoryCounts {
        DirectoryCounts {
            files,
            subtests,
            pass,
            fail,
            error,
            unsupported,
        }
    }

    #[test]
    fn directory_counts_group_files_by_parent_directory() {
        let files = vec![
            file_with(
                "dom/nodes/attributes.html",
                &[
                    SubtestStatus::Pass,
                    SubtestStatus::Pass,
                    SubtestStatus::Fail,
                ],
            ),
            file_with("dom/nodes/fragments.any.js", &[SubtestStatus::Unsupported]),
            file_with("dom/events/click.html", &[SubtestStatus::Error]),
            file_with("root.html", &[SubtestStatus::Pass]),
            file_with("no-subtests.html", &[]),
        ];
        let directories = directory_counts(&files);
        assert_eq!(
            directories.keys().cloned().collect::<Vec<_>>(),
            vec![
                ".".to_owned(),
                "dom/events".to_owned(),
                "dom/nodes".to_owned()
            ]
        );
        assert_eq!(directories["."], counts(2, 1, 1, 0, 0, 0));
        assert_eq!(directories["dom/events"], counts(1, 1, 0, 0, 1, 0));
        assert_eq!(directories["dom/nodes"], counts(2, 4, 2, 1, 0, 1));
        for value in directories.values() {
            assert!(value.is_consistent(), "inconsistent counts: {value:?}");
        }
        // A file with no subtests still counts toward its directory's file row.
        assert_eq!(directories["."].files, 2);
    }

    const BASELINE: &str = r#"{
  "schema": 1,
  "harness": "aux-engine/wpt-dom-testharness",
  "directories": {
    ".": {"files": 1, "subtests": 3, "pass": 2, "fail": 1, "error": 0, "unsupported": 0},
    "dom/nodes": {"files": 2, "subtests": 5, "pass": 3, "fail": 1, "error": 0, "unsupported": 1}
  }
}"#;

    #[test]
    fn baseline_json_round_trips_and_is_deterministic() -> Result<(), Box<dyn std::error::Error>> {
        let directories = BTreeMap::from([
            (".".to_owned(), counts(1, 3, 2, 1, 0, 0)),
            ("dom/nodes".to_owned(), counts(2, 5, 3, 1, 0, 1)),
        ]);
        let first = baseline_json(&directories);
        assert_eq!(first, baseline_json(&directories));
        assert!(first.ends_with("}\n"));
        assert!(first.contains("\"schema\": 1"));
        assert!(first.contains("\"harness\": \"aux-engine/wpt-dom-testharness\""));
        let parsed = parse_baseline(&first)?;
        assert_eq!(parsed.directories, directories);
        assert_eq!(parsed.directories["dom/nodes"].unsupported, 1);
        Ok(())
    }

    #[test]
    fn rejects_malformed_baselines() {
        for document in [
            "not json",
            "[]",
            r#"{"schema": 2, "harness": "aux-engine/wpt-dom-testharness", "directories": {}}"#,
            r#"{"schema": "1", "directories": {}}"#,
            r#"{"schema": 1, "directories": {}}"#,
            r#"{"schema": 1, "harness": "other", "directories": {}}"#,
            r#"{"schema": 1, "harness": "aux-engine/wpt-dom-testharness"}"#,
            r#"{"schema": 1, "harness": "aux-engine/wpt-dom-testharness", "directories": [], "extra": 1}"#,
            r#"{"schema": 1, "harness": "aux-engine/wpt-dom-testharness", "directories": {"": {"files": 1, "subtests": 0, "pass": 0, "fail": 0, "error": 0, "unsupported": 0}}}"#,
            r#"{"schema": 1, "harness": "aux-engine/wpt-dom-testharness", "directories": {".": {"files": 1, "subtests": 0, "pass": 0, "fail": 0, "error": 0}}}"#,
            r#"{"schema": 1, "harness": "aux-engine/wpt-dom-testharness", "directories": {".": {"files": 1, "subtests": 0, "pass": 0, "fail": 0, "error": 0, "unsupported": 0, "notes": 0}}}"#,
            r#"{"schema": 1, "harness": "aux-engine/wpt-dom-testharness", "directories": {".": {"files": 1, "subtests": 0, "pass": 0, "fail": 0, "error": 0, "unsupported": 0.5}}}"#,
            r#"{"schema": 1, "harness": "aux-engine/wpt-dom-testharness", "directories": {".": {"files": 1, "subtests": 2, "pass": 1, "fail": 0, "error": 0, "unsupported": 0}}}"#,
            r#"{"schema": 1, "harness": "aux-engine/wpt-dom-testharness", "directories": {".": {"files": -1, "subtests": 0, "pass": 0, "fail": 0, "error": 0, "unsupported": 0}}}"#,
            r#"{"schema": 1, "harness": "aux-engine/wpt-dom-testharness", "directories": {".": 7}}"#,
        ] {
            let error = parse_baseline(document).err();
            assert!(
                matches!(error, Some(WptDomError::Baseline(_))),
                "expected a baseline error for {document}, got {error:?}"
            );
        }
        let parsed = parse_baseline(BASELINE);
        assert!(parsed.is_ok(), "the reference baseline must parse");
    }

    #[test]
    fn ratchet_is_clean_for_equal_or_improved_counts() -> Result<(), Box<dyn std::error::Error>> {
        let baseline = parse_baseline(BASELINE)?;
        let current = BTreeMap::from([
            // Equal.
            (".".to_owned(), counts(1, 3, 2, 1, 0, 0)),
            // A failure became a pass; the denominator held.
            ("dom/nodes".to_owned(), counts(2, 5, 4, 0, 0, 1)),
            // A brand new directory is an improvement, never a regression.
            ("dom/events".to_owned(), counts(1, 2, 2, 0, 0, 0)),
        ]);
        let outcome = compare_ratchet(&baseline, &current);
        assert!(outcome.is_clean(), "{outcome:?}");
        assert_eq!(outcome.regressions, []);
        assert_eq!(outcome.violations, []);
        assert_eq!(outcome.baseline, baseline);
        assert_eq!(outcome.current, current);
        Ok(())
    }

    #[test]
    fn ratchet_blocks_pass_drops_missing_directories_and_shrunken_denominators()
    -> Result<(), Box<dyn std::error::Error>> {
        let baseline = parse_baseline(BASELINE)?;
        let current = BTreeMap::from([("dom/nodes".to_owned(), counts(1, 4, 2, 1, 0, 1))]);
        let outcome = compare_ratchet(&baseline, &current);
        assert!(!outcome.is_clean());
        assert_eq!(
            outcome.regressions,
            vec![
                DirectoryRegression {
                    directory: ".".to_owned(),
                    baseline_pass: 2,
                    current_pass: 0,
                },
                DirectoryRegression {
                    directory: "dom/nodes".to_owned(),
                    baseline_pass: 3,
                    current_pass: 2,
                },
            ]
        );
        assert_eq!(
            outcome
                .violations
                .iter()
                .map(|violation| (violation.kind, violation.directory.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("denominator-shrink", "dom/nodes"),
                ("file-count-shrink", "dom/nodes"),
                ("missing-directory", "."),
            ]
        );
        assert_eq!(outcome.violations[0].detail, "subtests shrank from 5 to 4");
        assert_eq!(outcome.violations[1].detail, "files shrank from 2 to 1");
        assert_eq!(
            outcome.violations[2].detail,
            "baseline directory with 1 files and 3 subtests is absent"
        );
        Ok(())
    }

    #[test]
    fn ratchet_json_reports_blocking_rows_deterministically()
    -> Result<(), Box<dyn std::error::Error>> {
        let baseline = parse_baseline(BASELINE)?;
        let current = BTreeMap::from([("dom/nodes".to_owned(), counts(2, 5, 2, 2, 0, 1))]);
        let outcome = compare_ratchet(&baseline, &current);
        let json = ratchet_json(&outcome);
        assert_eq!(json, ratchet_json(&outcome));
        assert!(json.ends_with("}\n"));
        for needle in [
            "\"schema\": 1",
            "\"clean\": false",
            "\"baseline\"",
            "\"current\"",
            "\"regressions\"",
            "\"directory\": \"dom/nodes\"",
            "\"baseline_pass\": 3",
            "\"current_pass\": 2",
            "\"kind\": \"missing-directory\"",
            "\"detail\": \"baseline directory with 1 files and 3 subtests is absent\"",
        ] {
            assert!(json.contains(needle), "missing {needle} in\n{json}");
        }

        let clean = compare_ratchet(&baseline, &baseline.directories);
        let clean_json = ratchet_json(&clean);
        assert!(clean_json.contains("\"clean\": true"));
        assert!(clean_json.contains("\"regressions\": []"));
        assert!(clean_json.contains("\"violations\": []"));
        Ok(())
    }
}
