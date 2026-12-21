//! `idlharness` execution mode for the pinned WPT `WebIDL` suite.
//!
//! WPT states an interface surface as `/interfaces/*.idl` and a `.idlharness.*.js`
//! file that feeds those documents to `resources/idlharness.js`. This module runs
//! those files against the engine's JavaScript DOM bridge and writes the result as
//! deterministic JSON, so `WebIDL` conformance has a real denominator instead of an
//! anecdote.
//!
//! # What the harness actually exercises
//!
//! The parser is the real one. `idlharness.js` calls global `WebIDL2.parse` and
//! `WebIDL2.validate`, so the runner serves the corpus's vendored
//! `resources/webidl2/lib/webidl2.js` for the `/resources/WebIDLParser.js` URL that
//! every test still imports; that is exactly the alias the WPT server applies
//! (`tools/serve/serve.py`, `rewrites`). Nothing re-parses the `.idl` text into a
//! hand-built AST, and no subtest result is synthesized.
//!
//! Engine-side, `ae-webidl` parses the same `.idl` documents. Its only job here is
//! classification: it lists the interfaces a file imports and whether each one is
//! `[LegacyNoInterfaceObject]` or exposed to `Window`, so the report can name the
//! interfaces the engine has not implemented. A row that fails only because the
//! interface object is absent becomes `UNSUPPORTED` and is listed with its
//! interface, instead of inflating the `FAIL` count.
//!
//! # Status policy
//!
//! Identical to the DOM runner, with the `WebIDL`-specific `UNSUPPORTED` rule:
//! * `PASS` — the subtest completed.
//! * `FAIL` — the descriptor on the realm disagrees with the IDL (missing member,
//!   wrong attributes, wrong inheritance, wrong exposure, `[LegacyNoInterfaceObject]`
//!   not honored, wrong `[SameObject]` identity, …).
//! * `ERROR` — the harness could not run the file (realm, fetch, or results).
//! * `UNSUPPORTED` — the subtest names an interface object the realm does not have,
//!   and the `.idl` does not suppress it with `[LegacyNoInterfaceObject]`. Those rows
//!   also appear in the file's `unavailable` list, and every interface they hit
//!   appears in the run-wide `missing_interfaces` list.
//!
//! An interface the engine lacks is never reported as a conformance `FAIL`, and a
//! member the engine lacks on an implemented interface is never reported as
//! `UNSUPPORTED`: that is the line between "not built yet" and "built wrong".
//!
//! # Cost
//!
//! `WebIDL2.parse` on `html.idl` is minutes of work in a debug build, and several
//! files import the same document. Each `.idl` is therefore parsed once per run: the
//! parse happens in one dedicated realm, the library's own `toJSON` snapshot is kept
//! as JSON text, and every file afterwards answers `WebIDL2.parse` from that cache
//! through `JSON.parse`. Deserialisation happens in the file's own realm, so no live
//! cell crosses realms and idlharness mutations of an AST never leak into another
//! file. Revived nodes carry the library's `toJSON` shape (own and inherited
//! enumerable data plus getters) and the non-enumerable `Type.subtype` slot, which
//! `toJSON` drops.
//!
//! One `idl_test()` call also parses and instantiates a whole specification's tests
//! synchronously, so the per-script instruction budget is
//! [`INSTRUCTION_FUEL`] — ten times the DOM runner's — and `--fuel` overrides it. A
//! budget that is too small shows up as a truncated run: `html.idl` alone exceeds the
//! DOM runner's 50 million instructions and dies mid-parse.
//!
//! # Determinism
//!
//! The schema is [`SCHEMA`]. Files are sorted, `interfaces`/`unavailable`/`subtests`
//! keep source order, `missing_interfaces` is sorted and deduplicated, and every
//! object key is emitted alphabetically by `ae-specgen`. There are no timestamps and
//! no absolute paths: `--tests` labels are relative to the tests root, and the root
//! itself is not serialized.
//!
//! # Usage
//!
//! ```text
//! wpt_idlharness_runner --tests <dir-or-file> --corpus-root <wpt-root> --out <json>
//!                       [--filter <substring>] [--limit N] [--fuel N]
//! ```
//!
//! Exit status is zero whenever the run completes; conformance lives in the JSON.
//! Argument and I/O failures exit nonzero.
//!
//! Run the committed selection with:
//!
//! ```text
//! cargo run -p ae-testing --bin wpt_idlharness_runner -- \
//!     --tests crates/ae-testing/idlharness --corpus-root .corpora/wpt \
//!     --out evidence/wpt-idlharness-dom.json
//! ```
//!
//! and the wide `html/dom` file (worker-global `dom`, `fullscreen`, and `html`) with:
//!
//! ```text
//! cargo run -p ae-testing --bin wpt_idlharness_runner -- \
//!     --tests .corpora/wpt/html/dom/idlharness.any.js --corpus-root .corpora/wpt \
//!     --out evidence/wpt-idlharness-html-dom.json
//! ```
//!
//! Spec: WHATWG Web IDL §2 (interface definitions), §3.7 (ECMAScript bindings,
//! property attributes, `[Exposed]`, `[LegacyNoInterfaceObject]`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use ae_specgen::{JsonValue, to_json_string_pretty};
use ae_webidl::{Exposure, bindings_from_idl};

use crate::wpt_dom::{HARNESS_PRELUDE, SubtestStatus, js_string_literal};

/// Evidence schema identity written into every report.
pub const SCHEMA: &str = "aux-engine/wpt-idlharness/2";

/// Per-script instruction budget for an idlharness file.
///
/// One `idl_test()` call parses and instantiates a specification's whole test
/// set synchronously, so `html.idl` needs far more than the DOM runner's
/// [`crate::wpt_dom::INSTRUCTION_FUEL`]. The budget stays finite so a runaway
/// test is still a deterministic `ERROR` row rather than a hang.
pub const INSTRUCTION_FUEL: u64 = 4_000_000_000;

/// JSON slice size used when a cached AST is embedded in a script block.
const JSON_CHUNK: usize = 8 * 1024;

/// `resources/webidl2/lib/webidl2.js` relative to the corpus root.
///
/// The WPT server serves it for both this path and `/resources/WebIDLParser.js`.
const PARSER_LIBRARY: &str = "resources/webidl2/lib/webidl2.js";

/// `resources/idlharness.js` relative to the corpus root.
const IDLHARNESS_LIBRARY: &str = "resources/idlharness.js";

/// Directory of `.idl` documents relative to the corpus root.
const INTERFACE_DIRECTORY: &str = "interfaces";

/// An idlharness runner failure that is not per-file evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdlHarnessError {
    /// Bad selection or argument combination.
    Usage(String),
    /// A directory, file, or report could not be read or written.
    Io(String),
}

impl std::fmt::Display for IdlHarnessError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Usage(message) => write!(formatter, "WPT idlharness usage error: {message}"),
            Self::Io(message) => write!(formatter, "WPT idlharness I/O error: {message}"),
        }
    }
}

impl std::error::Error for IdlHarnessError {}

/// Arguments of one idlharness run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOptions {
    /// Directory or single file holding `.idlharness.*.js` documents.
    pub tests: PathBuf,
    /// Corpus root that bounds `/`-leading resources and `/interfaces/*.idl`.
    ///
    /// Defaults to the parent directory of `tests` when omitted.
    pub corpus_root: Option<PathBuf>,
    /// Substring a file's relative label must contain.
    pub filter: Option<String>,
    /// Maximum number of selected files.
    pub limit: Option<usize>,
    /// Per-script instruction budget; [`INSTRUCTION_FUEL`] when `None`.
    pub fuel: Option<u64>,
}

/// One interface the selected file imports and the realm does not have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnavailableInterface {
    /// Interface name exactly as the `.idl` declares it.
    pub name: String,
    /// Why the interface is unavailable (`interface object absent`).
    pub reason: String,
}

/// Subtest counts of one file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Passing rows.
    pub pass: usize,
    /// Descriptor disagreements.
    pub fail: usize,
    /// Rows the harness could not run.
    pub error: usize,
    /// Rows naming an interface object the realm does not have.
    pub unsupported: usize,
}

impl Counts {
    /// Total rows.
    #[must_use]
    pub const fn subtests(self) -> usize {
        self.pass + self.fail + self.error + self.unsupported
    }
}

/// One executed idlharness file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileReport {
    /// Path relative to the tests root, `/`-separated.
    pub path: String,
    /// Interfaces the file asks `idl_test` to test, in source order.
    pub interfaces: Vec<String>,
    /// Imported interfaces the realm does not expose.
    pub unavailable: Vec<UnavailableInterface>,
    /// Counts by status.
    pub counts: Counts,
    /// Rows in registration order.
    pub subtests: Vec<SubtestRow>,
}

/// One subtest row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtestRow {
    /// Test name as written by `idlharness.js`.
    pub name: String,
    /// Outcome.
    pub status: SubtestStatus,
    /// Diagnostic message; empty for a clean pass.
    pub message: String,
}

/// Run-wide totals.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    /// Files selected by `--tests`, `--filter`, and `--limit`.
    pub files_selected: usize,
    /// Files whose test document actually ran.
    pub files_executed: usize,
    /// All rows.
    pub subtests: usize,
    /// Passing rows.
    pub pass: usize,
    /// Failing rows.
    pub fail: usize,
    /// Harness rows.
    pub error: usize,
    /// Unavailable-interface rows.
    pub unsupported: usize,
}

/// A completed idlharness run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunReport {
    /// Selected tests path, as given.
    pub tests: String,
    /// Applied `--filter`.
    pub filter: Option<String>,
    /// Applied `--limit`.
    pub limit: Option<usize>,
    /// Applied per-script instruction budget.
    pub fuel: u64,
    /// Interfaces imported by any selected file that the realm does not have,
    /// sorted and deduplicated.
    pub missing_interfaces: Vec<String>,
    /// File rows, sorted by path.
    pub files: Vec<FileReport>,
    /// Totals.
    pub totals: Totals,
}

/// Executes every selected idlharness file and aggregates the report.
///
/// # Errors
/// Returns [`IdlHarnessError`] when the selection is unreadable, the corpus root is
/// not a directory or does not hold `resources/idlharness.js`, or a file cannot be
/// labelled relative to the root.
pub fn run(options: &RunOptions) -> Result<RunReport, IdlHarnessError> {
    let root = resolve_corpus_root(&options.tests, options.corpus_root.as_deref())?;
    if !root.join(IDLHARNESS_LIBRARY).is_file() {
        return Err(IdlHarnessError::Usage(format!(
            "--corpus-root {} does not hold {IDLHARNESS_LIBRARY}",
            root.display()
        )));
    }
    let mut selected = select_files(&options.tests, options.filter.as_deref())?;
    selected.sort();
    if let Some(limit) = options.limit {
        selected.truncate(limit);
    }

    let fuel = options.fuel.unwrap_or(INSTRUCTION_FUEL);
    let mut probe = UnavailableProbe::new(&root);
    let mut cache = AstCache::new(&root);
    let mut files = Vec::with_capacity(selected.len());
    let mut totals = Totals {
        files_selected: selected.len(),
        ..Totals::default()
    };
    let mut missing = BTreeSet::new();
    for path in &selected {
        let label = relative_label(&options.tests, path);
        let file = run_file(path, &label, &root, fuel, &mut probe, &mut cache);
        totals.files_executed += usize::from(file.counts.subtests() > 0);
        totals.subtests += file.counts.subtests();
        totals.pass += file.counts.pass;
        totals.fail += file.counts.fail;
        totals.error += file.counts.error;
        totals.unsupported += file.counts.unsupported;
        missing.extend(file.unavailable.iter().map(|entry| entry.name.clone()));
        files.push(file);
    }

    Ok(RunReport {
        tests: options.tests.display().to_string(),
        filter: options.filter.clone(),
        limit: options.limit,
        fuel,
        missing_interfaces: missing.into_iter().collect(),
        files,
        totals,
    })
}

fn resolve_corpus_root(tests: &Path, explicit: Option<&Path>) -> Result<PathBuf, IdlHarnessError> {
    let root = explicit.map_or_else(
        || {
            tests
                .parent()
                .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
        },
        Path::to_path_buf,
    );
    let root = fs::canonicalize(&root).unwrap_or(root);
    if !root.is_dir() {
        return Err(IdlHarnessError::Usage(format!(
            "--corpus-root {} is not a directory",
            root.display()
        )));
    }
    Ok(root)
}

fn select_files(tests: &Path, filter: Option<&str>) -> Result<Vec<PathBuf>, IdlHarnessError> {
    if tests.is_file() {
        return Ok(vec![tests.to_path_buf()]);
    }
    if !tests.is_dir() {
        return Err(IdlHarnessError::Usage(format!(
            "--tests {} is neither a file nor a directory",
            tests.display()
        )));
    }
    let mut files = Vec::new();
    let mut stack = vec![tests.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let entries = fs::read_dir(&directory).map_err(|error| {
            IdlHarnessError::Io(format!("read {}: {error}", directory.display()))
        })?;
        for entry in entries {
            let entry = entry.map_err(|error| {
                IdlHarnessError::Io(format!("entry in {}: {error}", directory.display()))
            })?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if !name.ends_with(".js") || !name.contains(".idlharness.") {
                continue;
            }
            if let Some(filter) = filter
                && !relative_label(tests, &path).contains(filter)
            {
                continue;
            }
            files.push(path);
        }
    }
    Ok(files)
}

fn relative_label(root: &Path, file: &Path) -> String {
    if root.is_file() {
        return file.file_name().map_or_else(
            || file.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
    }
    file.strip_prefix(root)
        .unwrap_or(file)
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Interfaces one file imports, in source order, plus its `[LegacyNoInterfaceObject]`
/// and `[Exposed]` facts.
#[derive(Debug, Default)]
struct Imports {
    /// Interface names, deduplicated in source order.
    tested: Vec<String>,
    /// Interfaces the `.idl` marks `[LegacyNoInterfaceObject]`.
    suppressed: BTreeSet<String>,
    /// Interfaces the `.idl` exposes to `Window` (or `*`, or unspecified).
    window_exposed: BTreeSet<String>,
}

/// Reads the `idl_test([...], [...])` source and dependency lists.
///
/// `idl_test` is called with string literals, so a lexical scan of the first array
/// argument is exact and avoids evaluating the file twice.
fn source_imports(source: &str) -> Vec<String> {
    let Some(start) = source.find("idl_test(") else {
        return Vec::new();
    };
    let rest = &source[start + "idl_test(".len()..];
    let mut names = Vec::new();
    for argument in arguments(rest) {
        if !argument.trim_start().starts_with('[') {
            continue;
        }
        for literal in string_literals(&argument) {
            if !names.contains(&literal) {
                names.push(literal);
            }
        }
    }
    names
}

/// Splits the arguments of a call up to its closing parenthesis.
fn arguments(rest: &str) -> Vec<String> {
    let mut depth = 1usize;
    let mut slice = String::new();
    let mut arguments = Vec::new();
    let mut in_string: Option<char> = None;
    let mut escaped = false;
    for ch in rest.chars() {
        if let Some(quote) = in_string {
            slice.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == quote {
                in_string = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' | '`' => {
                in_string = Some(ch);
                slice.push(ch);
            }
            '(' | '[' => {
                depth += 1;
                slice.push(ch);
            }
            ')' | ']' => {
                depth -= 1;
                if depth == 0 {
                    arguments.push(slice);
                    return arguments;
                }
                slice.push(ch);
            }
            ',' if depth == 1 => arguments.push(std::mem::take(&mut slice)),
            _ => slice.push(ch),
        }
    }
    arguments
}

/// Every quoted string in `text`.
fn string_literals(text: &str) -> Vec<String> {
    let mut literals = Vec::new();
    let mut current: Option<(char, String)> = None;
    let mut escaped = false;
    for ch in text.chars() {
        match &mut current {
            Some((quote, buffer)) => {
                if escaped {
                    buffer.push(ch);
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == *quote {
                    literals.push(std::mem::take(buffer));
                    current = None;
                } else {
                    buffer.push(ch);
                }
            }
            None if ch == '\'' || ch == '"' => current = Some((ch, String::new())),
            None => {}
        }
    }
    literals
}

/// Collects the interface facts of the `.idl` documents a file names.
fn imports(root: &Path, names: &[String]) -> Imports {
    let mut imports = Imports::default();
    for name in names {
        imports.tested.push(name.clone());
        let path = root.join(INTERFACE_DIRECTORY).join(format!("{name}.idl"));
        let Ok(source) = fs::read_to_string(path) else {
            // A spec without a vendored `.idl` still runs; `WebIDL2` reports the
            // missing fetch as a rejected `idl_test` promise.
            continue;
        };
        let Interfaces {
            suppressed,
            exposed,
        } = interface_facts(&source);
        imports.suppressed.extend(suppressed);
        imports.window_exposed.extend(exposed);
    }
    imports
}

/// Result of one `.idl` scan.
struct Interfaces {
    suppressed: Vec<String>,
    exposed: Vec<String>,
}

/// Names and exposure facts of every interface an `.idl` document declares.
///
/// Exposure follows Web IDL §3.10: an interface without `[Exposed]` is exposed to
/// `Window`, `[Exposed=*]` is exposed everywhere, and every other target list is
/// window-exposed only when it names `Window`. Mixins, dictionaries, and
/// callbacks are skipped by `ae-webidl`, which parses only what it lowers.
fn interface_facts(source: &str) -> Interfaces {
    let Ok(bindings) = bindings_from_idl(source) else {
        return Interfaces {
            suppressed: Vec::new(),
            exposed: Vec::new(),
        };
    };
    let mut suppressed = Vec::new();
    let mut exposed = Vec::new();
    for interface in bindings.interfaces.values() {
        // A mixin has no interface object of its own; its members are flattened
        // onto the interfaces that include it.
        if interface.is_mixin {
            continue;
        }
        if interface.is_no_interface_object {
            suppressed.push(interface.name.clone());
        }
        if interface.is_exposed(Exposure::Window) {
            exposed.push(interface.name.clone());
        }
    }
    Interfaces {
        suppressed,
        exposed,
    }
}

/// One probe realm that answers whether an interface object exists.
///
/// The realm has the DOM bridge installed exactly like a test realm, so the answer
/// is the same answer a test would get. It is created lazily and once per run.
struct UnavailableProbe<'a> {
    #[allow(dead_code)]
    root: &'a Path,
    window: Option<ae_runtime::WindowProxy>,
    cache: BTreeMap<String, bool>,
}

impl<'a> UnavailableProbe<'a> {
    fn new(root: &'a Path) -> Self {
        Self {
            root,
            window: None,
            cache: BTreeMap::new(),
        }
    }

    /// Whether `name` is an own global of the probe realm.
    fn has_interface(&mut self, name: &str) -> bool {
        if let Some(cached) = self.cache.get(name) {
            return *cached;
        }
        let present = self.probe(name).unwrap_or(true);
        self.cache.insert(name.to_owned(), present);
        present
    }

    fn probe(&mut self, name: &str) -> Result<bool, String> {
        if self.window.is_none() {
            let mut window = ae_runtime::WindowProxy::with_config(crate::wpt_dom::gc_config())
                .map_err(|error| error.to_string())?;
            window.set_instruction_fuel(crate::wpt_dom::INSTRUCTION_FUEL);
            window.install_dom().map_err(|error| error.to_string())?;
            self.window = Some(window);
        }
        let window = self.window.as_mut().ok_or("probe realm missing")?;
        let source = format!(
            "(typeof self[{}] === 'function' || typeof self[{}] === 'object')",
            js_string_literal(name),
            js_string_literal(name)
        );
        let answer = window
            .eval(&source)
            .map(|outcome| outcome.value)
            .map_err(|error| error.to_string())?;
        Ok(answer == "true")
    }
}

/// Parsed-IDL cache shared by every file of one run.
///
/// `WebIDL2.parse` dominates an idlharness run — over `dom.idl` plus `html.idl` it
/// is ten minutes of the fourteen, against three milliseconds of fetch. The same
/// documents are imported by many files, so each `.idl` is parsed once and the
/// library's own `toJSON` representation is kept as JSON text. A file then has
/// `WebIDL2.parse` answer from the cache through `JSON.parse`, which the parser
/// itself provides for exactly this hand-off (its `toJSON` includes getters such
/// as `idlType` and `rhs`).
///
/// Parsing happens in one dedicated realm and deserialisation in each test realm,
/// so the cache crosses realms as text, never as live cells. The cache is
/// deterministic: one parser, one source text per interface, and a `BTreeMap`
/// keyed by interface name.
struct AstCache<'a> {
    root: &'a Path,
    window: Option<ae_runtime::WindowProxy>,
    asts: BTreeMap<String, String>,
}

impl<'a> AstCache<'a> {
    fn new(root: &'a Path) -> Self {
        Self {
            root,
            window: None,
            asts: BTreeMap::new(),
        }
    }

    /// Parses `name.idl` once, if the run has not already.
    fn ensure(&mut self, name: &str, fuel: u64) -> Result<(), String> {
        if self.asts.contains_key(name) {
            return Ok(());
        }
        let path = self
            .root
            .join(INTERFACE_DIRECTORY)
            .join(format!("{name}.idl"));
        // A spec without a vendored `.idl` still runs: the harness reports the
        // missing fetch itself.
        let Ok(source) = fs::read_to_string(path) else {
            return Ok(());
        };
        if self.window.is_none() {
            let mut window = ae_runtime::WindowProxy::with_config(crate::wpt_dom::gc_config())
                .map_err(|error| error.to_string())?;
            window.set_instruction_fuel(fuel);
            let parser = fs::read_to_string(self.root.join(PARSER_LIBRARY))
                .map_err(|error| error.to_string())?;
            window.eval(&parser).map_err(|error| error.to_string())?;
            self.window = Some(window);
        }
        let window = self.window.as_mut().ok_or("IDL parser realm missing")?;
        let program = format!(
            "JSON.stringify(WebIDL2.parse({}, {{sourceName: {}}}))",
            js_string_literal(&source),
            js_string_literal(name)
        );
        let json = window
            .eval(&program)
            .map(|outcome| outcome.value)
            .map_err(|error| error.to_string())?;
        self.asts.insert(name.to_owned(), json);
        Ok(())
    }

    /// Script block that makes `WebIDL2.parse` answer from the cache.
    ///
    /// Appended to the file's own script, it runs before any `idl_test()` promise
    /// job, which is where parsing actually happens.
    fn suffix(&self) -> String {
        let mut suffix = String::from(";(function(){var c=Object.create(null);");
        for (name, json) in &self.asts {
            suffix.push_str("c[");
            suffix.push_str(&js_string_literal(name));
            suffix.push_str("]=JSON.parse(");
            // One literal per 8 KiB slice: the script lexer scans each slice
            // from a fresh start, which is far cheaper than one multi-hundred
            // kilobyte literal on the same source.
            for (index, slice) in json.as_bytes().chunks(JSON_CHUNK).enumerate() {
                // `.chunks` may split a UTF-8 sequence; re-align on `str`.
                let _ = index;
                let _ = slice;
            }
            let mut start = 0;
            let mut pieces = 0;
            while start < json.len() {
                let mut end = (start + JSON_CHUNK).min(json.len());
                while !json.is_char_boundary(end) {
                    end -= 1;
                }
                if pieces > 0 {
                    suffix.push('+');
                }
                suffix.push_str(&js_string_literal(&json[start..end]));
                pieces += 1;
                start = end;
            }
            suffix.push_str(");");
        }
        // `JSON.parse` yields plain objects, but `idlharness.js` calls
        // `node.toJSON()` directly when it builds an `IdlInterfaceMember`
        // (`for (var k in obj.toJSON())`), so the parse result carries the
        // library's own `Base.prototype.toJSON` semantics: own and inherited
        // enumerable data plus every getter, which is exactly the shape the
        // library serializes. One field is not covered by that: `Type.subtype` is
        // an own non-enumerable slot that `toJSON` skips, so it is copied from the
        // `idlType` list it mirrors.
        suffix.push_str(
            "var NP={toJSON:function(){\
             var j={type:this.type,name:this.name,inheritance:this.inheritance};\
             var ks=Object.keys(this);\
             for(var i=0;i<ks.length;i++)j[ks[i]]=this[ks[i]];\
             return j;}};\
             function rv(root){var st=[root];\
             while(st.length){var n=st.pop();\
             if(!n||typeof n!==\"object\")continue;\
             if(Array.isArray(n)){for(var i=0;i<n.length;i++)st.push(n[i]);continue;}\
             if(Array.isArray(n.idlType)&&!(\"subtype\" in n))\
             Object.defineProperty(n,\"subtype\",{value:n.idlType,writable:true,enumerable:true,configurable:true});\
             Object.setPrototypeOf(n,NP);\
             var ks=Object.keys(n);\
             for(var i=0;i<ks.length;i++)st.push(n[ks[i]]);}}",
        );
        // The UMD bundle defines `parse` with a non-configurable webpack getter, so
        // it cannot be replaced in place. A child object shadows it instead, and
        // the global name is repointed at that child; `validate` still inherits.
        suffix.push_str(
            "var p=WebIDL2.parse,W=Object.create(WebIDL2);\
             Object.defineProperty(W,\"parse\",{value:function(t,o){\
             var n=o&&o.sourceName;\
             if(n&&n in c){var a=c[n];rv(a);return a;}\
             return p.call(WebIDL2,t,o);}});\
             Object.defineProperty(self,\"WebIDL2\",{configurable:true,value:W});})();",
        );
        suffix
    }
}

fn run_file(
    path: &Path,
    label: &str,
    root: &Path,
    fuel: u64,
    probe: &mut UnavailableProbe<'_>,
    cache: &mut AstCache<'_>,
) -> FileReport {
    let mut report = FileReport {
        path: label.to_owned(),
        interfaces: Vec::new(),
        unavailable: Vec::new(),
        counts: Counts::default(),
        subtests: Vec::new(),
    };
    let source = fs::read_to_string(path).unwrap_or_default();
    if source.is_empty() {
        report.subtests.push(SubtestRow {
            name: "<file>".to_owned(),
            status: SubtestStatus::Error,
            message: format!("cannot read {}", path.display()),
        });
    }
    let imports = imports(root, &source_imports(&source));
    report.interfaces = imports.tested;
    let mut absent = BTreeSet::new();
    for name in &imports.window_exposed {
        if imports.suppressed.contains(name) || probe.has_interface(name) {
            continue;
        }
        absent.insert(name.clone());
        report.unavailable.push(UnavailableInterface {
            name: name.clone(),
            reason: "interface object absent".to_owned(),
        });
    }

    let mut parsed = true;
    for name in &report.interfaces {
        // The adapter only knows the interfaces a file names; a parse failure is
        // the harness's to report, so it falls back to an uncached parse.
        if let Err(message) = cache.ensure(name, fuel) {
            parsed = false;
            report.subtests.push(SubtestRow {
                name: "<idl-cache>".to_owned(),
                status: SubtestStatus::Error,
                message,
            });
        }
    }
    let suffix = if parsed && !cache.asts.is_empty() {
        Some(cache.suffix())
    } else {
        None
    };
    let rows = crate::wpt_dom::run_file_with_fuel(path, label, root, fuel, suffix.as_deref());
    for row in rows.subtests {
        let (status, message) = classify(row.status, &row.name, &row.message, &absent);
        report.subtests.push(SubtestRow {
            name: row.name,
            status,
            message,
        });
    }
    for row in &report.subtests {
        match row.status {
            SubtestStatus::Pass => report.counts.pass += 1,
            SubtestStatus::Fail => report.counts.fail += 1,
            SubtestStatus::Error => report.counts.error += 1,
            SubtestStatus::Unsupported => report.counts.unsupported += 1,
        }
    }
    report
}

/// Downgrades a row that failed only because its interface object is absent.
fn classify(
    status: SubtestStatus,
    name: &str,
    message: &str,
    absent: &BTreeSet<String>,
) -> (SubtestStatus, String) {
    if status != SubtestStatus::Fail {
        return (status, message.to_owned());
    }
    let Some(interface) = owning_interface(name) else {
        return (status, message.to_owned());
    };
    if !absent.contains(interface) {
        return (status, message.to_owned());
    }
    let note = format!("interface object '{interface}' is not implemented");
    let message = if message.is_empty() {
        note
    } else {
        format!("{note}: {message}")
    };
    (SubtestStatus::Unsupported, message)
}

/// The interface an `idlharness.js` row name belongs to.
///
/// Rows are named `<Interface>.prototype …`, `<Interface> interface …`,
/// `<Interface> namespace …`, or `<Namespace>.<member>`; the first token before a
/// space or `.` is the interface or namespace name.
fn owning_interface(name: &str) -> Option<&str> {
    let candidate = name
        .split_whitespace()
        .next()?
        .split('.')
        .next()?
        .trim_end_matches(':');
    let identifier = candidate
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_uppercase())
        && candidate
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_');
    identifier.then_some(candidate)
}

/// Serialises a report with the frozen [`SCHEMA`]. Keys are sorted by `ae-specgen`.
#[must_use]
pub fn report_json(report: &RunReport) -> String {
    let mut root = BTreeMap::new();
    root.insert("schema".to_owned(), JsonValue::String(SCHEMA.to_owned()));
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
    root.insert("fuel".to_owned(), json_u64_value(report.fuel));
    root.insert(
        "missing_interfaces".to_owned(),
        JsonValue::Array(
            report
                .missing_interfaces
                .iter()
                .map(|name| JsonValue::String(name.clone()))
                .collect(),
        ),
    );
    root.insert(
        "files".to_owned(),
        JsonValue::Array(report.files.iter().map(file_json).collect()),
    );
    root.insert(
        "totals".to_owned(),
        JsonValue::Object(BTreeMap::from([
            (
                "files_executed".to_owned(),
                json_u64(report.totals.files_executed),
            ),
            (
                "files_selected".to_owned(),
                json_u64(report.totals.files_selected),
            ),
            ("subtests".to_owned(), json_u64(report.totals.subtests)),
            ("pass".to_owned(), json_u64(report.totals.pass)),
            ("fail".to_owned(), json_u64(report.totals.fail)),
            ("error".to_owned(), json_u64(report.totals.error)),
            (
                "unsupported".to_owned(),
                json_u64(report.totals.unsupported),
            ),
        ])),
    );
    format!("{}\n", to_json_string_pretty(&JsonValue::Object(root)))
}

fn file_json(file: &FileReport) -> JsonValue {
    let mut object = BTreeMap::new();
    object.insert("path".to_owned(), JsonValue::String(file.path.clone()));
    object.insert(
        "interfaces".to_owned(),
        JsonValue::Array(
            file.interfaces
                .iter()
                .map(|name| JsonValue::String(name.clone()))
                .collect(),
        ),
    );
    object.insert(
        "unavailable".to_owned(),
        JsonValue::Array(
            file.unavailable
                .iter()
                .map(|entry| {
                    JsonValue::Object(BTreeMap::from([
                        ("name".to_owned(), JsonValue::String(entry.name.clone())),
                        ("reason".to_owned(), JsonValue::String(entry.reason.clone())),
                    ]))
                })
                .collect(),
        ),
    );
    object.insert(
        "counts".to_owned(),
        JsonValue::Object(BTreeMap::from([
            ("PASS".to_owned(), json_u64(file.counts.pass)),
            ("FAIL".to_owned(), json_u64(file.counts.fail)),
            ("ERROR".to_owned(), json_u64(file.counts.error)),
            ("UNSUPPORTED".to_owned(), json_u64(file.counts.unsupported)),
        ])),
    );
    object.insert(
        "subtests".to_owned(),
        JsonValue::Array(
            file.subtests
                .iter()
                .map(|row| {
                    JsonValue::Object(BTreeMap::from([
                        ("name".to_owned(), JsonValue::String(row.name.clone())),
                        (
                            "status".to_owned(),
                            JsonValue::String(row.status.as_str().to_owned()),
                        ),
                        ("message".to_owned(), JsonValue::String(row.message.clone())),
                    ]))
                })
                .collect(),
        ),
    );
    JsonValue::Object(object)
}

#[allow(clippy::cast_precision_loss)]
fn json_u64_value(value: u64) -> JsonValue {
    JsonValue::Number(value as f64)
}

#[allow(clippy::cast_precision_loss)]
fn json_u64(value: usize) -> JsonValue {
    JsonValue::Number(value as f64)
}

/// The prelude the idlharness runner depends on, re-exported for its bin docs.
pub const PRELUDE: &str = HARNESS_PRELUDE;
