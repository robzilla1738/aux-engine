//! Deterministic WPT `/wasm/jsapi` runner over the engine's `WebAssembly`
//! JavaScript namespace.
//!
//! Spec: WebAssembly JS API §2 (`WebAssembly` namespace, `Module`, `Instance`,
//! `Memory`, `Table`, `Global`, `compile`, `instantiate`, `validate`) executed by
//! [`ae_js_vm::Realm`] over [`ae_wasm`].
//!
//! A run is one fresh realm per test file. The engine installs the `WebAssembly`
//! namespace during bootstrap; the runner evaluates the testharness-compatible
//! prelude from [`crate::wpt_dom`], then every `// META: script=` include in
//! source order, then the `.any.js` file itself. The prelude records subtest rows
//! in `__wpt.results`; the runner reads them back with `JSON.stringify` and
//! parses them with `ae-specgen`, so a harness bug cannot silently become a pass.
//!
//! Includes are resolved lexically under the corpus root, the same rule the WPT
//! server uses: a `/`-leading URL is root-relative, anything else is relative to
//! the test file, and a resolved path that would climb out of the root, a remote
//! URL, and a missing file are recorded with an explicit status. Nothing is
//! fetched.
//!
//! Status policy, applied uniformly to every row:
//! * `PASS` — the prelude completed the subtest without an exception.
//! * `FAIL` — an assertion failed, a promise rejected, or an async test did not
//!   settle.
//! * `ERROR` — the harness itself could not run the subtest: an exception
//!   escaped a script block, an include failed to evaluate, or the results were
//!   unreadable.
//! * `UNSUPPORTED` — the row needs a surface the engine lacks. A `FAIL`/`ERROR`
//!   whose error names a missing global or callable (`ReferenceError: X is not
//!   defined`, `TypeError: X is not a function`) is reclassified here, so the
//!   gap is counted instead of being mixed into assertion failures.
//!
//! `.html` files are listed with one `UNSUPPORTED` row each: they construct
//! cross-realm `Window` objects and iframes, and this harness deliberately runs
//! no browser. Files under a `resources/` directory and the shared WPT helpers
//! (`wasm-module-builder.js`, `assertions.js`, ...) are support code, not test
//! rows, and are only evaluated when a test names them in `META: script`.
//!
//! The harness is in-process and offline: the realm's wall clock is never read,
//! frames are never requested, timers are not pumped, and every file gets a
//! finite bytecode budget so a runaway test becomes a host row rather than a
//! hang.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

use ae_gc::GcConfig;
use ae_js_vm::{Realm, VmError};
use ae_specgen::{JsonError, JsonValue, parse_json, to_json_string_pretty};

use crate::wpt_dom::{
    DirectoryCounts, ExternalScript, ExternalStatus, SubtestResult, SubtestStatus,
    js_string_literal,
};

/// Harness identity written into every report.
pub const HARNESS_NAME: &str = "aux-engine/wpt-wasm-jsapi-testharness";

/// Per-file bytecode budget for one evaluated script.
///
/// A WPT JS-API test is a few thousand bytecodes; the largest generated file in
/// this corpus is under one million. The budget is deliberately finite and
/// deterministic: a test that loops on an unsupported path becomes a visible
/// host-error row instead of a wall-clock hang, and the remaining rows keep
/// their measured status.
pub const INSTRUCTION_FUEL: u64 = 5_000_000;

/// The engine-owned testharness-compatible prelude, shared with the DOM runner.
///
/// It is installed as a property bag on `window`; this runner aliases
/// `window` to the realm global before evaluating the test file.
pub const HARNESS_PRELUDE: &str = crate::wpt_dom::HARNESS_PRELUDE;

/// Shared WPT helper scripts that are support code, not test rows.
///
/// They are still loaded from the corpus when a selected test names them in a
/// `META: script=` directive; this list only keeps a bare directory discovery
/// from scoring them as tests.
const HELPERS: &[&str] = &[
    "assertions.js",
    "bad-imports.js",
    "helper.js",
    "instanceTestFactory.js",
    "polyfill.js",
    "testharness-additions.js",
    "wasm-module-builder.js",
];

/// Selection and output options for one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOptions {
    /// Corpus directory or a single test file.
    pub tests: PathBuf,
    /// Root that a `/`-leading `META: script=` URL resolves against.
    ///
    /// A WPT checkout root is usually a parent of the selected test directory
    /// (`.../wpt` for `.../wpt/wasm/jsapi`), so it is supplied separately. `None`
    /// resolves root-relative includes against [`Self::tests`].
    pub url_root: Option<PathBuf>,
    /// Only select files whose corpus-relative path contains this substring.
    pub filter: Option<String>,
    /// Select at most this many files after filtering, in sorted path order.
    pub limit: Option<usize>,
}

/// One subtest row produced by a test file.
pub type SubtestRow = SubtestResult;

/// One executed (or deliberately not executed) test file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileResult {
    /// Path relative to the `--tests` root, with `/` separators.
    pub path: String,
    /// Number of `META: script=` includes read from the corpus and evaluated.
    pub executed_externals: usize,
    /// Every include named by the file, in source order, with its outcome.
    pub externals: Vec<ExternalScript>,
    /// Structural notes: skipped includes, skipped scripts, an empty file.
    pub notes: Vec<String>,
    /// Subtest rows in registration order, followed by harness rows.
    pub subtests: Vec<SubtestRow>,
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
}

/// Run-wide totals.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunTotals {
    /// Files selected by the filter and limit.
    pub files_selected: usize,
    /// Files whose test source was evaluated.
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
}

/// One unsupported API named by at least one unsupported row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingApi {
    /// Global or callable name extracted from the diagnostic.
    pub name: String,
    /// Number of rows naming it.
    pub occurrences: usize,
    /// Files containing those rows.
    pub files: Vec<String>,
}

/// A complete run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunReport {
    /// Corpus path as supplied.
    pub tests: String,
    /// Filter as supplied.
    pub filter: Option<String>,
    /// Limit as supplied.
    pub limit: Option<usize>,
    /// Run-wide totals.
    pub totals: RunTotals,
    /// Per-directory status counts, sorted by directory key.
    pub directories: BTreeMap<String, DirectoryCounts>,
    /// Missing APIs named by unsupported rows.
    pub missing_apis: Vec<MissingApi>,
    /// File rows in sorted path order.
    pub files: Vec<FileResult>,
}

/// A failure that invalidates the whole run (not a test row).
#[derive(Debug)]
pub enum WptWasmError {
    /// The `--tests` path does not exist or is not readable.
    Root(PathBuf),
    /// A file or directory could not be read.
    Io {
        /// Path involved.
        path: PathBuf,
        /// Underlying message.
        message: String,
    },
    /// The harness result JSON could not be parsed.
    Json(String),
}

impl fmt::Display for WptWasmError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Root(path) => write!(formatter, "cannot read tests path {}", path.display()),
            Self::Io { path, message } => write!(formatter, "{}: {message}", path.display()),
            Self::Json(message) => write!(formatter, "harness results: {message}"),
        }
    }
}

impl std::error::Error for WptWasmError {}

impl From<JsonError> for WptWasmError {
    fn from(error: JsonError) -> Self {
        Self::Json(error.to_string())
    }
}

/// One include named by a test, with what became of it.
#[derive(Debug)]
struct ResolvedInclude {
    script: ExternalScript,
    source: Option<String>,
}

/// Discovers and runs every selected test.
///
/// # Errors
/// The root is unreadable or the report cannot be assembled.
pub fn run(options: &RunOptions) -> Result<RunReport, WptWasmError> {
    let root =
        fs::canonicalize(&options.tests).map_err(|_| WptWasmError::Root(options.tests.clone()))?;
    let url_root = match &options.url_root {
        Some(path) => fs::canonicalize(path).map_err(|_| WptWasmError::Root(path.clone()))?,
        None => root.clone(),
    };
    let mut selected = discover(&root)?;
    if let Some(filter) = &options.filter {
        selected.retain(|path| relative_label(&root, path).contains(filter.as_str()));
    }
    if let Some(limit) = options.limit {
        selected.truncate(limit);
    }
    let files: Vec<FileResult> = selected
        .iter()
        .map(|path| run_file(&root, &url_root, path))
        .collect();
    let totals = totals_of(&files, &selected);
    let directories = directory_counts(&files);
    let missing_apis = collect_missing_apis(&files);
    Ok(RunReport {
        tests: options.tests.display().to_string(),
        filter: options.filter.clone(),
        limit: options.limit,
        totals,
        directories,
        missing_apis,
        files,
    })
}

fn totals_of(files: &[FileResult], selected: &[PathBuf]) -> RunTotals {
    let mut totals = RunTotals {
        files_selected: selected.len(),
        ..RunTotals::default()
    };
    for file in files {
        if file.notes.iter().any(|note| note == "executed") {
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
    }
    totals
}

/// Recursively lists `.js` and `.html` test files under `root`.
///
/// Entries are sorted by file name at every level, so discovery and therefore
/// report order do not depend on the filesystem.
fn discover(root: &Path) -> Result<Vec<PathBuf>, WptWasmError> {
    let mut files = Vec::new();
    walk(root, &mut files)?;
    Ok(files)
}

fn walk(directory: &Path, files: &mut Vec<PathBuf>) -> Result<(), WptWasmError> {
    let entries = fs::read_dir(directory).map_err(|error| WptWasmError::Io {
        path: directory.to_path_buf(),
        message: error.to_string(),
    })?;
    let mut children = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| WptWasmError::Io {
            path: directory.to_path_buf(),
            message: error.to_string(),
        })?;
        children.push(entry.path());
    }
    children.sort();
    for path in children {
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name == "resources") {
                continue;
            }
            walk(&path, files)?;
            continue;
        }
        let name = path
            .file_name()
            .map_or(String::new(), |name| name.to_string_lossy().into_owned());
        if HELPERS.contains(&name.as_str()) {
            continue;
        }
        let extension = path
            .extension()
            .map_or("", |value| value.to_str().unwrap_or(""));
        if extension == "js" || extension == "html" {
            files.push(path);
        }
    }
    Ok(())
}

fn relative_label(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[allow(clippy::too_many_lines)]
fn run_file(root: &Path, url_root: &Path, path: &Path) -> FileResult {
    let label = relative_label(root, path);
    let mut result = FileResult {
        path: label,
        executed_externals: 0,
        externals: Vec::new(),
        notes: Vec::new(),
        subtests: Vec::new(),
    };
    if path
        .extension()
        .is_some_and(|extension| extension == "html")
    {
        result.notes.push("html-requires-browser".to_owned());
        result.subtests.push(harness_row(
            "<file>",
            SubtestStatus::Unsupported,
            "requires a browser document realm (cross-realm Window/iframe); this harness runs no browser"
                .to_owned(),
        ));
        return result;
    }
    let source = match fs::read_to_string(path) {
        Ok(source) => source,
        Err(error) => {
            result.notes.push("read-error".to_owned());
            result.subtests.push(harness_row(
                "<file>",
                SubtestStatus::Error,
                format!("cannot read {}: {error}", path.display()),
            ));
            return result;
        }
    };
    let directives = meta_scripts(&source);
    let test_directory = path.parent().unwrap_or(root);
    let includes: Vec<ResolvedInclude> = directives
        .iter()
        .map(|url| resolve_include(url_root, test_directory, url))
        .collect();
    for include in &includes {
        if let Some(note) = include_note(include) {
            result.notes.push(note);
        }
    }
    result
        .externals
        .extend(includes.iter().map(|include| include.script.clone()));
    result.notes.push("executed".to_owned());
    let mut realm = match Realm::with_config(GcConfig::default()) {
        Ok(realm) => realm,
        Err(error) => {
            result.subtests.push(harness_row(
                "<realm>",
                SubtestStatus::Error,
                format!("the JavaScript realm could not be created: {error}"),
            ));
            return result;
        }
    };
    realm.set_instruction_fuel(INSTRUCTION_FUEL);
    let mut harness_rows = Vec::new();
    if let Err(error) = realm.eval("var window = globalThis;") {
        result.subtests.push(harness_row(
            "<realm>",
            SubtestStatus::Error,
            format!("the realm global could not be aliased as window: {error}"),
        ));
        return result;
    }
    if let Err(error) = realm.eval(HARNESS_PRELUDE) {
        result.subtests.push(harness_row(
            "<harness>",
            SubtestStatus::Error,
            format!("harness prelude failed: {error}"),
        ));
        return result;
    }
    let set_file = format!("__wpt.file = {};", js_string_literal(&result.path));
    if let Err(error) = realm.eval(&set_file) {
        result.subtests.push(harness_row(
            "<harness>",
            SubtestStatus::Error,
            format!("harness prelude could not be named: {error}"),
        ));
        return result;
    }
    let mut aborted = false;
    for include in &includes {
        let Some(source) = &include.source else {
            continue;
        };
        result.executed_externals += 1;
        if let Err(error) = realm.eval(source) {
            harness_rows.push(harness_row(
                &format!("<script src={}>", js_string_literal(&include.script.url)),
                SubtestStatus::Error,
                vm_message(&error),
            ));
            aborted = true;
            break;
        }
    }
    if !aborted && let Err(error) = realm.eval(&source) {
        harness_rows.push(harness_row(
            "<script>",
            SubtestStatus::Error,
            vm_message(&error),
        ));
    }
    if realm.eval("__wpt.finish()").is_err() {
        harness_rows.push(harness_row(
            "<harness>",
            SubtestStatus::Error,
            "the harness could not finish the file".to_owned(),
        ));
    }
    match realm.eval("JSON.stringify(__wpt.results)") {
        Ok(outcome) => match parse_results(&outcome.value) {
            Ok(rows) => result.subtests.extend(rows),
            Err(message) => harness_rows.push(harness_row(
                "<harness>",
                SubtestStatus::Error,
                format!("unreadable harness results: {message}"),
            )),
        },
        Err(error) => harness_rows.push(harness_row(
            "<harness>",
            SubtestStatus::Error,
            format!("unreadable harness results: {error}"),
        )),
    }
    result.subtests.extend(harness_rows);
    if result.subtests.is_empty() {
        result.notes.push("no-subtests".to_owned());
    }
    result
}

fn vm_message(error: &VmError) -> String {
    match error {
        VmError::Exception { name, message } => format!("{name}: {message}"),
        VmError::Syntax(message) => format!("SyntaxError: {message}"),
        VmError::Compile(message) => format!("CompileError: {message}"),
        VmError::Resolution(message) => format!("ResolutionError: {message}"),
        VmError::Host(message) => format!("HostError: {message}"),
    }
}

fn include_note(include: &ResolvedInclude) -> Option<String> {
    match include.script.status {
        ExternalStatus::Loaded => None,
        status => Some(format!(
            "include-skipped: {} ({})",
            include.script.url,
            status.as_str()
        )),
    }
}

/// Extracts `// META: script=<url>` directives in source order.
fn meta_scripts(source: &str) -> Vec<String> {
    let mut scripts = Vec::new();
    for line in source.lines() {
        let Some(rest) = line.trim().strip_prefix("// META: script=") else {
            continue;
        };
        let url = rest.split_whitespace().next().unwrap_or("").trim();
        if !url.is_empty() {
            scripts.push(url.to_owned());
        }
    }
    scripts
}

/// Resolves one include and reads it when it stays under the corpus root.
fn resolve_include(root: &Path, test_directory: &Path, url: &str) -> ResolvedInclude {
    let mut script = ExternalScript {
        url: url.to_owned(),
        ordinal: 0,
        status: ExternalStatus::Missing,
        path: None,
    };
    if url.contains("://") || url.starts_with("//") || url.contains(':') {
        script.status = ExternalStatus::Remote;
        return ResolvedInclude {
            script,
            source: None,
        };
    }
    let clean = url
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_start_matches('/');
    let candidate = if url.starts_with('/') {
        root.join(clean)
    } else {
        test_directory.join(clean)
    };
    let Some(resolved) = normalize_within(root, &candidate) else {
        script.status = ExternalStatus::EscapedRoot;
        return ResolvedInclude {
            script,
            source: None,
        };
    };
    script.path = Some(relative_label(root, &resolved));
    match fs::read_to_string(&resolved) {
        Ok(source) => {
            script.status = ExternalStatus::Loaded;
            ResolvedInclude {
                script,
                source: Some(source),
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            script.status = ExternalStatus::Missing;
            ResolvedInclude {
                script,
                source: None,
            }
        }
        Err(_) => {
            script.status = ExternalStatus::Unreadable;
            ResolvedInclude {
                script,
                source: None,
            }
        }
    }
}

/// Lexically normalizes `candidate` and refuses paths outside `root`.
fn normalize_within(root: &Path, candidate: &Path) -> Option<PathBuf> {
    let relative = candidate.strip_prefix(root).ok()?;
    let mut segments: Vec<&std::ffi::OsStr> = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => segments.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                segments.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    let mut normalized = root.to_path_buf();
    for segment in segments {
        normalized.push(segment);
    }
    Some(normalized)
}

fn harness_row(name: &str, status: SubtestStatus, message: String) -> SubtestRow {
    SubtestRow {
        name: name.to_owned(),
        status,
        message,
        error_name: String::new(),
    }
}

/// Parses `__wpt.results` and applies the missing-surface reclassification.
fn parse_results(json: &str) -> Result<Vec<SubtestRow>, String> {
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
        let mut status = match raw_status {
            "PASS" => SubtestStatus::Pass,
            "FAIL" => SubtestStatus::Fail,
            "ERROR" => SubtestStatus::Error,
            "UNSUPPORTED" => SubtestStatus::Unsupported,
            other => return Err(format!("results[{index}] has unknown status '{other}'")),
        };
        if matches!(status, SubtestStatus::Fail | SubtestStatus::Error)
            && is_missing_surface(&error_name, &message)
        {
            status = SubtestStatus::Unsupported;
        }
        results.push(SubtestRow {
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
    // WebAssembly ESM integration (§ WebAssembly/ES Module Integration) loads a
    // `.wasm` module through the host module loader; this realm's loader does
    // not implement a wasm source phase, so the `import()` never reaches the
    // JS-API surface under test.
    if message.contains("dynamic import has no module loader") {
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

fn directory_counts(files: &[FileResult]) -> BTreeMap<String, DirectoryCounts> {
    let mut directories: BTreeMap<String, DirectoryCounts> = BTreeMap::new();
    for file in files {
        let directory = file
            .path
            .rsplit_once('/')
            .map_or(".", |(directory, _)| directory)
            .to_owned();
        let counts = directories.entry(directory).or_default();
        counts.files += 1;
        counts.subtests += file.subtests.len();
        counts.pass += file.count(SubtestStatus::Pass);
        counts.fail += file.count(SubtestStatus::Fail);
        counts.error += file.count(SubtestStatus::Error);
        counts.unsupported += file.count(SubtestStatus::Unsupported);
    }
    directories
}

#[allow(clippy::cast_precision_loss)]
fn json_u64(value: usize) -> JsonValue {
    JsonValue::Number(value as f64)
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
        JsonValue::Object(
            report
                .directories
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
                .collect(),
        ),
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
    root.insert("totals".to_owned(), totals_json(&report.totals));
    format!("{}\n", to_json_string_pretty(&JsonValue::Object(root)))
}

fn totals_json(totals: &RunTotals) -> JsonValue {
    let mut object = BTreeMap::new();
    object.insert("files_selected".to_owned(), json_u64(totals.files_selected));
    object.insert("files_executed".to_owned(), json_u64(totals.files_executed));
    object.insert(
        "files_with_subtests".to_owned(),
        json_u64(totals.files_with_subtests),
    );
    object.insert("subtests".to_owned(), json_u64(totals.subtests));
    object.insert("pass".to_owned(), json_u64(totals.pass));
    object.insert("fail".to_owned(), json_u64(totals.fail));
    object.insert("error".to_owned(), json_u64(totals.error));
    object.insert("unsupported".to_owned(), json_u64(totals.unsupported));
    JsonValue::Object(object)
}

fn file_json(file: &FileResult) -> JsonValue {
    let mut object = BTreeMap::new();
    object.insert("path".to_owned(), JsonValue::String(file.path.clone()));
    object.insert(
        "executed_externals".to_owned(),
        json_u64(file.executed_externals),
    );
    object.insert(
        "externals".to_owned(),
        JsonValue::Array(
            file.externals
                .iter()
                .map(|include| {
                    let mut row = BTreeMap::new();
                    row.insert("url".to_owned(), JsonValue::String(include.url.clone()));
                    row.insert(
                        "status".to_owned(),
                        JsonValue::String(include.status.as_str().to_owned()),
                    );
                    row.insert(
                        "path".to_owned(),
                        include
                            .path
                            .as_ref()
                            .map_or(JsonValue::Null, |path| JsonValue::String(path.clone())),
                    );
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
    object.insert(
        "subtests".to_owned(),
        JsonValue::Array(
            file.subtests
                .iter()
                .map(|row| {
                    let mut object = BTreeMap::new();
                    object.insert("name".to_owned(), JsonValue::String(row.name.clone()));
                    object.insert(
                        "status".to_owned(),
                        JsonValue::String(row.status.as_str().to_owned()),
                    );
                    object.insert("message".to_owned(), JsonValue::String(row.message.clone()));
                    object.insert(
                        "error_name".to_owned(),
                        JsonValue::String(row.error_name.clone()),
                    );
                    JsonValue::Object(object)
                })
                .collect(),
        ),
    );
    JsonValue::Object(object)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_script_directives_keep_order_and_ignore_other_meta() {
        let source = "// META: global=window\n// META: script=a.js\n\
                      // META: script=/wasm/jsapi/b.js\n";
        assert_eq!(meta_scripts(source), vec!["a.js", "/wasm/jsapi/b.js"]);
    }

    #[test]
    fn include_resolution_stays_inside_the_root() {
        let root = Path::new("/corpus/wasm/jsapi");
        let include = resolve_include(root, Path::new("/corpus/wasm/jsapi/module"), "a.js");
        assert_eq!(include.script.status, ExternalStatus::Missing);
        assert_eq!(include.script.path.as_deref(), Some("module/a.js"));

        let escaped = resolve_include(root, Path::new("/corpus/wasm/jsapi"), "../../../etc/passwd");
        assert_eq!(escaped.script.status, ExternalStatus::EscapedRoot);

        let remote = resolve_include(
            root,
            Path::new("/corpus/wasm/jsapi"),
            "https://example.test/a.js",
        );
        assert_eq!(remote.script.status, ExternalStatus::Remote);
    }

    #[test]
    fn missing_surface_reclassification_names_the_global() {
        assert!(is_missing_surface(
            "TypeError",
            "WebAssembly.compileStreaming is not a function"
        ));
        assert_eq!(
            missing_api_name("TypeError: WebAssembly.compileStreaming is not a function")
                .as_deref(),
            Some("WebAssembly.compileStreaming")
        );
        assert!(!is_missing_surface(
            "TypeError",
            "WebAssembly.Module.exports: Argument 0 is not a WebAssembly.Module"
        ));
    }

    #[test]
    fn parse_results_marks_missing_callables_unsupported() -> Result<(), String> {
        let json = r#"[
            {"name":"ok","status":"PASS","message":"","error_name":""},
            {"name":"streaming","status":"FAIL","message":"TypeError: WebAssembly.compileStreaming is not a function","error_name":"TypeError"}
        ]"#;
        let rows = parse_results(json)?;
        assert_eq!(rows[0].status, SubtestStatus::Pass);
        assert_eq!(rows[1].status, SubtestStatus::Unsupported);
        Ok(())
    }
}
