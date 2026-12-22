#![forbid(unsafe_code)]

//! Deterministic WPT reftest runner over the offline render pipeline.
//!
//! A WPT reftest is a pair: a test document and a reference document that must
//! render to the same pixels. This runner discovers match pairs in one corpus
//! directory, renders both sides through
//! [`ae_shell_headless::render::render_html`] (or `render_xhtml` for `.xht`,
//! `.xhtml`, and `.xml`) at WPT's default 800x600 viewport,
//! and compares the decoded RGBA buffers under an explicit tolerance. Each
//! screenshot is clipped to that 800x600 viewport, matching WPT reftest
//! semantics rather than expanding the canvas to the document scroll height.
//!
//! Usage:
//! `wpt_reftest_runner --tests <dir> --out <json> [--out-dir <dir>] [--suite <label>]`
//! `                   [--corpus-root <dir>] [--channel-threshold N] [--pixel-budget N]`
//! `                   [--artifact-paths record|none] [--filter <substring>] [--limit N]`
//!
//! A completed run exits zero even when tests fail: conformance state belongs in
//! the JSON evidence, not in the process status. Argument, corpus, and
//! report-writing failures exit nonzero.
//!
//! # Pair discovery
//!
//! The `--tests` directory is scanned recursively for `.html`, `.xht`,
//! `.xhtml`, and `.xml` documents whose stem does not end in `-ref`. A document
//! is a reftest when it declares
//! `<link rel="match" href="...">`; the href is resolved against the document's
//! directory (or against `--corpus-root` for a `/`-leading href), and query
//! strings and fragments are stripped as the WPT server does. A document with
//! no `rel=match` link is still selected when a sibling `<stem>-ref` document
//! exists. A declared reference that is external, missing, or outside the
//! corpus root is recorded as a `skip` with the reason, never silently dropped.
//! `rel=mismatch` links are discovered and reported as explicit skips rather
//! than misinterpreted as positive sibling comparisons.
//!
//! # Comparison policy
//!
//! Both sides render through the same pipeline, so the policy is exact by
//! default and every widening is an explicit argument:
//!
//! * `--channel-threshold N` (default 0): maximum absolute difference allowed
//!   on any single R, G, B, or A channel. A pixel above it fails the test.
//! * `--pixel-budget N` (default 0): maximum number of pixels allowed to differ
//!   at all (any channel delta greater than zero). A test passes only when both
//!   limits hold and the two canvases are the same size.
//! * A test or reference `<meta name="fuzzy" content="maxDifference=0-1;totalPixels=0-N">`
//!   raises that pair's limits to the high end of each range. Bare positional
//!   values (`0-1;0-N`) are equivalent, and a nonzero lower bound requires a
//!   real difference as upstream WPT specifies. Absent metadata leaves the
//!   command-line limits, which default to exact. A size mismatch still fails.
//!
//! Pixels outside a shorter canvas are compared against transparent black, and a
//! size mismatch fails even when those pixels happen to agree.
//!
//! # Status policy
//!
//! * `pass` — both sides rendered and satisfy the comparison policy.
//! * `fail` — both sides rendered and violate it (size mismatch, channel
//!   delta, or pixel budget).
//! * `error` — the pair was selected but could not be compared: I/O or PNG
//!   decode failure, or a typed render refusal (for example
//!   [`PaintError::Unsupported`]). The reason names the stage; an unsupported
//!   feature is never approximated.
//! * `skip` — the pair was selected but the reference could not be resolved.
//!
//! # Determinism
//!
//! Receipts contain no timestamps, host names, or absolute paths: tests are
//! sorted by name, object keys are sorted, numbers are integers, and artifact
//! paths are repository-relative when `--out-dir` is inside the working
//! directory (otherwise only the SHA-256 receipts are written). Two runs over
//! the same tree with the same arguments produce byte-identical JSON. PNGs are
//! always written and hashed; `--artifact-paths none` keeps the paths out of
//! the receipt so a committed baseline never references an uncommitted blob.
//!
//! # Receipt schema
//!
//! `aux-engine-wpt-reftest/1` (frozen by `tools/evidence/bundle.py`): `schema`,
//! `tests[]` with `name`, `status`, `threshold`, `max_channel_delta`,
//! `artifact_hashes`, `artifacts`, and the top-level counters `passed`,
//! `failed`, `errors`, `skipped`, `total`, `executed`. `total` is the number of
//! test rows (the bundle validator requires it to match `tests`), `executed` is
//! `passed + failed + errors`, and `parsed + skipped == total`; the counters are
//! cross-checked before the document is written.

use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};

use ae_codec::decode_png;
use ae_layout::LayoutError;
use ae_paint::PaintError;
use ae_raster::{LinearColor, RasterError};
use ae_runtime::dom::layout_tree::LayoutTreeError;
use ae_shell_headless::render::{RenderError, RenderOptions, render_html, render_xhtml};
use ae_specgen::{JsonValue, to_json_string_pretty};
use ae_testing::receipt::{
    CorpusInfo, EmitReceiptParams, ReceiptCounts, SelectionInfo, SelectionKind, now_rfc3339_utc,
    probe_git, write_receipt_for_report,
};

/// Receipt schema frozen by `tools/evidence/bundle.py`.
const SCHEMA: &str = "aux-engine-wpt-reftest/1";
/// Generator name recorded in every receipt.
const HARNESS: &str = "aux-engine/wpt-reftest-runner";
/// WPT's default reftest viewport width in CSS pixels.
const VIEWPORT_WIDTH: f64 = 800.0;
/// WPT's default reftest viewport height in CSS pixels.
const VIEWPORT_HEIGHT: f64 = 600.0;
/// Default maximum absolute per-channel difference allowed on one pixel.
const DEFAULT_CHANNEL_THRESHOLD: u8 = 0;
/// Default maximum number of pixels allowed to differ at all.
const DEFAULT_PIXEL_BUDGET: u64 = 0;

fn main() {
    if let Err(message) = run() {
        let _ = writeln!(std::io::stderr().lock(), "wpt-reftest-runner: {message}");
        std::process::exit(1);
    }
}

// ---------------------------------------------------------------------------
// Command line
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct RunnerArgs {
    tests: PathBuf,
    out: PathBuf,
    out_dir: Option<PathBuf>,
    suite: Option<String>,
    corpus_root: Option<PathBuf>,
    channel_threshold: u8,
    pixel_budget: u64,
    artifact_paths: bool,
    filter: Option<String>,
    limit: Option<usize>,
}

fn parse_args(args: &[String]) -> Result<RunnerArgs, String> {
    let mut tests = None;
    let mut out = None;
    let mut out_dir = None;
    let mut suite = None;
    let mut corpus_root = None;
    let mut channel_threshold = DEFAULT_CHANNEL_THRESHOLD;
    let mut pixel_budget = DEFAULT_PIXEL_BUDGET;
    let mut artifact_paths = true;
    let mut filter = None;
    let mut limit = None;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--tests" => {
                index += 1;
                tests = Some(PathBuf::from(
                    args.get(index).ok_or("missing --tests value")?,
                ));
            }
            "--out" => {
                index += 1;
                out = Some(PathBuf::from(args.get(index).ok_or("missing --out value")?));
            }
            "--out-dir" => {
                index += 1;
                out_dir = Some(PathBuf::from(
                    args.get(index).ok_or("missing --out-dir value")?,
                ));
            }
            "--suite" => {
                index += 1;
                suite = Some(args.get(index).ok_or("missing --suite value")?.clone());
            }
            "--corpus-root" => {
                index += 1;
                corpus_root = Some(PathBuf::from(
                    args.get(index).ok_or("missing --corpus-root value")?,
                ));
            }
            "--channel-threshold" => {
                index += 1;
                let value = args.get(index).ok_or("missing --channel-threshold value")?;
                channel_threshold = value.parse::<u8>().map_err(|_| {
                    format!("--channel-threshold must be an integer 0..=255, got '{value}'")
                })?;
            }
            "--pixel-budget" => {
                index += 1;
                let value = args.get(index).ok_or("missing --pixel-budget value")?;
                pixel_budget = value.parse::<u64>().map_err(|_| {
                    format!("--pixel-budget must be a non-negative integer, got '{value}'")
                })?;
            }
            "--artifact-paths" => {
                index += 1;
                artifact_paths = match args
                    .get(index)
                    .ok_or("missing --artifact-paths value")?
                    .as_str()
                {
                    "record" => true,
                    "none" => false,
                    other => {
                        return Err(format!(
                            "--artifact-paths must be 'record' or 'none', got '{other}'"
                        ));
                    }
                };
            }
            "--filter" => {
                index += 1;
                filter = Some(args.get(index).ok_or("missing --filter value")?.clone());
            }
            "--limit" => {
                index += 1;
                let value = args.get(index).ok_or("missing --limit value")?;
                limit = Some(value.parse::<usize>().map_err(|_| {
                    format!("--limit must be a non-negative integer, got '{value}'")
                })?);
            }
            other => return Err(format!("unknown argument '{other}'")),
        }
        index += 1;
    }
    let tests = tests.ok_or("missing --tests")?;
    let out = out.ok_or("missing --out")?;
    Ok(RunnerArgs {
        tests,
        out,
        out_dir,
        suite,
        corpus_root,
        channel_threshold,
        pixel_budget,
        artifact_paths,
        filter,
        limit,
    })
}

#[allow(clippy::too_many_lines)]
fn run() -> Result<(), String> {
    let command_line: Vec<String> = env::args().collect();
    let args = parse_args(&command_line)?;
    let git_state =
        probe_git(Path::new(".")).map_err(|error| format!("probe git state: {error}"))?;
    let started_at = now_rfc3339_utc();
    let cwd = env::current_dir().map_err(|error| format!("current directory: {error}"))?;
    let suite = args
        .suite
        .clone()
        .unwrap_or_else(|| suite_label(&args.tests));
    let default_out_dir = Path::new("target/wpt-reftest").join(&suite);
    let options = SuiteOptions {
        tests: absolute(&cwd, &args.tests),
        corpus_root: absolute(&cwd, args.corpus_root.as_deref().unwrap_or(&args.tests)),
        out_dir: absolute(&cwd, args.out_dir.as_deref().unwrap_or(&default_out_dir)),
        cwd,
        background: LinearColor::WHITE,
        channel_threshold: args.channel_threshold,
        pixel_budget: args.pixel_budget,
        record_artifact_paths: args.artifact_paths,
        filter: args.filter.clone(),
        limit: args.limit,
        suite: suite.clone(),
    };
    let report = run_suite(&options)?;
    let ended_at = now_rfc3339_utc();
    let json = receipt_json(&report);
    write_json(&args.out, &json)?;

    let counters = report.counters();
    let counts = ReceiptCounts::from_buckets(
        u64::try_from(counters.passed).unwrap_or(0),
        u64::try_from(counters.failed).unwrap_or(0),
        u64::try_from(counters.errors).unwrap_or(0),
        0,
        0,
        u64::try_from(counters.skipped).unwrap_or(0),
        0,
        0,
    )
    .map_err(|error| error.to_string())?;
    let is_subset = args.filter.is_some() || args.limit.is_some();
    let expression = is_subset.then(|| {
        format!(
            "filter={} limit={}",
            args.filter.as_deref().unwrap_or("none"),
            args.limit
                .map_or_else(|| "none".to_owned(), |n| n.to_string())
        )
    });
    let tolerance = JsonValue::Object(BTreeMap::from([
        (
            "channelThreshold".to_owned(),
            JsonValue::Number(f64::from(args.channel_threshold)),
        ),
        (
            "pixelBudget".to_owned(),
            #[allow(clippy::cast_precision_loss)]
            JsonValue::Number(args.pixel_budget as f64),
        ),
    ]));
    write_receipt_for_report(
        &args.out,
        EmitReceiptParams {
            gate: format!("wpt/reftest/{suite}"),
            argv: command_line,
            started_at,
            ended_at,
            corpus: CorpusInfo::named("wpt"),
            selection: SelectionInfo {
                kind: if is_subset {
                    SelectionKind::Subset
                } else {
                    SelectionKind::Full
                },
                expression,
                inventory_count: (!is_subset).then_some(counts.total),
            },
            counts,
            tolerance,
            timeout_ms: None,
            process_model: "in-process".to_owned(),
            reference: None,
            design: None,
            estimate: None,
            aa: None,
            git_state: Some(git_state),
        },
    )
    .map_err(|error| error.to_string())?;
    let _ = writeln!(
        std::io::stdout().lock(),
        "wpt reftest {}: {} tests: {} pass, {} fail, {} error, {} skip -> {}",
        report.suite,
        counters.total(),
        counters.passed,
        counters.failed,
        counters.errors,
        counters.skipped,
        args.out.display()
    );
    Ok(())
}

fn suite_label(tests: &Path) -> String {
    tests
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("reftests")
        .to_owned()
}

fn absolute(cwd: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

fn write_json(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    fs::write(path, text).map_err(|error| format!("write {}: {error}", path.display()))
}

// ---------------------------------------------------------------------------
// Status and counters
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Pass,
    Fail,
    Skip,
    Error,
}

impl Status {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Skip => "skip",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Counters {
    passed: usize,
    failed: usize,
    errors: usize,
    skipped: usize,
}

impl Counters {
    fn of(cases: &[CaseResult]) -> Self {
        let mut counters = Self::default();
        for case in cases {
            match case.status {
                Status::Pass => counters.passed += 1,
                Status::Fail => counters.failed += 1,
                Status::Error => counters.errors += 1,
                Status::Skip => counters.skipped += 1,
            }
        }
        counters
    }

    const fn total(self) -> usize {
        self.passed + self.failed + self.errors + self.skipped
    }

    /// Tests with pixel evidence: everything except a reference-resolution skip.
    const fn executed(self) -> usize {
        self.passed + self.failed + self.errors
    }
}

/// Cross-checks the top-level counters before a receipt is written.
fn validate_counters(counters: Counters, rows: usize) -> Result<(), String> {
    if counters.total() != rows {
        return Err(format!(
            "counter mismatch: statuses total {} but the tests array has {rows} rows",
            counters.total()
        ));
    }
    if counters.executed() + counters.skipped != rows {
        return Err(format!(
            "counter mismatch: executed {} + skipped {} != {rows}",
            counters.executed(),
            counters.skipped
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct Pair {
    name: String,
    test: PathBuf,
    reference: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SkipCase {
    name: String,
    reason: String,
}

#[derive(Debug, Default)]
struct Discovery {
    pairs: Vec<Pair>,
    skipped: Vec<SkipCase>,
}

impl Discovery {
    fn selected(&mut self, filter: Option<&str>) {
        if let Some(filter) = filter {
            self.pairs.retain(|pair| pair.name.contains(filter));
            self.skipped.retain(|case| case.name.contains(filter));
        }
    }
}

fn discover_pairs(tests: &Path, corpus_root: &Path) -> Result<Discovery, String> {
    let mut documents = Vec::new();
    let mut pending = vec![tests.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let entries = fs::read_dir(&directory)
            .map_err(|error| format!("read {}: {error}", directory.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| format!("read {}: {error}", directory.display()))?;
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(is_test_document)
            {
                documents.push(path);
            }
        }
    }
    documents.sort_by_key(|path| display_relative(path, tests));

    let mut discovery = Discovery::default();
    for test in documents {
        let name = display_relative(&test, tests);
        let html = read_text(&test)?;
        let references = match_references(&html);
        if has_mismatch_reference(&html) {
            discovery.skipped.push(SkipCase {
                name,
                reason: "rel=mismatch comparisons are not yet supported".to_owned(),
            });
            continue;
        }
        let test_dir = test.parent().unwrap_or(tests);
        match references.len() {
            0 => {
                let sibling = sibling_reference(&test);
                if sibling.is_file() {
                    discovery.pairs.push(Pair {
                        name,
                        test,
                        reference: sibling,
                    });
                }
            }
            1 => match &references[0] {
                None => discovery.skipped.push(SkipCase {
                    name,
                    reason: "rel=match link has no href attribute".to_owned(),
                }),
                Some(href) => match resolve_reference(corpus_root, test_dir, href) {
                    Ok(reference) if reference.is_file() => {
                        discovery.pairs.push(Pair {
                            name,
                            test,
                            reference,
                        });
                    }
                    Ok(reference) => discovery.skipped.push(SkipCase {
                        name,
                        reason: format!(
                            "missing reference '{}'",
                            display_relative(&reference, corpus_root)
                        ),
                    }),
                    Err(reason) => discovery.skipped.push(SkipCase { name, reason }),
                },
            },
            count => discovery.skipped.push(SkipCase {
                name,
                reason: format!("{count} rel=match links (multiple references are not supported)"),
            }),
        }
    }
    Ok(discovery)
}

/// A test document is an HTML or XML document whose stem is not a `-ref` reference.
fn is_test_document(name: &str) -> bool {
    let path = Path::new(name);
    let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
        return false;
    };
    if !matches!(
        extension.to_ascii_lowercase().as_str(),
        "html" | "xht" | "xhtml" | "xml"
    ) {
        return false;
    }
    let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
        return false;
    };
    !name.starts_with('.') && !stem.to_ascii_lowercase().ends_with("-ref")
}

/// Returns the conventional sibling reference for `test`.
///
/// The same extension wins first. HTML is the interoperable fallback because
/// older XHTML reftests often use an HTML reference; the remaining XML
/// extensions keep the search deterministic without consulting directory order.
fn sibling_reference(test: &Path) -> PathBuf {
    let stem = test
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    let test_extension = test
        .extension()
        .and_then(|value| value.to_str())
        .map_or_else(|| "html".to_owned(), str::to_ascii_lowercase);
    let mut extensions = vec![test_extension.as_str()];
    for extension in ["html", "xht", "xhtml", "xml"] {
        if !extensions.contains(&extension) {
            extensions.push(extension);
        }
    }
    let mut first = None;
    for extension in extensions {
        let candidate = test.with_file_name(format!("{stem}-ref.{extension}"));
        if first.is_none() {
            first = Some(candidate.clone());
        }
        if candidate.is_file() {
            return candidate;
        }
    }
    first.unwrap_or_else(|| test.with_file_name(format!("{stem}-ref.html")))
}

fn read_text(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Returns one entry per `<link rel="match">`: the href, or `None` when absent.
fn match_references(html: &str) -> Vec<Option<String>> {
    let mut references = Vec::new();
    for tag in link_tags(html) {
        let attributes = parse_attributes(tag);
        if attributes.get("rel").is_some_and(|rel| rel_has_match(rel)) {
            references.push(attributes.get("href").cloned());
        }
    }
    references
}

fn has_mismatch_reference(html: &str) -> bool {
    link_tags(html).iter().any(|tag| {
        let attributes = parse_attributes(tag);
        attributes.get("rel").is_some_and(|rel| {
            rel.split_ascii_whitespace()
                .any(|token| token.eq_ignore_ascii_case("mismatch"))
        })
    })
}

fn rel_has_match(rel: &str) -> bool {
    rel.split_ascii_whitespace()
        .any(|token| token.eq_ignore_ascii_case("match"))
}

/// Byte spans of `<link ...>` tags, quote-aware so a `>` inside a value cannot
/// end the tag early.
fn link_tags(html: &str) -> Vec<&str> {
    let lowered = html.to_ascii_lowercase();
    let bytes = html.as_bytes();
    let mut tags = Vec::new();
    let mut search = 0;
    while let Some(offset) = lowered[search..].find("<link") {
        let start = search + offset;
        let after = start + "<link".len();
        let boundary = bytes
            .get(after)
            .is_none_or(|byte| byte.is_ascii_whitespace() || matches!(byte, b'/' | b'>'));
        if !boundary {
            search = after;
            continue;
        }
        let Some(end) = find_tag_end(bytes, after) else {
            break;
        };
        tags.push(&html[start..=end]);
        search = end + 1;
    }
    tags
}

fn find_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut quote = None;
    let mut index = start;
    while let Some(&byte) = bytes.get(index) {
        match quote {
            Some(open) if byte == open => quote = None,
            Some(_) => {}
            None => match byte {
                b'"' | b'\'' => quote = Some(byte),
                b'>' => return Some(index),
                _ => {}
            },
        }
        index += 1;
    }
    None
}

fn parse_attributes(tag: &str) -> BTreeMap<String, String> {
    let bytes = tag.as_bytes();
    let mut attributes = BTreeMap::new();
    let mut index = 1;
    while index < bytes.len() && !is_attribute_space(bytes[index]) && bytes[index] != b'>' {
        index += 1;
    }
    while index < bytes.len() {
        while index < bytes.len() && is_attribute_space(bytes[index]) {
            index += 1;
        }
        if index >= bytes.len() || matches!(bytes[index], b'>' | b'/') {
            break;
        }
        let name_start = index;
        while index < bytes.len()
            && !is_attribute_space(bytes[index])
            && !matches!(bytes[index], b'=' | b'>')
        {
            index += 1;
        }
        let name = tag
            .get(name_start..index)
            .unwrap_or_default()
            .to_ascii_lowercase();
        while index < bytes.len() && is_attribute_space(bytes[index]) {
            index += 1;
        }
        let mut value = String::new();
        if bytes.get(index) == Some(&b'=') {
            index += 1;
            while index < bytes.len() && is_attribute_space(bytes[index]) {
                index += 1;
            }
            if let Some(quote @ (b'"' | b'\'')) = bytes.get(index).copied() {
                index += 1;
                let value_start = index;
                while index < bytes.len() && bytes[index] != quote {
                    index += 1;
                }
                tag.get(value_start..index)
                    .unwrap_or_default()
                    .clone_into(&mut value);
                if index < bytes.len() {
                    index += 1;
                }
            } else {
                let value_start = index;
                while index < bytes.len()
                    && !is_attribute_space(bytes[index])
                    && bytes[index] != b'>'
                {
                    index += 1;
                }
                tag.get(value_start..index)
                    .unwrap_or_default()
                    .clone_into(&mut value);
            }
        }
        attributes.entry(name).or_insert(value);
    }
    attributes
}

const fn is_attribute_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'\x0C')
}

fn resolve_reference(corpus_root: &Path, test_dir: &Path, href: &str) -> Result<PathBuf, String> {
    let target = href.split(['#', '?']).next().unwrap_or_default().trim();
    if target.is_empty() {
        return Err("reference href names no file".to_owned());
    }
    if target.starts_with("//") || has_url_scheme(target) {
        return Err(format!("external reference '{href}'"));
    }
    if target.contains('\\') {
        return Err(format!("reference path contains a backslash: '{href}'"));
    }
    let (mut segments, relative) = if let Some(rest) = target.strip_prefix('/') {
        (Vec::new(), rest)
    } else {
        let base = test_dir
            .strip_prefix(corpus_root)
            .map_err(|_| "test directory is outside the corpus root".to_owned())?;
        let mut parts = Vec::new();
        for component in base.components() {
            match component {
                Component::Normal(part) => parts.push(
                    part.to_str()
                        .ok_or("test directory path is not UTF-8")?
                        .to_owned(),
                ),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(
                        "test directory is not expressible relative to the corpus root".to_owned(),
                    );
                }
            }
        }
        (parts, target)
    };
    for segment in relative.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if segments.pop().is_none() {
                    return Err(format!("reference '{href}' climbs out of the corpus root"));
                }
            }
            other => segments.push(other.to_owned()),
        }
    }
    if segments.is_empty() {
        return Err(format!("reference href '{href}' names no file"));
    }
    let mut path = corpus_root.to_path_buf();
    for segment in segments {
        path.push(segment);
    }
    Ok(path)
}

fn has_url_scheme(value: &str) -> bool {
    let Some(index) = value.find(':') else {
        return false;
    };
    let scheme = &value[..index];
    let mut characters = scheme.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && characters.all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.')
        })
}

fn display_relative(path: &Path, root: &Path) -> String {
    path.strip_prefix(root).map_or_else(
        |_| {
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("<unknown>")
                .to_owned()
        },
        |relative| {
            relative
                .components()
                .filter_map(|component| match component {
                    Component::Normal(part) => part.to_str(),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("/")
        },
    )
}

// ---------------------------------------------------------------------------
// Rendering and comparison
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct Image {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Image {
    /// One straight RGBA pixel; outside the canvas is transparent black.
    fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        if x >= self.width || y >= self.height {
            return [0, 0, 0, 0];
        }
        let offset = (y as usize * self.width as usize + x as usize) * 4;
        match self.rgba.get(offset..offset + 4) {
            Some([red, green, blue, alpha]) => [*red, *green, *blue, *alpha],
            _ => [0, 0, 0, 0],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Comparison {
    max_channel_delta: u8,
    differing_pixels: u64,
    actual_size: (u32, u32),
    expected_size: (u32, u32),
}

fn compare_images(actual: &Image, expected: &Image) -> Comparison {
    let mut comparison = Comparison {
        max_channel_delta: 0,
        differing_pixels: 0,
        actual_size: (actual.width, actual.height),
        expected_size: (expected.width, expected.height),
    };
    if actual == expected {
        return comparison;
    }
    let width = actual.width.max(expected.width);
    let height = actual.height.max(expected.height);
    for y in 0..height {
        for x in 0..width {
            let lhs = actual.pixel(x, y);
            let rhs = expected.pixel(x, y);
            let delta = lhs
                .iter()
                .zip(rhs.iter())
                .map(|(left, right)| left.abs_diff(*right))
                .max()
                .unwrap_or(0);
            if delta > 0 {
                comparison.differing_pixels += 1;
                comparison.max_channel_delta = comparison.max_channel_delta.max(delta);
            }
        }
    }
    comparison
}

/// Inclusive endpoints of a WPT reftest `meta name="fuzzy"` content string.
///
/// `maxDifference=0-1` and bare `0-1` both mean the channel delta must be
/// between zero and one inclusive, as upstream WPT defines. A missing key does
/// not loosen that limit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct FuzzyAllowance {
    max_difference: Option<(u8, u8)>,
    total_pixels: Option<(u64, u64)>,
}

fn parse_fuzzy_content(content: &str) -> FuzzyAllowance {
    let mut allowance = FuzzyAllowance::default();
    // Reference-keyed values (`other-ref.html:0-1;0-10`) select one comparison
    // in a multi-reference test. Multi-reference execution is deliberately not
    // guessed here; treating that key as a global allowance would be worse than
    // ignoring it until references are modeled explicitly. Valid unprefixed
    // fuzzy content never contains a colon.
    if content.contains(':') {
        return allowance;
    }
    let parts: Vec<&str> = content.split(';').collect();
    if parts.len() != 2 {
        return allowance;
    }
    let mut named: Vec<(&str, (u64, u64))> = Vec::new();
    let mut positional = Vec::new();
    for part in parts {
        let (name, value) = match part.split_once('=') {
            Some((name, value)) => (Some(name.trim()), value),
            None => (None, part),
        };
        let Some(range) = fuzzy_range(value) else {
            return FuzzyAllowance::default();
        };
        if let Some(name) = name {
            if !matches!(name, "maxDifference" | "totalPixels")
                || named.iter().any(|(existing, _)| *existing == name)
            {
                return FuzzyAllowance::default();
            }
            named.push((name, range));
        } else {
            positional.push(range);
        }
    }
    let mut positional = positional.into_iter();
    for key in ["maxDifference", "totalPixels"] {
        let range = named
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, range)| *range)
            .or_else(|| positional.next());
        let Some((low, high)) = range else {
            continue;
        };
        if key == "maxDifference" {
            let high = u8::try_from(high.min(255)).unwrap_or(u8::MAX);
            let low = u8::try_from(low.min(u64::from(high))).unwrap_or(high);
            allowance.max_difference = Some((low, high));
        } else {
            allowance.total_pixels = Some((low, high));
        }
    }
    allowance
}

fn fuzzy_range(value: &str) -> Option<(u64, u64)> {
    let value = value.trim();
    let (low, high) = if let Some((low, high)) = value.split_once('-') {
        (
            low.trim().parse::<u64>().ok()?,
            high.trim().parse::<u64>().ok()?,
        )
    } else {
        let value = value.parse::<u64>().ok()?;
        (value, value)
    };
    (low <= high).then_some((low, high))
}

fn fuzzy_in_html(html: &str) -> FuzzyAllowance {
    let mut allowance = FuzzyAllowance::default();
    let mut rest = html;
    while let Some(start) = find_ascii_case(rest, "<meta") {
        let tag = &rest[start..];
        let end = tag.find('>').unwrap_or(tag.len());
        let tag = &tag[..end];
        if attr_equals(tag, "name", "fuzzy")
            && let Some(content) = attr_raw(tag, "content")
        {
            let parsed = parse_fuzzy_content(content);
            allowance.max_difference =
                merge_fuzzy_channel(allowance.max_difference, parsed.max_difference);
            allowance.total_pixels =
                merge_fuzzy_pixels(allowance.total_pixels, parsed.total_pixels);
        }
        rest = &rest[start + 1..];
    }
    allowance
}

fn merge_fuzzy_channel(left: Option<(u8, u8)>, right: Option<(u8, u8)>) -> Option<(u8, u8)> {
    match (left, right) {
        (Some((left_low, left_high)), Some((right_low, right_high))) => {
            Some((left_low.max(right_low), left_high.max(right_high)))
        }
        (Some(range), None) | (None, Some(range)) => Some(range),
        (None, None) => None,
    }
}

fn merge_fuzzy_pixels(left: Option<(u64, u64)>, right: Option<(u64, u64)>) -> Option<(u64, u64)> {
    match (left, right) {
        (Some((left_low, left_high)), Some((right_low, right_high))) => {
            Some((left_low.max(right_low), left_high.max(right_high)))
        }
        (Some(range), None) | (None, Some(range)) => Some(range),
        (None, None) => None,
    }
}

fn find_ascii_case(haystack: &str, needle: &str) -> Option<usize> {
    haystack
        .as_bytes()
        .windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

fn attr_equals(tag: &str, name: &str, expected: &str) -> bool {
    attr_raw(tag, name).is_some_and(|value| value.eq_ignore_ascii_case(expected))
}

fn attr_raw<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let bytes = tag.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if let Some(found) = find_ascii_case(&tag[index..], name) {
            let at = index + found;
            let after = at + name.len();
            let boundary_before = at == 0
                || !bytes[at - 1].is_ascii_alphanumeric()
                    && bytes[at - 1] != b'-'
                    && bytes[at - 1] != b'_';
            if boundary_before && tag[after..].trim_start().starts_with('=') {
                let value = tag[after..]
                    .trim_start()
                    .trim_start_matches('=')
                    .trim_start();
                return Some(unquote(value));
            }
            index = after;
        } else {
            break;
        }
    }
    None
}

fn unquote(value: &str) -> &str {
    let value = value.trim();
    if let Some(rest) = value.strip_prefix('"') {
        rest.split('"').next().unwrap_or(rest)
    } else if let Some(rest) = value.strip_prefix('\'') {
        rest.split('\'').next().unwrap_or(rest)
    } else {
        value.split_whitespace().next().unwrap_or(value)
    }
}

#[cfg(test)]
fn effective_limits(
    channel_threshold: u8,
    pixel_budget: u64,
    test_html: &str,
    reference_html: &str,
) -> (u8, u64) {
    let window = effective_window(channel_threshold, pixel_budget, test_html, reference_html);
    (window.threshold, window.pixel_budget)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DifferenceWindow {
    min_threshold: u8,
    threshold: u8,
    min_pixel_budget: u64,
    pixel_budget: u64,
}

fn effective_window(
    channel_threshold: u8,
    pixel_budget: u64,
    test_html: &str,
    reference_html: &str,
) -> DifferenceWindow {
    let test = fuzzy_in_html(test_html);
    let reference = fuzzy_in_html(reference_html);
    let threshold = channel_threshold
        .max(test.max_difference.map_or(0, |(_, high)| high))
        .max(reference.max_difference.map_or(0, |(_, high)| high));
    let min_threshold = test
        .max_difference
        .map_or(0, |(low, _)| low)
        .max(reference.max_difference.map_or(0, |(low, _)| low));
    let pixel_budget = pixel_budget
        .max(test.total_pixels.map_or(0, |(_, high)| high))
        .max(reference.total_pixels.map_or(0, |(_, high)| high));
    let min_pixel_budget = test
        .total_pixels
        .map_or(0, |(low, _)| low)
        .max(reference.total_pixels.map_or(0, |(low, _)| low));
    DifferenceWindow {
        min_threshold,
        threshold,
        min_pixel_budget,
        pixel_budget,
    }
}

impl Comparison {
    #[cfg(test)]
    fn verdict(self, threshold: u8, budget: u64) -> (Status, String) {
        self.verdict_within(DifferenceWindow {
            min_threshold: 0,
            threshold,
            min_pixel_budget: 0,
            pixel_budget: budget,
        })
    }

    fn verdict_within(self, window: DifferenceWindow) -> (Status, String) {
        if self.actual_size != self.expected_size {
            return (
                Status::Fail,
                format!(
                    "size mismatch: actual {}x{}, expected {}x{}",
                    self.actual_size.0,
                    self.actual_size.1,
                    self.expected_size.0,
                    self.expected_size.1
                ),
            );
        }
        if self.max_channel_delta > window.threshold {
            return (
                Status::Fail,
                format!(
                    "channel delta {} exceeds threshold {} ({} differing pixels)",
                    self.max_channel_delta, window.threshold, self.differing_pixels
                ),
            );
        }
        if self.differing_pixels > window.pixel_budget {
            return (
                Status::Fail,
                format!(
                    "{} differing pixels exceed budget {} (max channel delta {})",
                    self.differing_pixels, window.pixel_budget, self.max_channel_delta
                ),
            );
        }
        let exact = self.max_channel_delta == 0 && self.differing_pixels == 0;
        let exact_is_allowed = exact && (window.min_threshold == 0 || window.min_pixel_budget == 0);
        let inside_lower_bounds = self.max_channel_delta >= window.min_threshold
            && self.differing_pixels >= window.min_pixel_budget;
        if !exact_is_allowed && !inside_lower_bounds {
            return (
                Status::Fail,
                format!(
                    "channel delta {} or {} differing pixels is below the fuzzy range minimum {} / {}",
                    self.max_channel_delta,
                    self.differing_pixels,
                    window.min_threshold,
                    window.min_pixel_budget
                ),
            );
        }
        (Status::Pass, String::new())
    }
}

/// A matching PNG alone cannot detect a script that stopped before mutation
/// or an unsupported effect omitted on both sides of a comparison.
#[derive(Debug, Clone, Copy, Default)]
struct Side {
    size: (u32, u32),
    non_background_pixels: usize,
    scripts_executed: usize,
    script_errors: usize,
    unsupported_svg_elements: usize,
    reftest_wait: bool,
}

#[derive(Debug, Clone)]
enum RenderOutcome {
    Rendered {
        png: Vec<u8>,
        image: Image,
        side: Side,
    },
    Unsupported(String),
    Failed(String),
}

/// `.xht`, `.xhtml`, and `.xml` are XML. HTML parsing would keep a stylesheet's
/// `<![CDATA[` markers as CSS text.
fn is_xhtml_document(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "xht" | "xhtml" | "xml"
            )
        })
}

fn render_path(path: &Path, html: &str, suite: &SuiteOptions) -> RenderOutcome {
    let mut options = RenderOptions::with_resource_dirs(
        VIEWPORT_WIDTH,
        path.parent().map(Path::to_path_buf),
        Some(suite.corpus_root.clone()),
    );
    options.background = suite.background;
    options.viewport_height = VIEWPORT_HEIGHT;
    // WPT reftest screenshots capture the default 800x600 viewport even when
    // positioned descendants make the document scroll height taller.
    options.scroll = Some((0, 0));
    let rendered = if is_xhtml_document(path) {
        render_xhtml(html, &options)
    } else {
        render_html(html, &options)
    };
    match rendered {
        Ok(page) => match decode_png(&page.png) {
            Ok(image) => RenderOutcome::Rendered {
                png: page.png,
                side: Side {
                    size: (image.width(), image.height()),
                    non_background_pixels: non_background_pixels(image.rgba(), options.background),
                    scripts_executed: page.diagnostics.scripts_executed,
                    script_errors: page.diagnostics.script_errors,
                    unsupported_svg_elements: page.diagnostics.unsupported_svg_elements,
                    reftest_wait: page.diagnostics.reftest_wait,
                },
                image: Image {
                    width: image.width(),
                    height: image.height(),
                    rgba: image.rgba().to_vec(),
                },
            },
            Err(error) => RenderOutcome::Failed(format!("png decode failed: {error}")),
        },
        Err(error) => classify_render_error(&error),
    }
}

/// Count exact RGBA differences from the canvas before applying pair tolerances.
/// Spec: Aux Engine SPEC §24 (rendering evidence).
fn non_background_pixels(rgba: &[u8], background: LinearColor) -> usize {
    let pixel = background.to_rgba8_srgb();
    rgba.as_chunks::<4>()
        .0
        .iter()
        .filter(|&&p| p != pixel)
        .count()
}

fn classify_render_error(error: &RenderError) -> RenderOutcome {
    let unsupported = match error {
        RenderError::Layout(LayoutTreeError::Unsupported { property, value }) => {
            Some(format!("unsupported layout input {property}: {value}"))
        }
        RenderError::Layout(LayoutTreeError::Layout(LayoutError::Unsupported {
            property,
            value,
        })) => Some(format!("unsupported layout value {property}: {value}")),
        RenderError::Paint(PaintError::Unsupported(message)) => {
            Some(format!("unsupported paint feature: {message}"))
        }
        RenderError::Raster(RasterError::Unsupported(message)) => {
            Some(format!("unsupported raster feature: {message}"))
        }
        RenderError::Html(_)
        | RenderError::Styles(_)
        | RenderError::Layout(_)
        | RenderError::Paint(_)
        | RenderError::Raster(_)
        | RenderError::Font(_)
        | RenderError::Encode(_)
        | RenderError::Xml(_)
        | RenderError::Script(_)
        | RenderError::Network(_) => None,
    };
    match unsupported {
        Some(reason) => RenderOutcome::Unsupported(reason),
        None => RenderOutcome::Failed(error.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Suite execution
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct SuiteOptions {
    tests: PathBuf,
    corpus_root: PathBuf,
    out_dir: PathBuf,
    cwd: PathBuf,
    background: LinearColor,
    channel_threshold: u8,
    pixel_budget: u64,
    record_artifact_paths: bool,
    filter: Option<String>,
    limit: Option<usize>,
    suite: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Artifact {
    role: &'static str,
    sha256: String,
    path: Option<String>,
}

#[derive(Debug, Clone)]
struct CaseResult {
    name: String,
    status: Status,
    threshold: u8,
    pixel_budget: u64,
    max_channel_delta: Option<u8>,
    differing_pixels: Option<u64>,
    actual: Option<Side>,
    expected: Option<Side>,
    reason: Option<String>,
    artifacts: Vec<Artifact>,
}

impl CaseResult {
    fn skipped(name: String, threshold: u8, pixel_budget: u64, reason: String) -> Self {
        Self {
            name,
            status: Status::Skip,
            threshold,
            pixel_budget,
            max_channel_delta: None,
            differing_pixels: None,
            actual: None,
            expected: None,
            reason: Some(reason),
            artifacts: Vec::new(),
        }
    }
}

#[derive(Debug)]
struct Report {
    suite: String,
    background: LinearColor,
    threshold: u8,
    pixel_budget: u64,
    cases: Vec<CaseResult>,
}

impl Report {
    fn counters(&self) -> Counters {
        Counters::of(&self.cases)
    }
}

enum Selected {
    Pair(Pair),
    Skip(SkipCase),
}

impl Selected {
    fn name(&self) -> &str {
        match self {
            Self::Pair(pair) => &pair.name,
            Self::Skip(case) => &case.name,
        }
    }
}

fn run_suite(options: &SuiteOptions) -> Result<Report, String> {
    let mut discovery = discover_pairs(&options.tests, &options.corpus_root)?;
    discovery.selected(options.filter.as_deref());
    let mut selected: Vec<Selected> = Vec::new();
    selected.extend(discovery.pairs.into_iter().map(Selected::Pair));
    selected.extend(discovery.skipped.into_iter().map(Selected::Skip));
    selected.sort_by(|left, right| left.name().cmp(right.name()));
    if let Some(limit) = options.limit {
        selected.truncate(limit);
    }

    let mut cases = Vec::with_capacity(selected.len());
    for item in selected {
        cases.push(match item {
            Selected::Pair(pair) => execute_case(&pair, options)?,
            Selected::Skip(case) => CaseResult::skipped(
                case.name,
                options.channel_threshold,
                options.pixel_budget,
                case.reason,
            ),
        });
    }
    let counters = Counters::of(&cases);
    validate_counters(counters, cases.len())?;
    Ok(Report {
        suite: options.suite.clone(),
        background: options.background,
        threshold: options.channel_threshold,
        pixel_budget: options.pixel_budget,
        cases,
    })
}

fn execute_case(pair: &Pair, options: &SuiteOptions) -> Result<CaseResult, String> {
    let test_html = read_text(&pair.test)?;
    let reference_html = read_text(&pair.reference)?;
    let window = effective_window(
        options.channel_threshold,
        options.pixel_budget,
        &test_html,
        &reference_html,
    );
    let threshold = window.threshold;
    let pixel_budget = window.pixel_budget;
    let actual = render_path(&pair.test, &test_html, options);
    let expected = render_path(&pair.reference, &reference_html, options);
    let mut artifacts = Vec::new();
    let artifact_dir = options.out_dir.join(artifact_slug(&pair.name));
    let record_paths = options.record_artifact_paths;
    if let RenderOutcome::Rendered { png, .. } = &actual {
        record_artifact(
            &artifact_dir,
            "actual",
            png,
            &options.cwd,
            record_paths,
            &mut artifacts,
        )?;
    }
    if let RenderOutcome::Rendered { png, .. } = &expected {
        record_artifact(
            &artifact_dir,
            "expected",
            png,
            &options.cwd,
            record_paths,
            &mut artifacts,
        )?;
    }

    let mut case = CaseResult {
        name: pair.name.clone(),
        status: Status::Error,
        threshold,
        pixel_budget,
        max_channel_delta: None,
        differing_pixels: None,
        actual: outcome_side(&actual),
        expected: outcome_side(&expected),
        reason: None,
        artifacts,
    };

    match (actual, expected) {
        (
            RenderOutcome::Rendered {
                image: actual,
                side: actual_side,
                ..
            },
            RenderOutcome::Rendered {
                image: expected,
                side: expected_side,
                ..
            },
        ) => {
            if actual_side.reftest_wait || expected_side.reftest_wait {
                let side = if actual_side.reftest_wait {
                    "actual"
                } else {
                    "expected"
                };
                case.reason = Some(format!(
                    "{side}: reftest-wait class remained after the deterministic event loop idled"
                ));
            } else {
                let comparison = compare_images(&actual, &expected);
                let (status, reason) = comparison.verdict_within(window);
                case.status = status;
                case.max_channel_delta = Some(comparison.max_channel_delta);
                case.differing_pixels = Some(comparison.differing_pixels);
                if !reason.is_empty() {
                    case.reason = Some(reason);
                }
            }
        }
        (RenderOutcome::Unsupported(reason), _) => {
            case.reason = Some(format!("actual: {reason}"));
        }
        (_, RenderOutcome::Unsupported(reason)) => {
            case.reason = Some(format!("expected: {reason}"));
        }
        (RenderOutcome::Failed(detail), _) => {
            case.reason = Some(format!("actual: {detail}"));
        }
        (_, RenderOutcome::Failed(detail)) => {
            case.reason = Some(format!("expected: {detail}"));
        }
    }
    Ok(case)
}

const fn outcome_side(outcome: &RenderOutcome) -> Option<Side> {
    match outcome {
        RenderOutcome::Rendered { side, .. } => Some(*side),
        RenderOutcome::Unsupported(_) | RenderOutcome::Failed(_) => None,
    }
}

fn artifact_slug(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
                character
            } else {
                '-'
            }
        })
        .collect()
}

fn record_artifact(
    directory: &Path,
    role: &'static str,
    png: &[u8],
    cwd: &Path,
    record_path: bool,
    artifacts: &mut Vec<Artifact>,
) -> Result<(), String> {
    fs::create_dir_all(directory)
        .map_err(|error| format!("create {}: {error}", directory.display()))?;
    let file = directory.join(format!("{role}.png"));
    fs::write(&file, png).map_err(|error| format!("write {}: {error}", file.display()))?;
    artifacts.push(Artifact {
        role,
        sha256: sha256_hex(png),
        path: record_path.then(|| repo_relative(&file, cwd)).flatten(),
    });
    Ok(())
}

fn repo_relative(path: &Path, cwd: &Path) -> Option<String> {
    let relative = path.strip_prefix(cwd).ok()?;
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?.to_owned()),
            _ => return None,
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

// ---------------------------------------------------------------------------
// SHA-256 (FIPS 180-4), no external dependency
// ---------------------------------------------------------------------------

const SHA256_ROUND_CONSTANTS: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

fn sha256_hex(data: &[u8]) -> String {
    let digest = sha256(data);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut state: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for block in padded.as_chunks::<64>().0 {
        sha256_compress(&mut state, block);
    }

    let mut digest = [0_u8; 32];
    for (index, word) in state.iter().enumerate() {
        digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

#[allow(clippy::many_single_char_names)]
fn sha256_compress(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut schedule = [0_u32; 64];
    for (index, word) in block.as_chunks::<4>().0.iter().enumerate() {
        schedule[index] = u32::from_be_bytes(*word);
    }
    for index in 16..64 {
        let sigma0 = schedule[index - 15].rotate_right(7)
            ^ schedule[index - 15].rotate_right(18)
            ^ (schedule[index - 15] >> 3);
        let sigma1 = schedule[index - 2].rotate_right(17)
            ^ schedule[index - 2].rotate_right(19)
            ^ (schedule[index - 2] >> 10);
        schedule[index] = schedule[index - 16]
            .wrapping_add(sigma0)
            .wrapping_add(schedule[index - 7])
            .wrapping_add(sigma1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for index in 0..64 {
        let sigma1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let choice = (e & f) ^ (!e & g);
        let temp1 = h
            .wrapping_add(sigma1)
            .wrapping_add(choice)
            .wrapping_add(SHA256_ROUND_CONSTANTS[index])
            .wrapping_add(schedule[index]);
        let sigma0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let majority = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = sigma0.wrapping_add(majority);
        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }
    for (slot, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *slot = slot.wrapping_add(value);
    }
}

// ---------------------------------------------------------------------------
// Receipt JSON
// ---------------------------------------------------------------------------

fn receipt_json(report: &Report) -> String {
    let counters = report.counters();
    let mut root = BTreeMap::new();
    root.insert("schema".to_owned(), JsonValue::String(SCHEMA.to_owned()));
    root.insert("harness".to_owned(), JsonValue::String(HARNESS.to_owned()));
    root.insert("suite".to_owned(), JsonValue::String(report.suite.clone()));

    let mut viewport = BTreeMap::new();
    viewport.insert("width".to_owned(), JsonValue::Number(VIEWPORT_WIDTH));
    viewport.insert("height".to_owned(), JsonValue::Number(VIEWPORT_HEIGHT));
    root.insert("viewport".to_owned(), JsonValue::Object(viewport));

    let mut policy = BTreeMap::new();
    policy.insert(
        "channel_threshold".to_owned(),
        JsonValue::Number(f64::from(report.threshold)),
    );
    policy.insert("pixel_budget".to_owned(), json_u64(report.pixel_budget));
    let [r, g, b, a] = report.background.to_rgba8_srgb();
    let background = if a == u8::MAX {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    };
    policy.insert("background".to_owned(), JsonValue::String(background));
    root.insert("policy".to_owned(), JsonValue::Object(policy));

    root.insert(
        "tests".to_owned(),
        JsonValue::Array(report.cases.iter().map(case_json).collect()),
    );
    root.insert("passed".to_owned(), json_count(counters.passed));
    root.insert("failed".to_owned(), json_count(counters.failed));
    root.insert("errors".to_owned(), json_count(counters.errors));
    root.insert("skipped".to_owned(), json_count(counters.skipped));
    root.insert("total".to_owned(), json_count(counters.total()));
    root.insert("executed".to_owned(), json_count(counters.executed()));
    format!("{}\n", to_json_string_pretty(&JsonValue::Object(root)))
}

fn case_json(case: &CaseResult) -> JsonValue {
    let mut row = BTreeMap::new();
    row.insert("name".to_owned(), JsonValue::String(case.name.clone()));
    row.insert(
        "status".to_owned(),
        JsonValue::String(case.status.as_str().to_owned()),
    );
    row.insert(
        "threshold".to_owned(),
        JsonValue::Number(f64::from(case.threshold)),
    );
    row.insert("pixel_budget".to_owned(), json_u64(case.pixel_budget));
    if let Some(delta) = case.max_channel_delta {
        row.insert(
            "max_channel_delta".to_owned(),
            JsonValue::Number(f64::from(delta)),
        );
    }
    if let Some(pixels) = case.differing_pixels {
        row.insert("differing_pixels".to_owned(), json_u64(pixels));
    }
    for (role, side) in [("actual", case.actual), ("expected", case.expected)] {
        if let Some(side) = side {
            let (width, height) = side.size;
            row.insert(
                format!("{role}_size"),
                JsonValue::String(format!("{width}x{height}")),
            );
            for (name, count) in [
                ("non_background_pixels", side.non_background_pixels),
                ("scripts_executed", side.scripts_executed),
                ("script_errors", side.script_errors),
                ("unsupported_svg_elements", side.unsupported_svg_elements),
            ] {
                row.insert(format!("{role}_{name}"), json_count(count));
            }
        }
    }
    if let Some(reason) = &case.reason {
        row.insert("reason".to_owned(), JsonValue::String(reason.clone()));
    }
    if !case.artifacts.is_empty() {
        let mut hashes = BTreeMap::new();
        let mut paths = BTreeMap::new();
        for artifact in &case.artifacts {
            hashes.insert(
                artifact.role.to_owned(),
                JsonValue::String(artifact.sha256.clone()),
            );
            if let Some(path) = &artifact.path {
                let mut entry = BTreeMap::new();
                entry.insert("path".to_owned(), JsonValue::String(path.clone()));
                paths.insert(artifact.role.to_owned(), JsonValue::Object(entry));
            }
        }
        row.insert("artifact_hashes".to_owned(), JsonValue::Object(hashes));
        if !paths.is_empty() {
            row.insert("artifacts".to_owned(), JsonValue::Object(paths));
        }
    }
    JsonValue::Object(row)
}

#[allow(clippy::cast_precision_loss)]
fn json_count(value: usize) -> JsonValue {
    JsonValue::Number(value as f64)
}

#[allow(clippy::cast_precision_loss)]
fn json_u64(value: u64) -> JsonValue {
    JsonValue::Number(value as f64)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static NEXT_TREE: AtomicU64 = AtomicU64::new(0);

    struct TempTree {
        root: PathBuf,
    }

    impl TempTree {
        fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
            let unique = NEXT_TREE.fetch_add(1, Ordering::Relaxed);
            let root = env::temp_dir().join(format!(
                "ae-wpt-reftest-{}-{label}-{unique}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root)?;
            Ok(Self { root })
        }

        fn path(&self, name: &str) -> PathBuf {
            self.root.join(name)
        }

        fn write(&self, name: &str, contents: &str) -> Result<(), Box<dyn std::error::Error>> {
            fs::write(self.path(name), contents)?;
            Ok(())
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn solid(width: u32, height: u32, pixel: [u8; 4]) -> Image {
        let count = usize::try_from(width).unwrap_or(0) * usize::try_from(height).unwrap_or(0);
        let mut rgba = Vec::with_capacity(count * 4);
        for _ in 0..count {
            rgba.extend_from_slice(&pixel);
        }
        Image {
            width,
            height,
            rgba,
        }
    }

    fn render_options(root: &Path) -> SuiteOptions {
        SuiteOptions {
            tests: root.to_path_buf(),
            corpus_root: root.to_path_buf(),
            out_dir: root.join("artifacts"),
            cwd: root.to_path_buf(),
            background: LinearColor::WHITE,
            channel_threshold: DEFAULT_CHANNEL_THRESHOLD,
            pixel_budget: DEFAULT_PIXEL_BUDGET,
            record_artifact_paths: true,
            filter: None,
            limit: None,
            suite: "unit".to_owned(),
        }
    }

    #[test]
    fn sha256_matches_fips_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn identical_images_pass() {
        let image = solid(3, 2, [10, 20, 30, 255]);
        let (status, reason) = compare_images(&image, &image).verdict(0, 0);
        assert_eq!(status, Status::Pass);
        assert_eq!(reason, "");
    }

    #[test]
    fn a_delta_at_the_threshold_passes_within_the_pixel_budget() {
        let actual = solid(2, 1, [255, 0, 0, 255]);
        let expected = solid(2, 1, [254, 0, 0, 255]);
        // Both pixels differ by one step: the magnitude is within the channel
        // threshold, and the count is within the budget.
        assert_eq!(
            compare_images(&actual, &expected).verdict(1, 2).0,
            Status::Pass
        );
        // The budget is a hard count: one pixel over fails.
        assert_eq!(
            compare_images(&actual, &expected).verdict(1, 1).0,
            Status::Fail
        );
        let (status, reason) = compare_images(&actual, &expected).verdict(0, 2);
        assert_eq!(status, Status::Fail);
        assert!(reason.contains("channel delta 1 exceeds threshold 0"));
    }

    #[test]
    fn fuzzy_metadata_allows_its_own_range_and_does_not_change_the_default() {
        let actual = solid(1, 1, [128, 0, 0, 255]);
        let expected = solid(1, 1, [127, 0, 0, 255]);
        let html = r#"<meta name="fuzzy" content="maxDifference=0-1;totalPixels=0-10">"#;
        let (threshold, budget) = effective_limits(0, 0, html, "");
        assert_eq!((threshold, budget), (1, 10));
        assert_eq!(
            compare_images(&actual, &expected)
                .verdict(threshold, budget)
                .0,
            Status::Pass
        );
        let strict = r#"<meta name="fuzzy" content="maxDifference=0-0;totalPixels=0-10">"#;
        let (threshold, budget) = effective_limits(0, 0, strict, "");
        assert_eq!(
            compare_images(&actual, &expected)
                .verdict(threshold, budget)
                .0,
            Status::Fail
        );
        let (threshold, budget) = effective_limits(0, 0, "<meta name=viewport>", "");
        assert_eq!((threshold, budget), (0, 0));
        assert_eq!(
            compare_images(&actual, &expected)
                .verdict(threshold, budget)
                .0,
            Status::Fail
        );
        let reference = r"<meta name='fuzzy' content='maxDifference=2;totalPixels=4'>";
        assert_eq!(effective_limits(0, 0, "", reference), (2, 4));
        assert_eq!(
            effective_limits(5, 1, html, reference),
            (5, 10),
            "an explicit command-line limit stays when it is already looser"
        );
    }

    #[test]
    fn positional_fuzzy_ranges_and_lower_bounds_follow_upstream_wpt() {
        let html = r#"<meta name="fuzzy" content="0-1;0-10">"#;
        assert_eq!(effective_limits(0, 0, html, ""), (1, 10));

        let required = r#"<meta name="fuzzy" content="maxDifference=1-1;totalPixels=1-1">"#;
        let window = effective_window(0, 0, required, "");
        let identical = solid(1, 1, [10, 0, 0, 255]);
        let (status, reason) = compare_images(&identical, &identical).verdict_within(window);
        assert_eq!(status, Status::Fail);
        assert!(reason.contains("below the fuzzy range minimum"));

        let changed = solid(1, 1, [11, 0, 0, 255]);
        assert_eq!(
            compare_images(&identical, &changed)
                .verdict_within(window)
                .0,
            Status::Pass
        );
    }

    #[test]
    fn mismatch_links_are_explicit_skips_not_positive_siblings()
    -> Result<(), Box<dyn std::error::Error>> {
        let tree = TempTree::new("mismatch")?;
        tree.write(
            "case.html",
            r#"<!doctype html><link rel="mismatch" href="case-ref.html"><div></div>"#,
        )?;
        tree.write("case-ref.html", "<!doctype html><div></div>")?;

        let discovery = discover_pairs(&tree.root, &tree.root)?;
        assert_eq!(discovery.pairs.len(), 0);
        assert_eq!(discovery.skipped.len(), 1);
        assert_eq!(discovery.skipped[0].name, "case.html");
        assert!(discovery.skipped[0].reason.contains("rel=mismatch"));
        Ok(())
    }

    #[test]
    fn a_delta_over_the_threshold_fails_even_with_a_budget() {
        let actual = solid(1, 1, [0, 0, 250, 255]);
        let expected = solid(1, 1, [0, 0, 0, 255]);
        let (status, reason) = compare_images(&actual, &expected).verdict(1, 100);
        assert_eq!(status, Status::Fail);
        assert!(reason.contains("channel delta 250"));
    }

    #[test]
    fn the_pixel_budget_is_the_number_of_differing_pixels() {
        let mut actual = solid(3, 1, [0, 0, 0, 255]);
        // Two of the three pixels differ by one channel step.
        actual.rgba[0] = 1;
        actual.rgba[4] = 1;
        let expected = solid(3, 1, [0, 0, 0, 255]);
        assert_eq!(
            compare_images(&actual, &expected).verdict(1, 1).0,
            Status::Fail
        );
        assert_eq!(
            compare_images(&actual, &expected).verdict(1, 2).0,
            Status::Pass
        );
    }

    #[test]
    fn a_size_mismatch_fails() {
        let actual = solid(2, 2, [0, 0, 0, 255]);
        let expected = solid(2, 1, [0, 0, 0, 255]);
        let (status, reason) = compare_images(&actual, &expected).verdict(255, 100);
        assert_eq!(status, Status::Fail);
        assert!(reason.contains("size mismatch: actual 2x2, expected 2x1"));
        let comparison = compare_images(&actual, &expected);
        assert_ne!(comparison.actual_size, comparison.expected_size);
        assert_eq!(comparison.differing_pixels, 2);
    }

    #[test]
    fn comparison_reads_outside_canvases_as_transparent() {
        let actual = solid(1, 1, [0, 0, 0, 255]);
        let expected = solid(2, 1, [0, 0, 0, 255]);
        let comparison = compare_images(&actual, &expected);
        // The one actual pixel matches; the missing pixel differs by 255 alpha.
        assert_eq!(comparison.max_channel_delta, 255);
        assert_eq!(comparison.differing_pixels, 1);
    }

    #[test]
    fn test_documents_exclude_references_and_non_documents() {
        assert!(is_test_document("border-radius-012.html"));
        assert!(is_test_document("border-radius-012.xht"));
        assert!(is_test_document("border-radius-012.xhtml"));
        assert!(is_test_document("border-radius-012.xml"));
        assert!(!is_test_document("border-radius-012-ref.html"));
        assert!(!is_test_document("border-radius-012-ref.xht"));
        assert!(!is_test_document("notes.txt"));
        assert!(!is_test_document(".hidden.html"));
    }

    #[test]
    fn parses_quoted_and_unquoted_link_attributes() {
        assert_eq!(
            match_references(r#"<link rel="match" href="a-ref.html">"#),
            vec![Some("a-ref.html".to_owned())]
        );
        assert_eq!(
            match_references("<LINK REL='match' HREF='b-ref.html'>"),
            vec![Some("b-ref.html".to_owned())]
        );
        assert_eq!(
            match_references("<link rel=match href=c-ref.html>"),
            vec![Some("c-ref.html".to_owned())]
        );
        assert_eq!(
            match_references(
                r#"<link rel="author" href="x"><link rel="match noopener" href="d.html">"#
            ),
            vec![Some("d.html".to_owned())]
        );
        assert_eq!(match_references(r#"<link rel="match">"#), vec![None]);
    }

    #[test]
    fn resolves_relative_root_relative_and_rejects_external_references() {
        let root = Path::new("/corpus");
        let directory = Path::new("/corpus/css/css-color");
        assert_eq!(
            resolve_reference(root, directory, "greentext-ref.html?x=1#frag").unwrap_or_default(),
            PathBuf::from("/corpus/css/css-color/greentext-ref.html")
        );
        assert_eq!(
            resolve_reference(root, directory, "/css/support/ref.html").unwrap_or_default(),
            PathBuf::from("/corpus/css/support/ref.html")
        );
        assert_eq!(
            resolve_reference(root, directory, "../support/ref.html").unwrap_or_default(),
            PathBuf::from("/corpus/css/support/ref.html")
        );
        assert!(resolve_reference(root, directory, "https://example.com/ref.html").is_err());
        assert!(resolve_reference(root, directory, "../../..").is_err());
        assert!(resolve_reference(root, directory, "#frag").is_err());
    }

    #[test]
    fn discovers_sibling_and_declared_references() -> Result<(), Box<dyn std::error::Error>> {
        let tree = TempTree::new("discover")?;
        tree.write("a.html", "<!doctype html><div></div>")?;
        tree.write("a-ref.html", "<!doctype html><div></div>")?;
        tree.write(
            "b.html",
            r#"<!doctype html><link rel="match" href="shared.html"><div></div>"#,
        )?;
        tree.write("shared.html", "<!doctype html><div></div>")?;
        tree.write(
            "c.html",
            r#"<!doctype html><link rel="match" href="missing.html">"#,
        )?;
        tree.write("d.html", "<!doctype html><p>not a reftest</p>")?;

        let discovery = discover_pairs(&tree.root, &tree.root)?;
        let names: Vec<&str> = discovery
            .pairs
            .iter()
            .map(|pair| pair.name.as_str())
            .collect();
        // `shared.html` is a reference, not a test: it has no match link and no
        // `-ref` sibling, so it is not selected.
        assert_eq!(names, vec!["a.html", "b.html"]);
        assert_eq!(discovery.pairs[0].reference, tree.path("a-ref.html"));
        assert_eq!(discovery.pairs[1].reference, tree.path("shared.html"));
        assert_eq!(discovery.skipped.len(), 1);
        assert_eq!(discovery.skipped[0].name, "c.html");
        assert!(discovery.skipped[0].reason.contains("missing reference"));
        Ok(())
    }

    #[test]
    fn discovers_nested_xhtml_and_relative_references() -> Result<(), Box<dyn std::error::Error>> {
        let tree = TempTree::new("recursive")?;
        fs::create_dir_all(tree.path("nested/refs"))?;
        tree.write("z.html", "<!doctype html><div></div>")?;
        tree.write("z-ref.html", "<!doctype html><div></div>")?;
        tree.write(
            "nested/a.xht",
            r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><link rel="match" href="refs/a-ref.xht" /></head><body /></html>"#,
        )?;
        tree.write(
            "nested/refs/a-ref.xht",
            r#"<html xmlns="http://www.w3.org/1999/xhtml"><body /></html>"#,
        )?;

        let discovery = discover_pairs(&tree.root, &tree.root)?;
        let names: Vec<&str> = discovery
            .pairs
            .iter()
            .map(|pair| pair.name.as_str())
            .collect();
        assert_eq!(names, vec!["nested/a.xht", "z.html"]);
        assert_eq!(
            discovery.pairs[0].reference,
            tree.path("nested/refs/a-ref.xht")
        );
        Ok(())
    }

    #[test]
    fn xhtml_sibling_reference_falls_back_to_html() -> Result<(), Box<dyn std::error::Error>> {
        let tree = TempTree::new("xhtml-sibling")?;
        tree.write(
            "case.xht",
            r#"<html xmlns="http://www.w3.org/1999/xhtml" />"#,
        )?;
        tree.write("case-ref.html", "<!doctype html><div></div>")?;

        let discovery = discover_pairs(&tree.root, &tree.root)?;
        assert_eq!(discovery.pairs.len(), 1);
        assert_eq!(discovery.pairs[0].reference, tree.path("case-ref.html"));
        Ok(())
    }

    #[test]
    fn filter_and_limit_select_after_sorting() -> Result<(), Box<dyn std::error::Error>> {
        let tree = TempTree::new("select")?;
        tree.write("b.html", "<!doctype html><div></div>")?;
        tree.write("b-ref.html", "<!doctype html><div></div>")?;
        tree.write("a.html", "<!doctype html><div></div>")?;
        tree.write("a-ref.html", "<!doctype html><div></div>")?;
        let mut options = render_options(&tree.root);
        options.filter = Some("b".to_owned());
        options.limit = Some(1);
        let report = run_suite(&options)?;
        assert_eq!(report.cases.len(), 1);
        assert_eq!(report.cases[0].name, "b.html");
        Ok(())
    }

    #[test]
    fn receipt_is_deterministic_and_cross_checked() -> Result<(), Box<dyn std::error::Error>> {
        let case = CaseResult {
            name: "case.html".to_owned(),
            status: Status::Pass,
            threshold: 0,
            pixel_budget: 0,
            max_channel_delta: Some(0),
            differing_pixels: Some(0),
            actual: Some(Side {
                size: (40, 20),
                ..Side::default()
            }),
            expected: Some(Side {
                size: (40, 20),
                ..Side::default()
            }),
            reason: None,
            artifacts: vec![
                Artifact {
                    role: "actual",
                    sha256: "a".repeat(64),
                    path: Some("artifacts/case.html/actual.png".to_owned()),
                },
                Artifact {
                    role: "expected",
                    sha256: "b".repeat(64),
                    path: Some("artifacts/case.html/expected.png".to_owned()),
                },
            ],
        };
        let report = Report {
            suite: "unit".to_owned(),
            background: LinearColor::WHITE,
            threshold: 0,
            pixel_budget: 0,
            cases: vec![case],
        };
        let first = receipt_json(&report);
        let second = receipt_json(&report);
        assert_eq!(first, second);

        let parsed = ae_specgen::parse_json(&first).map_err(|error| error.to_string())?;
        let object = parsed.as_object().ok_or("receipt is not an object")?;
        assert_eq!(
            object.get("schema").and_then(JsonValue::as_str),
            Some(SCHEMA)
        );
        assert_eq!(object.get("total").and_then(JsonValue::as_u64), Some(1));
        assert_eq!(object.get("executed").and_then(JsonValue::as_u64), Some(1));
        assert_eq!(object.get("passed").and_then(JsonValue::as_u64), Some(1));
        assert_eq!(object.get("skipped").and_then(JsonValue::as_u64), Some(0));
        let rows = object
            .get("tests")
            .and_then(JsonValue::as_array)
            .ok_or("tests is not an array")?;
        assert_eq!(rows.len(), 1);
        Ok(())
    }

    #[test]
    fn rejects_inconsistent_counters() {
        let counters = Counters {
            passed: 1,
            failed: 0,
            errors: 0,
            skipped: 0,
        };
        assert!(validate_counters(counters, 2).is_err());
        assert!(validate_counters(counters, 1).is_ok());
    }

    #[test]
    fn classifies_typed_unsupported_render_errors() -> Result<(), Box<dyn std::error::Error>> {
        let error = RenderError::Paint(PaintError::Unsupported("dotted borders".to_owned()));
        match classify_render_error(&error) {
            RenderOutcome::Unsupported(reason) => {
                assert!(reason.contains("unsupported paint feature: dotted borders"));
            }
            other => return Err(format!("expected unsupported, got {other:?}").into()),
        }
        let error = RenderError::Layout(LayoutTreeError::Unsupported {
            property: "display".to_owned(),
            value: "grid".to_owned(),
        });
        match classify_render_error(&error) {
            RenderOutcome::Unsupported(reason) => {
                assert!(reason.contains("unsupported layout input display: grid"));
            }
            other => return Err(format!("expected unsupported, got {other:?}").into()),
        }
        let error = RenderError::Layout(LayoutTreeError::Layout(LayoutError::Unsupported {
            property: "left".to_owned(),
            value: "auto".to_owned(),
        }));
        match classify_render_error(&error) {
            RenderOutcome::Unsupported(reason) => {
                assert!(reason.contains("unsupported layout value left: auto"));
            }
            other => return Err(format!("expected unsupported, got {other:?}").into()),
        }
        Ok(())
    }

    #[test]
    fn renders_an_identical_pair_and_writes_hashed_artifacts()
    -> Result<(), Box<dyn std::error::Error>> {
        let tree = TempTree::new("render")?;
        let html = "<!doctype html><html><head><style>\
                    html, body { margin: 0 }\
                    div { width: 40px; height: 20px; background-color: rgb(32, 64, 96) }\
                    </style></head><body><div></div></body></html>";
        tree.write("case.html", html)?;
        tree.write("case-ref.html", html)?;
        let options = render_options(&tree.root);
        let report = run_suite(&options)?;
        assert_eq!(report.cases.len(), 1);
        let case = &report.cases[0];
        assert_eq!(case.status, Status::Pass);
        assert_eq!(case.max_channel_delta, Some(0));
        assert_eq!(case.artifacts.len(), 2);
        assert_eq!(
            case.artifacts[0].path.as_deref(),
            Some("artifacts/case.html/actual.png")
        );
        assert_eq!(case.artifacts[0].sha256.len(), 64);
        assert!(tree.path("artifacts/case.html/actual.png").is_file());
        assert!(tree.path("artifacts/case.html/expected.png").is_file());

        let first = receipt_json(&report);
        let second = receipt_json(&run_suite(&options)?);
        assert_eq!(first, second);
        assert!(first.contains("\"actual_non_background_pixels\": 800"));
        assert!(first.contains("\"expected_non_background_pixels\": 800"));
        Ok(())
    }

    #[test]
    fn screenshots_are_clipped_to_the_800x600_viewport() -> Result<(), Box<dyn std::error::Error>> {
        let tree = TempTree::new("viewport")?;
        let html = "<!doctype html><html><head><style>\
                    html, body { margin: 0 }\
                    div { width: 40px; height: 2000px; background-color: rgb(32, 64, 96) }\
                    </style></head><body><div></div></body></html>";
        tree.write("tall.html", html)?;
        tree.write("tall-ref.html", html)?;
        let options = render_options(&tree.root);
        let report = run_suite(&options)?;
        let case = &report.cases[0];
        assert_eq!(case.status, Status::Pass);
        assert_eq!(case.actual.as_ref().map(|side| side.size), Some((800, 600)));
        assert_eq!(
            case.expected.as_ref().map(|side| side.size),
            Some((800, 600))
        );
        Ok(())
    }

    #[test]
    fn visible_pixels_follow_the_policy_background_on_each_side()
    -> Result<(), Box<dyn std::error::Error>> {
        let tree = TempTree::new("background")?;
        tree.write("case.html", "<!doctype html><body>")?;
        tree.write(
            "case-ref.html",
            "<!doctype html><div style='width:3px;height:2px;background:white'></div>",
        )?;
        let mut options = render_options(&tree.root);
        options.background = LinearColor::BLACK;
        options.channel_threshold = 255;
        options.pixel_budget = 6;
        let report = run_suite(&options)?;
        let case = &report.cases[0];
        assert_eq!(case.status, Status::Pass);
        assert_eq!(
            case.actual.ok_or("missing actual")?.non_background_pixels,
            0
        );
        assert_eq!(
            case.expected
                .ok_or("missing reference")?
                .non_background_pixels,
            6
        );
        assert!(receipt_json(&report).contains("\"background\": \"#000000\""));
        Ok(())
    }

    #[test]
    fn alpha_and_single_channel_steps_count_before_fuzzy_matching() {
        let rgba = [0, 0, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0];
        assert_eq!(non_background_pixels(&rgba, LinearColor::TRANSPARENT), 2);
    }

    #[test]
    fn identical_pixels_retain_independent_script_failures()
    -> Result<(), Box<dyn std::error::Error>> {
        let tree = TempTree::new("script-errors")?;
        tree.write(
            "case.html",
            "<!doctype html><script>throw new Error('failed')</script><body>",
        )?;
        tree.write("case-ref.html", "<!doctype html><body>")?;
        let report = run_suite(&render_options(&tree.root))?;
        let case = &report.cases[0];
        assert_eq!(case.status, Status::Pass);
        assert_eq!(case.actual.ok_or("actual not rendered")?.script_errors, 1);
        assert_eq!(
            case.expected.ok_or("reference not rendered")?.script_errors,
            0
        );
        let json = receipt_json(&report);
        assert!(json.contains("\"actual_script_errors\": 1"));
        assert!(json.contains("\"expected_script_errors\": 0"));
        Ok(())
    }

    #[test]
    fn artifact_paths_can_be_left_out_of_the_receipt() -> Result<(), Box<dyn std::error::Error>> {
        let tree = TempTree::new("nopaths")?;
        let html = "<!doctype html><html><body style=\"margin:0\">\
                    <div style=\"width:10px;height:10px;background:#123456\"></div>\
                    </body></html>";
        tree.write("case.html", html)?;
        tree.write("case-ref.html", html)?;
        let mut options = render_options(&tree.root);
        options.record_artifact_paths = false;
        let report = run_suite(&options)?;
        assert_eq!(report.cases[0].status, Status::Pass);
        assert!(
            report.cases[0]
                .artifacts
                .iter()
                .all(|artifact| artifact.path.is_none())
        );
        let json = receipt_json(&report);
        assert!(!json.contains("\"artifacts\""));
        assert!(json.contains("\"artifact_hashes\""));
        // The PNGs are still written and hashed; only the path receipt is gone.
        assert!(tree.path("artifacts/case.html/actual.png").is_file());
        Ok(())
    }

    #[test]
    fn parses_artifact_paths_mode() -> Result<(), String> {
        let base = vec![
            "runner".to_owned(),
            "--tests".to_owned(),
            "corpus".to_owned(),
            "--out".to_owned(),
            "out.json".to_owned(),
        ];
        let parsed = parse_args(&base)?;
        assert!(parsed.artifact_paths);

        let mut omitted = base.clone();
        omitted.extend(["--artifact-paths".to_owned(), "none".to_owned()]);
        assert!(!parse_args(&omitted)?.artifact_paths);

        let mut invalid = base;
        invalid.extend(["--artifact-paths".to_owned(), "sometimes".to_owned()]);
        assert!(parse_args(&invalid).is_err());
        Ok(())
    }
}
