#![forbid(unsafe_code)]

//! Executable corpus smoke drivers for WPT, Test262, and html5lib.
//!
//! These drivers are intentionally small but real: they discover corpus files, invoke an explicit
//! adapter executable in a subprocess with a timeout, parse its structured output through the same
//! harness types used by the full suites, execute comparisons/ratchets, emit deterministic evidence,
//! and return nonzero on harness or adapter failure. Fixture adapters under `tools/testing/fixtures`
//! are smoke-test doubles, not upstream reference engines.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use ae_specgen::json::{JsonValue, parse_json};
use ae_testing::html5lib::{
    Html5libExecutionError, HtmlParseError, HtmlTokenizerExecutor, HtmlTreeBuilderExecutor,
    TokenizerOutput, TokenizerRunConfig, TreeBuilderOutput, load_tokenizer_test,
    load_tree_construction_dat, parse_expected_tree, parse_html_token, run_tokenizer_cases,
    run_tree_construction_cases,
};
use ae_testing::test262::{
    JsCompletion, Test262Case, Test262ExecutionError, Test262Executor, Test262Tier,
    load_test262_cases, run_test262_parity_matrix, test262_parity_matrix_json,
};
use ae_testing::wasm_suite::load_wast;
use ae_testing::wpt::{
    WptExclusions, WptFyiReport, WptStatus, WptSubtestResult, WptTestResult, evaluate_wpt_ratchet,
    wpt_ratchet_outcome_json,
};

const TIMEOUT: Duration = Duration::from_secs(3);

fn main() {
    if let Err(err) = run() {
        let _ = writeln!(std::io::stderr().lock(), "corpus-smoke: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    let mode = args.first().map(String::as_str).ok_or_else(usage)?;
    let adapter = option_value(&args, "--adapter")?;
    let corpus = PathBuf::from(option_value(&args, "--tests")?);
    let out = PathBuf::from(option_value(&args, "--out")?);
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    match mode {
        "wpt" => smoke_wpt(&adapter, &corpus, &out),
        "test262" => smoke_test262(&adapter, &corpus, &out),
        "html5lib-tree" => smoke_html_tree(&adapter, &corpus, &out),
        "html5lib-tokenizer" => smoke_html_tokenizer(&adapter, &corpus, &out),
        "html5lib-parse" => smoke_html_parse_only(&corpus, &out),
        "wasm-parse" => smoke_wasm_parse_only(&corpus, &out),
        _ => Err(usage()),
    }
}

fn usage() -> String {
    "usage: corpus_smoke <wpt|test262|html5lib-tree|html5lib-tokenizer> --adapter EXE --tests DIR --out FILE".to_owned()
}

fn option_value(args: &[String], name: &str) -> Result<String, String> {
    let pos = args
        .iter()
        .position(|arg| arg == name)
        .ok_or_else(|| format!("missing {name}"))?;
    args.get(pos + 1)
        .cloned()
        .ok_or_else(|| format!("missing value for {name}"))
}

fn invoke(adapter: &str, args: &[String]) -> Result<String, String> {
    let mut child = Command::new(adapter)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn adapter '{adapter}': {e}"))?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| format!("wait adapter: {e}"))? {
            let output = child
                .wait_with_output()
                .map_err(|e| format!("collect adapter output: {e}"))?;
            if !status.success() {
                return Err(format!(
                    "adapter '{adapter}' exited {status}: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            return String::from_utf8(output.stdout)
                .map_err(|_| "adapter stdout is not UTF-8".to_owned());
        }
        if start.elapsed() >= TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "adapter '{adapter}' timed out after {}ms",
                TIMEOUT.as_millis()
            ));
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn files_with_extension(root: &Path, extension: &str) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    collect(root, extension, &mut out)?;
    out.sort();
    if out.is_empty() {
        return Err(format!(
            "no '*.{extension}' corpus files under {}",
            root.display()
        ));
    }
    Ok(out)
}

fn collect(dir: &Path, extension: &str, out: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| format!("list {}: {e}", dir.display()))? {
        let path = entry
            .map_err(|e| format!("read directory entry: {e}"))?
            .path();
        if path.is_dir() {
            collect(&path, extension, out)?;
        } else if path.extension().and_then(|x| x.to_str()) == Some(extension) {
            out.push(path);
        }
    }
    Ok(())
}

fn write(path: &Path, text: String) -> Result<(), String> {
    fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))
}

fn smoke_wpt(adapter: &str, corpus: &Path, out: &Path) -> Result<(), String> {
    let mut rows = Vec::new();
    for path in files_with_extension(corpus, "html")? {
        let rel = format!(
            "/{}",
            path.strip_prefix(corpus)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/")
        );
        let status_text = invoke(adapter, std::slice::from_ref(&rel))?;
        let pass = status_text.trim().eq_ignore_ascii_case("pass");
        let substatus = if pass {
            WptStatus::Pass
        } else {
            WptStatus::Fail
        };
        rows.push(WptTestResult {
            test: rel,
            status: WptStatus::Ok,
            expected: None,
            message: None,
            duration_ms: None,
            subtests: vec![WptSubtestResult {
                name: "smoke".to_owned(),
                status: substatus,
                expected: None,
                message: None,
            }],
        });
    }
    let mut run_info = BTreeMap::new();
    run_info.insert(
        "revision".to_owned(),
        JsonValue::String("smoke-fixture-revision".to_owned()),
    );
    let report = WptFyiReport {
        run_info,
        results: rows,
    };
    let outcome = evaluate_wpt_ratchet(&report, &report, &WptExclusions::default());
    write(out, wpt_ratchet_outcome_json(&outcome))?;
    if !outcome.regressions.is_empty() || !outcome.violations.is_empty() {
        return Err("WPT smoke ratchet failed".to_owned());
    }
    Ok(())
}

struct ProcessTest262Executor<'a> {
    adapter: &'a str,
}

impl Test262Executor for ProcessTest262Executor<'_> {
    fn execute(
        &self,
        tier: Test262Tier,
        case: &Test262Case,
    ) -> Result<JsCompletion, Test262ExecutionError> {
        let stdout = invoke(
            self.adapter,
            &[
                tier.report_label().to_owned(),
                case.path.display().to_string(),
            ],
        )
        .map_err(|message| Test262ExecutionError { message })?;
        let text = stdout.trim();
        if text == "normal" {
            Ok(JsCompletion::Normal)
        } else if let Some(error) = text.strip_prefix("throw:") {
            Ok(JsCompletion::Throw {
                error_type: error.to_owned(),
                message: None,
            })
        } else if let Some(error) = text.strip_prefix("parseerror:") {
            Ok(JsCompletion::ParseError {
                error_type: error.to_owned(),
                message: None,
            })
        } else {
            Err(Test262ExecutionError {
                message: format!("adapter returned unknown completion '{text}'"),
            })
        }
    }
}

fn smoke_test262(adapter: &str, corpus: &Path, out: &Path) -> Result<(), String> {
    let paths = files_with_extension(corpus, "js")?;
    let cases =
        load_test262_cases(&paths, corpus).map_err(|e| format!("load Test262 corpus: {e}"))?;
    let executor = ProcessTest262Executor { adapter };
    let matrix = run_test262_parity_matrix(&cases, &executor);
    write(out, test262_parity_matrix_json(&matrix))?;
    if matrix.tier_summaries.values().any(|s| s.harness_errors > 0)
        || !matrix.divergent_cases.is_empty()
    {
        return Err("Test262 smoke parity harness failed".to_owned());
    }
    Ok(())
}

struct ProcessTreeAdapter<'a> {
    adapter: &'a str,
    source_file: &'a Path,
    case_index: usize,
}

impl HtmlTreeBuilderExecutor for ProcessTreeAdapter<'_> {
    fn parse_tree(
        &self,
        _input: &str,
        _fragment_context: Option<&ae_testing::html5lib::FragmentContext>,
        scripting_enabled: bool,
    ) -> Result<TreeBuilderOutput, Html5libExecutionError> {
        let stdout = invoke(
            self.adapter,
            &[
                self.source_file.display().to_string(),
                self.case_index.to_string(),
                if scripting_enabled {
                    "script-on"
                } else {
                    "script-off"
                }
                .to_owned(),
            ],
        )
        .map_err(|message| Html5libExecutionError { message })?;
        let mut lines = stdout.lines();
        let Some(header) = lines.next() else {
            return Err(Html5libExecutionError {
                message: "tree adapter produced no output".to_owned(),
            });
        };
        let count = header
            .strip_prefix("ERRORS ")
            .and_then(|x| x.parse::<usize>().ok())
            .ok_or_else(|| Html5libExecutionError {
                message: format!("bad tree adapter header '{header}'"),
            })?;
        let serialized = lines.collect::<Vec<_>>().join("\n");
        let document =
            parse_expected_tree(&serialized, false).map_err(|message| Html5libExecutionError {
                message: format!("tree adapter serialization invalid: {message}"),
            })?;
        Ok(TreeBuilderOutput {
            document,
            parse_errors: vec![
                HtmlParseError {
                    code: "smoke".to_owned(),
                    line: 1,
                    col: 1
                };
                count
            ],
        })
    }
}

fn smoke_html_tree(adapter: &str, corpus: &Path, out: &Path) -> Result<(), String> {
    let mut total = 0usize;
    let mut matched = 0usize;
    let mut failures = Vec::new();
    let dat_files = files_with_extension(corpus, "dat").unwrap_or_default();
    for file in dat_files {
        let cases = load_tree_construction_dat(&file)
            .map_err(|e| format!("load {}: {e}", file.display()))?;
        for case_index in 0..cases.len() {
            let selected: Vec<_> = cases
                .iter()
                .filter(|c| c.case_index == case_index)
                .cloned()
                .collect();
            let adapter_impl = ProcessTreeAdapter {
                adapter,
                source_file: &file,
                case_index,
            };
            let report = run_tree_construction_cases(&selected, &adapter_impl);
            total += report.total_runs;
            matched += report.matched;
            failures.extend(
                report
                    .failures
                    .into_iter()
                    .map(|f| format!("{}:{case_index}: {:?}", file.display(), f.status)),
            );
        }
    }
    write(
        out,
        format!(
            "{{\n  \"totalRuns\": {total},\n  \"matched\": {matched},\n  \"failures\": {failures:?}\n}}\n"
        ),
    )?;
    if matched != total {
        return Err("html5lib tree smoke failed".to_owned());
    }
    Ok(())
}

fn smoke_wasm_parse_only(corpus: &Path, out: &Path) -> Result<(), String> {
    let mut files = 0usize;
    let mut directives = 0usize;
    for file in files_with_extension(corpus, "wast")? {
        directives += load_wast(&file)
            .map_err(|e| format!("parse Wasm corpus {}: {e}", file.display()))?
            .len();
        files += 1;
    }
    write(
        out,
        format!("{{\n  \"files\": {files},\n  \"directives\": {directives}\n}}\n"),
    )
}

fn smoke_html_parse_only(corpus: &Path, out: &Path) -> Result<(), String> {
    let mut tree_files = 0usize;
    let mut tree_cases = 0usize;
    let dat_files = files_with_extension(corpus, "dat").unwrap_or_default();
    for file in dat_files {
        tree_cases += load_tree_construction_dat(&file)
            .map_err(|e| format!("parse tree corpus {}: {e}", file.display()))?
            .len();
        tree_files += 1;
    }
    let mut tokenizer_files = 0usize;
    let mut tokenizer_cases = 0usize;
    let test_files = files_with_extension(corpus, "test").unwrap_or_default();
    for file in test_files {
        tokenizer_cases += load_tokenizer_test(&file)
            .map_err(|e| format!("parse tokenizer corpus {}: {e}", file.display()))?
            .len();
        tokenizer_files += 1;
    }
    if tree_files == 0 && tokenizer_files == 0 {
        return Err(format!(
            "no html5lib .dat or .test files under {}",
            corpus.display()
        ));
    }
    write(
        out,
        format!(
            "{{\n  \"treeFiles\": {tree_files},\n  \"treeCases\": {tree_cases},\n  \"tokenizerFiles\": {tokenizer_files},\n  \"tokenizerCases\": {tokenizer_cases}\n}}\n"
        ),
    )
}

struct ProcessTokenizerAdapter<'a> {
    adapter: &'a str,
    source_file: &'a Path,
    case_index: usize,
}

impl HtmlTokenizerExecutor for ProcessTokenizerAdapter<'_> {
    fn tokenize(
        &self,
        _input: &ae_testing::html5lib::Html5libText,
        config: &TokenizerRunConfig,
    ) -> Result<TokenizerOutput, Html5libExecutionError> {
        let stdout = invoke(
            self.adapter,
            &[
                self.source_file.display().to_string(),
                self.case_index.to_string(),
                config.initial_state.as_str().to_owned(),
                config.last_start_tag.clone().unwrap_or_default(),
            ],
        )
        .map_err(|message| Html5libExecutionError { message })?;
        parse_adapter_tokenizer_json(&stdout).map_err(|message| Html5libExecutionError { message })
    }
}

fn strict_json_u64(value: f64, context: &str) -> Result<u64, String> {
    if !value.is_finite() || value < 0.0 || value.fract() != 0.0 || value > 1.0e15 {
        return Err(format!("{context} must be a nonnegative integer"));
    }
    format!("{value:.0}")
        .parse::<u64>()
        .map_err(|_| format!("{context} integer conversion failed"))
}

fn parse_adapter_tokenizer_json(text: &str) -> Result<TokenizerOutput, String> {
    let root = parse_json(text).map_err(|e| format!("tokenizer adapter JSON: {e}"))?;
    let object = root
        .as_object()
        .ok_or_else(|| "tokenizer adapter root must be object".to_owned())?;
    let token_values = object
        .get("tokens")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "tokens must be array".to_owned())?;
    let mut tokens = Vec::new();
    for (index, value) in token_values.iter().enumerate() {
        tokens.push(
            parse_html_token(value, false, &format!("adapter.tokens[{index}]"))
                .map_err(|e| format!("{e}"))?,
        );
    }
    let error_values = object
        .get("errors")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "errors must be array".to_owned())?;
    let mut errors = Vec::new();
    for value in error_values {
        let row = value
            .as_object()
            .ok_or_else(|| "error row must be object".to_owned())?;
        let code = row
            .get("code")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| "error code missing".to_owned())?;
        let line = row
            .get("line")
            .and_then(JsonValue::as_f64)
            .ok_or_else(|| "error line missing".to_owned())?;
        let col = row
            .get("col")
            .and_then(JsonValue::as_f64)
            .ok_or_else(|| "error col missing".to_owned())?;
        errors.push(HtmlParseError {
            code: code.to_owned(),
            line: strict_json_u64(line, "error line")?,
            col: strict_json_u64(col, "error col")?,
        });
    }
    Ok(TokenizerOutput {
        tokens,
        parse_errors: errors,
    })
}

fn smoke_html_tokenizer(adapter: &str, corpus: &Path, out: &Path) -> Result<(), String> {
    let mut total = 0usize;
    let mut matched = 0usize;
    let mut failures = Vec::new();
    let test_files = files_with_extension(corpus, "test").unwrap_or_default();
    for file in test_files {
        let cases =
            load_tokenizer_test(&file).map_err(|e| format!("load {}: {e}", file.display()))?;
        for case_index in 0..cases.len() {
            let selected: Vec<_> = cases
                .iter()
                .filter(|c| c.case_index == case_index)
                .cloned()
                .collect();
            let adapter_impl = ProcessTokenizerAdapter {
                adapter,
                source_file: &file,
                case_index,
            };
            let report = run_tokenizer_cases(&selected, &adapter_impl);
            total += report.total_runs;
            matched += report.matched;
            failures.extend(
                report
                    .failures
                    .into_iter()
                    .map(|f| format!("{}:{case_index}: {:?}", file.display(), f.status)),
            );
        }
    }
    write(
        out,
        format!(
            "{{\n  \"totalRuns\": {total},\n  \"matched\": {matched},\n  \"failures\": {failures:?}\n}}\n"
        ),
    )?;
    if matched != total {
        return Err("html5lib tokenizer smoke failed".to_owned());
    }
    Ok(())
}
