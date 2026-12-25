#![forbid(unsafe_code)]

//! Workspace verification runner (`cargo xtask verify` / `cargo xtask ledger`).

mod json;
mod ledger;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

const ORACLE_SMOKE_INPUT: &str = r#"{"caseId":"ci-js-smoke","kind":"js-completion","source":"print(1+2); print(\"x\".toUpperCase()); print(typeof Promise); print([1,2,3].map(function(n){return n*2}).join(\",\"));"}"#;

const SMOKE_RECEIPTS: &[&str] = &[
    "target/smoke/html-tokenizer.receipt.json",
    "target/smoke/html-tree.receipt.json",
    "target/smoke/test262.receipt.json",
    "target/smoke/wpt.receipt.json",
    "target/smoke/wasm.receipt.json",
    "target/smoke/oracle.receipt.json",
];

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("xtask failed: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    let command = args.first().map_or("verify", String::as_str);
    let root = workspace_root()?;

    match command {
        "verify" => {
            let mut keep_going = false;
            for arg in args.iter().skip(1) {
                match arg.as_str() {
                    "--keep-going" => keep_going = true,
                    other => {
                        return Err(format!(
                            "unknown verify option '{other}' (expected '--keep-going')"
                        ));
                    }
                }
            }
            run_verify(&root, keep_going)
        }
        "ledger" => run_ledger(&root),
        "perf" => run_perf(&root),
        other => Err(format!(
            "unknown xtask command '{other}' (expected 'verify', 'ledger', or 'perf')"
        )),
    }
}

fn workspace_root() -> Result<PathBuf, String> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "could not determine workspace root".to_owned())
}

fn target_dir(root: &Path) -> PathBuf {
    env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from)
}

fn debug_bin(target: &Path, name: &str) -> PathBuf {
    target
        .join("debug")
        .join(format!("{name}{}", env::consts::EXE_SUFFIX))
}

fn corpora_dir() -> String {
    env::var("AUX_CORPORA_DIR")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| env!("AUX_CORPORA_DIR").to_owned())
}

fn host_platform_id() -> String {
    match (env::consts::OS, env::consts::ARCH) {
        ("macos", "aarch64") => "macos-arm64".to_owned(),
        ("linux", "x86_64") => "linux-x86_64".to_owned(),
        ("linux", "aarch64") => "linux-arm64".to_owned(),
        (os, arch) => format!("{os}-{arch}"),
    }
}

/// Runs the pinned-lab proxies and budget gates (`cargo xtask perf`).
///
/// Spec: Aux Engine SPEC §1 and §23; see `docs/perf-lab.md`. `--enforce`
/// fails on a gate that fails or cannot be measured. The memory ratio gate
/// needs `--chrome-bin` and `--chromedriver-bin`.
fn run_perf(root: &Path) -> Result<(), String> {
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let lab_args = perf_lab_args(root, env::args().skip(2))?;
    run_step(
        root,
        &cargo,
        &[
            "build",
            "--release",
            "-p",
            "ae-testing",
            "-p",
            "ae-shell",
            "-p",
            "ae-renderer",
            "--bin",
            "perf_lab",
            "--bin",
            "ae-shell",
            "--bin",
            "ae-renderer",
        ],
    )?;
    let bin = target_dir(root)
        .join("release")
        .join(format!("perf_lab{}", env::consts::EXE_SUFFIX));
    let bin_str = bin.display().to_string();
    let forwarded: Vec<&str> = lab_args.iter().map(String::as_str).collect();
    run_step(root, &bin_str, &forwarded)?;
    println!("Perf lab report: {}", lab_args[1]);
    Ok(())
}

/// Turns `cargo xtask perf` arguments into `perf_lab` arguments, `--out` and
/// its value first.
fn perf_lab_args(
    root: &Path,
    args: impl IntoIterator<Item = String>,
) -> Result<Vec<String>, String> {
    let mut out = root.join("target/perf-lab-report.json");
    let mut forwarded = Vec::new();
    let mut rest = args.into_iter();
    while let Some(flag) = rest.next() {
        let mut value = || {
            rest.next()
                .ok_or_else(|| format!("cargo xtask perf {flag} needs a value"))
        };
        match flag.as_str() {
            "--enforce" => forwarded.push(flag.clone()),
            "--out" => out = root.join(value()?),
            "--chrome-bin" | "--chromedriver-bin" => {
                let path = value()?;
                forwarded.extend([flag.clone(), path]);
            }
            other => return Err(format!("unknown cargo xtask perf argument '{other}'")),
        }
    }
    let mut lab_args = vec!["--out".to_owned(), out.display().to_string()];
    lab_args.append(&mut forwarded);
    Ok(lab_args)
}

fn run_ledger(root: &Path) -> Result<(), String> {
    let report = ledger::audit_workspace(root)?;
    println!("Aux Engine Unsafe Ledger & Anti-Slop Audit");
    for row in &report.crates {
        println!(
            "  {:<18} tier={}  unsafe={}/{}",
            row.name, row.tier, row.actual_unsafe, row.max_unsafe
        );
    }
    for row in &report.scopes {
        println!(
            "  {:<28} tier={}  unsafe={}/{}",
            row.path, row.tier, row.actual_unsafe, row.max_unsafe
        );
    }
    if !report.violations.is_empty() {
        for v in &report.violations {
            eprintln!("  VIOLATION: {v}");
        }
        return Err(format!(
            "{} audit violation(s) found",
            report.violations.len()
        ));
    }
    println!("Audit passed: 0 violations.");
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepStatus {
    Pass,
    Fail,
    Skip,
    Unrun,
}

impl StepStatus {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Skip => "skip",
            Self::Unrun => "unrun",
        }
    }
}

struct StepRecord {
    id: &'static str,
    status: StepStatus,
    detail: String,
}

struct GitMeta {
    engine_sha: String,
    tree_hash: String,
    dirty: bool,
    started_at: String,
}

const VERIFY_STEP_IDS: &[&str] = &[
    "provision-workspace-tests",
    "provision-test262-harness",
    "fmt",
    "build",
    "clippy",
    "test-workspace",
    "test-shell-headless",
    "specgen",
    "smoke/html5lib-tokenizer",
    "smoke/html5lib-tree",
    "smoke/test262",
    "smoke/wpt-dom",
    "smoke/wasm",
    "parse-audits",
    "smoke/oracle-js",
    "fuzz-compile",
    "cargo-deny",
    "input-eval-gate",
    "ledger",
    "oxlint",
    "binding-parity",
    "receipt-check",
];

#[allow(clippy::too_many_lines)]
fn run_verify(root: &Path, keep_going: bool) -> Result<(), String> {
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let target = target_dir(root);
    let corpora = corpora_dir();
    let platform = host_platform_id();
    let gate = format!("ci/{platform}");
    let git = probe_git_meta(root)?;
    let mut records: Vec<StepRecord> = Vec::with_capacity(VERIFY_STEP_IDS.len());
    let mut failures: Vec<String> = Vec::new();

    for &step_id in VERIFY_STEP_IDS {
        if !failures.is_empty() && !keep_going {
            records.push(StepRecord {
                id: step_id,
                status: StepStatus::Unrun,
                detail: "skipped after earlier failure".to_owned(),
            });
            continue;
        }
        let outcome = run_verify_step(root, &cargo, &target, &corpora, step_id);
        match outcome {
            Ok(StepOutcome::Pass(detail)) => {
                records.push(StepRecord {
                    id: step_id,
                    status: StepStatus::Pass,
                    detail,
                });
            }
            Ok(StepOutcome::Skip(detail)) => {
                records.push(StepRecord {
                    id: step_id,
                    status: StepStatus::Skip,
                    detail,
                });
            }
            Err(err) => {
                records.push(StepRecord {
                    id: step_id,
                    status: StepStatus::Fail,
                    detail: err.clone(),
                });
                failures.push(format!("{step_id}: {err}"));
            }
        }
    }

    let report_path = emit_verify_report_and_receipt(root, &platform, &gate, &git, &records)?;
    println!("Verify report: {}", report_path.display());

    match failures.len() {
        0 => {}
        1 => return Err(failures.remove(0)),
        count => {
            return Err(format!(
                "{count} verification steps failed:\n  {}",
                failures.join("\n  ")
            ));
        }
    }
    println!("All Aux Engine verification gates passed.");
    Ok(())
}

enum StepOutcome {
    Pass(String),
    Skip(String),
}

fn run_provision_step(
    root: &Path,
    corpora: &str,
    group_flag: &str,
    out: &str,
) -> Result<StepOutcome, String> {
    run_step(
        root,
        "node",
        &[
            "tools/ci/provision-corpora.ts",
            group_flag,
            "--verify-only",
            "--corpora-root",
            corpora,
            "--out",
            out,
        ],
    )?;
    Ok(StepOutcome::Pass(format!("verified {group_flag} pin")))
}

fn run_cargo_pass(
    root: &Path,
    cargo: &str,
    args: &[&str],
    detail: &str,
) -> Result<StepOutcome, String> {
    run_step(root, cargo, args)?;
    Ok(StepOutcome::Pass(detail.to_owned()))
}

fn run_verify_step(
    root: &Path,
    cargo: &str,
    target: &Path,
    corpora: &str,
    step_id: &str,
) -> Result<StepOutcome, String> {
    match step_id {
        "provision-workspace-tests" => run_provision_step(
            root,
            corpora,
            "--workspace-tests",
            "target/workspace-pins.json",
        ),
        "provision-test262-harness" => {
            run_provision_step(root, corpora, "--test262-only", "target/test262-pins.json")
        }
        "fmt" => run_cargo_pass(
            root,
            cargo,
            &["fmt", "--all", "--", "--check"],
            "rustfmt clean",
        ),
        "build" => run_cargo_pass(
            root,
            cargo,
            &["build", "--workspace", "--all-targets"],
            "workspace built",
        ),
        "clippy" => run_cargo_pass(
            root,
            cargo,
            &[
                "clippy",
                "--workspace",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
            "clippy clean",
        ),
        "test-workspace" => run_cargo_pass(
            root,
            cargo,
            &["test", "--workspace", "--exclude", "ae-shell-headless"],
            "workspace tests passed",
        ),
        // Keep concurrent raster jobs out of the animation timing measurement.
        "test-shell-headless" => run_cargo_pass(
            root,
            cargo,
            &["test", "-p", "ae-shell-headless", "--", "--test-threads=1"],
            "ae-shell-headless tests passed",
        ),
        "specgen" => {
            run_specgen_check(root, target, corpora)?;
            Ok(StepOutcome::Pass("ae-specgen emit/check clean".to_owned()))
        }
        "smoke/html5lib-tokenizer" => {
            Ok(StepOutcome::Pass(run_html5lib_smoke(root, target, false)?))
        }
        "smoke/html5lib-tree" => Ok(StepOutcome::Pass(run_html5lib_smoke(root, target, true)?)),
        "smoke/test262" => Ok(StepOutcome::Pass(run_test262_smoke(root, target, corpora)?)),
        "smoke/wpt-dom" => Ok(StepOutcome::Pass(run_wpt_dom_smoke(root, target, corpora)?)),
        "smoke/wasm" => Ok(StepOutcome::Pass(run_wasm_smoke(root, target)?)),
        "parse-audits" => {
            run_parse_audits(root, target)?;
            Ok(StepOutcome::Pass("parse audits passed".to_owned()))
        }
        "smoke/oracle-js" => Ok(StepOutcome::Pass(run_oracle_smoke(root, cargo, target)?)),
        "fuzz-compile" => {
            run_fuzz_compile_check(root, cargo)?;
            Ok(StepOutcome::Pass("fuzz bins compile".to_owned()))
        }
        "cargo-deny" => run_cargo_deny(root),
        "input-eval-gate" => {
            run_input_eval_gate(root)?;
            Ok(StepOutcome::Pass(
                "input path evaluates no script text".to_owned(),
            ))
        }
        "ledger" => {
            run_ledger(root)?;
            Ok(StepOutcome::Pass("0 violations".to_owned()))
        }
        "oxlint" => run_oxlint(root),
        "binding-parity" => run_binding_parity(root),
        "receipt-check" => {
            check_smoke_receipts(root)?;
            Ok(StepOutcome::Pass(format!(
                "validated {} smoke receipts",
                SMOKE_RECEIPTS.len()
            )))
        }
        other => Err(format!("unknown verify step '{other}'")),
    }
}

fn remove_stale_report(report_path: &Path) -> Result<(), String> {
    let receipt_path = receipt_path_for(report_path);
    for path in [report_path, receipt_path.as_path()] {
        if path.exists() {
            fs::remove_file(path)
                .map_err(|err| format!("remove stale {}: {err}", path.display()))?;
        }
    }
    Ok(())
}

fn receipt_path_for(report_path: &Path) -> PathBuf {
    let name = report_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("report.json");
    let receipt_name = name
        .strip_suffix(".json")
        .filter(|stem| !stem.is_empty())
        .map_or_else(
            || format!("{name}.receipt.json"),
            |stem| format!("{stem}.receipt.json"),
        );
    report_path.with_file_name(receipt_name)
}

fn run_specgen_check(root: &Path, target: &Path, corpora: &str) -> Result<(), String> {
    let bin = debug_bin(target, "ae-specgen");
    let bin_str = bin.display().to_string();
    let out = root.join("target/specgen-verify");
    let out_arg = out.display().to_string();
    run_step(root, &bin_str, &["--emit", &out_arg])?;
    run_step(root, &bin_str, &["--check", &out_arg])?;
    // DOM-01: the committed WebIDL bindings must match what the pinned webref
    // snapshot generates, so stale generated output fails CI. Without the
    // snapshot (corpus-pins.toml `corpus.webref`) that check cannot run, which
    // is a failure, never a pass.
    let webref_idl = Path::new(corpora).join("webref/ed/idl");
    if !webref_idl.is_dir() {
        return Err(format!(
            "missing pinned webref corpus at {}, so the generated bindings were not checked; run \
             `node tools/ci/provision-corpora.ts --workspace-tests --corpora-root {corpora} \
             --out target/workspace-pins.json`",
            webref_idl.display()
        ));
    }
    let webref_arg = webref_idl.display().to_string();
    let bindings_arg = root
        .join("crates/ae-js-vm/src/bindings")
        .display()
        .to_string();
    run_step(
        root,
        &bin_str,
        &["--webref", &webref_arg, "--check-bindings", &bindings_arg],
    )
}

/// Real `ae-html` tokenizer or tree-construction smoke check (no fixture doubles).
fn run_html5lib_smoke(root: &Path, target: &Path, tree: bool) -> Result<String, String> {
    let bin = debug_bin(target, "html5lib_runner");
    let bin_str = bin.display().to_string();
    let (tests, rel_out, label) = if tree {
        (
            "tools/testing/fixtures/html5lib/tree",
            "target/smoke/html-tree.json",
            "html5lib-tree",
        )
    } else {
        (
            "tools/testing/fixtures/html5lib/tokenizer",
            "target/smoke/html-tokenizer.json",
            "html5lib-tokenizer",
        )
    };
    let out = root.join(rel_out);
    remove_stale_report(&out)?;
    if tree {
        run_step(
            root,
            &bin_str,
            &["--tree", "--tests", tests, "--out", rel_out],
        )?;
    } else {
        run_step(root, &bin_str, &["--tests", tests, "--out", rel_out])?;
    }
    let text = fs::read_to_string(&out).map_err(|err| format!("read {rel_out}: {err}"))?;
    verify_html5lib_report(&text, label)
}

/// Real `ae-js-vm` Test262 smoke check using the pinned Test262 harness directory.
fn run_test262_smoke(root: &Path, target: &Path, corpora: &str) -> Result<String, String> {
    let harness = Path::new(corpora).join("test262/harness");
    if !harness.is_dir() {
        return Err(format!(
            "missing pinned test262 harness at {}; run `node tools/ci/provision-corpora.ts --test262-only --corpora-root {corpora} --out target/test262-pins.json`",
            harness.display()
        ));
    }
    let bin = debug_bin(target, "test262_runner");
    let bin_str = bin.display().to_string();
    let harness_str = harness.display().to_string();
    let rel_out = "target/smoke/test262.json";
    let out = root.join(rel_out);
    remove_stale_report(&out)?;
    run_step(
        root,
        &bin_str,
        &[
            "--tests",
            "tools/testing/fixtures/test262/cases",
            "--harness",
            &harness_str,
            "--tier",
            "0",
            "--jobs",
            "1",
            "--out",
            rel_out,
        ],
    )?;
    let text = fs::read_to_string(&out).map_err(|err| format!("read {rel_out}: {err}"))?;
    verify_test262_report(&text)
}

/// Real `ae-html` + `ae-dom` + `ae-js-vm` WPT DOM smoke check on pinned WPT (no fixture doubles).
fn run_wpt_dom_smoke(root: &Path, target: &Path, corpora: &str) -> Result<String, String> {
    let corpus_root = Path::new(corpora).join("wpt");
    let tests_dir = corpus_root.join("dom/nodes");
    if !tests_dir.is_dir() {
        return Err(format!(
            "missing pinned WPT corpus at {}; run `node tools/ci/provision-corpora.ts --workspace-tests --corpora-root {corpora} --out target/workspace-pins.json`",
            tests_dir.display()
        ));
    }
    let bin = debug_bin(target, "wpt_dom_runner");
    let bin_str = bin.display().to_string();
    let corpus_str = corpus_root.display().to_string();
    let tests_str = tests_dir.display().to_string();
    let rel_out = "target/smoke/wpt.json";
    let out = root.join(rel_out);
    remove_stale_report(&out)?;
    run_step(
        root,
        &bin_str,
        &[
            "--corpus-root",
            &corpus_str,
            "--tests",
            &tests_str,
            "--testharness-only",
            "--limit",
            "1",
            "--out",
            rel_out,
        ],
    )?;
    let text = fs::read_to_string(&out).map_err(|err| format!("read {rel_out}: {err}"))?;
    verify_wpt_dom_report(&text)
}

/// Real `ae-wasm` `.wast` smoke check (no fixture doubles).
fn run_wasm_smoke(root: &Path, target: &Path) -> Result<String, String> {
    let bin = debug_bin(target, "wast_runner");
    let bin_str = bin.display().to_string();
    let rel_out = "target/smoke/wasm.json";
    let out = root.join(rel_out);
    remove_stale_report(&out)?;
    run_step(
        root,
        &bin_str,
        &[
            "--out",
            rel_out,
            "tools/testing/fixtures/wasm/cases/smoke.wast",
        ],
    )?;
    let text = fs::read_to_string(&out).map_err(|err| format!("read {rel_out}: {err}"))?;
    verify_wast_report(&text)
}

/// Source files that make up the trusted native input path (INPUT-01). Input
/// events must reach the DOM as native dispatches, never as evaluated script
/// text, so these files may not call a script evaluation entry point or build
/// JavaScript source.
const INPUT_PATH_SOURCES: [&str; 2] = [
    "crates/ae-runtime/src/input",
    "crates/ae-js-vm/src/exec/dom_event/host_input.rs",
];

/// Tokens that mark script evaluation or script-source construction. `eval(`
/// is matched on an identifier boundary so names such as `retrieval(` do not
/// trip the gate.
const INPUT_EVAL_TOKENS: [&str; 5] = [
    "eval(",
    "eval_module(",
    "eval_script(",
    "new Function",
    "javascript:",
];

/// INPUT-01 grep gate: no file on the trusted native input path evaluates
/// script text.
fn run_input_eval_gate(root: &Path) -> Result<(), String> {
    let mut findings = Vec::new();
    for entry in INPUT_PATH_SOURCES {
        let path = root.join(entry);
        let mut files = Vec::new();
        collect_rust_sources(&path, &mut files)?;
        for file in files {
            let source = fs::read_to_string(&file)
                .map_err(|err| format!("input-eval-gate: read {}: {err}", file.display()))?;
            scan_input_eval_tokens(root, &file, &source, &mut findings);
        }
    }
    if findings.is_empty() {
        return Ok(());
    }
    Err(format!(
        "input-eval-gate: the input path must not evaluate script text:\n{}",
        findings.join("\n")
    ))
}

/// Collects `.rs` files under `path` (or `path` itself when it is a file).
fn collect_rust_sources(path: &Path, files: &mut Vec<PathBuf>) -> Result<(), String> {
    let metadata = fs::metadata(path)
        .map_err(|err| format!("input-eval-gate: stat {}: {err}", path.display()))?;
    if metadata.is_file() {
        files.push(path.to_path_buf());
        return Ok(());
    }
    let entries = fs::read_dir(path)
        .map_err(|err| format!("input-eval-gate: read {}: {err}", path.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|err| format!("input-eval-gate: read {}: {err}", path.display()))?;
        let child = entry.path();
        if child.is_dir() {
            collect_rust_sources(&child, files)?;
        } else if child.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            files.push(child);
        }
    }
    Ok(())
}

/// Records every line of `source` that carries an evaluation token.
fn scan_input_eval_tokens(root: &Path, file: &Path, source: &str, findings: &mut Vec<String>) {
    let label = file
        .strip_prefix(root)
        .unwrap_or(file)
        .display()
        .to_string();
    for (number, line) in source.lines().enumerate() {
        for token in INPUT_EVAL_TOKENS {
            let Some(at) = line.find(token) else {
                continue;
            };
            // `eval(` only counts on an identifier boundary.
            if token == "eval(" {
                let preceding = line[..at].chars().next_back();
                if preceding.is_some_and(|ch| ch.is_alphanumeric() || ch == '_') {
                    continue;
                }
            }
            findings.push(format!("  {label}:{}: {}", number + 1, line.trim()));
            break;
        }
    }
}

fn run_parse_audits(root: &Path, target: &Path) -> Result<(), String> {
    let fixture_rows = [
        (
            "test262-parse",
            "tools/testing/fixtures/test262/cases",
            "target/smoke/test262-parse-audit.json",
        ),
        (
            "html5lib-parse",
            "tools/testing/fixtures/html5lib",
            "target/smoke/html5lib-parse-audit.json",
        ),
        (
            "wasm-parse",
            "tools/testing/fixtures/wasm/cases",
            "target/smoke/wasm-parse-audit.json",
        ),
    ];
    for (mode, tests, out) in fixture_rows {
        run_one_parse_audit(root, target, mode, tests, out)?;
    }
    let upstream_rows = [
        (
            "test262-parse",
            "AUX_TEST262_CORPUS",
            "target/smoke/upstream-test262-parse-audit.json",
        ),
        (
            "html5lib-parse",
            "AUX_HTML5LIB_CORPUS",
            "target/smoke/upstream-html5lib-parse-audit.json",
        ),
        (
            "wasm-parse",
            "AUX_WAST_CORPUS",
            "target/smoke/upstream-wasm-parse-audit.json",
        ),
        (
            "webidl-parse",
            "AUX_WEBIDL_CORPUS",
            "target/smoke/upstream-webidl-parse-audit.json",
        ),
    ];
    for (mode, env_name, out) in upstream_rows {
        if let Ok(corpus) = env::var(env_name)
            && !corpus.trim().is_empty()
        {
            run_one_parse_audit(root, target, mode, corpus.as_str(), out)?;
        }
    }
    Ok(())
}

fn run_one_parse_audit(
    root: &Path,
    target: &Path,
    mode: &str,
    tests: &str,
    out: &str,
) -> Result<(), String> {
    let bin = debug_bin(target, "corpus_smoke");
    let bin_str = bin.display().to_string();
    let out_path = root.join(out);
    remove_stale_report(&out_path)?;
    run_step(
        root,
        &bin_str,
        &[mode, "--adapter", "x", "--tests", tests, "--out", out],
    )?;
    let evidence =
        fs::read_to_string(&out_path).map_err(|err| format!("read parse audit {out}: {err}"))?;
    verify_parse_audit_report(&evidence, mode)
}

/// Real `ae_oracle_js` differential smoke against V8 (and `JavaScriptCore` on macOS).
fn run_oracle_smoke(root: &Path, cargo: &str, target: &Path) -> Result<String, String> {
    // Debug `ae_oracle_js` exceeds `run-differential-oracle.ts`'s 5 s timeout under load;
    // build and run the release binary from HEAD (matching CI's `corpora-oracles` job).
    run_step(
        root,
        cargo,
        &[
            "build",
            "--release",
            "-p",
            "ae-testing",
            "--bin",
            "ae_oracle_js",
        ],
    )?;
    let smoke_dir = root.join("target/smoke");
    fs::create_dir_all(&smoke_dir)
        .map_err(|err| format!("create {}: {err}", smoke_dir.display()))?;
    let input_path = smoke_dir.join("oracle-input.json");
    fs::write(&input_path, ORACLE_SMOKE_INPUT)
        .map_err(|err| format!("write {}: {err}", input_path.display()))?;
    let rel_out = "target/smoke/oracle.json";
    let out = root.join(rel_out);
    remove_stale_report(&out)?;
    let aux = resolve_oracle_aux(root, target, &smoke_dir)?;
    let aux_str = aux.display().to_string();
    let input_str = input_path.display().to_string();
    let mut args = vec![
        "tools/oracles/run-differential-oracle.ts",
        "--case-id",
        "ci-js-smoke",
        "--kind",
        "js-completion",
        "--input",
        &input_str,
        "--output",
        rel_out,
        "--aux",
        &aux_str,
        "--reference",
        "v8=tools/oracles/adapters/bin/oracle-v8",
    ];
    if cfg!(target_os = "macos") {
        args.push("--reference");
        args.push("javascriptcore=tools/oracles/adapters/bin/oracle-jsc");
    }
    run_step(root, "node", &args)?;
    let text = fs::read_to_string(&out).map_err(|err| format!("read {rel_out}: {err}"))?;
    verify_oracle_report(&text)
}

fn resolve_oracle_aux(root: &Path, target: &Path, smoke_dir: &Path) -> Result<PathBuf, String> {
    let built = target
        .join("release")
        .join(format!("ae_oracle_js{}", env::consts::EXE_SUFFIX));
    if !built.is_file() {
        return Err(format!("missing built oracle binary {}", built.display()));
    }
    if target == root.join("target") {
        return Ok(root.join("tools/oracles/adapters/bin/oracle-aux"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let shim = smoke_dir.join("oracle-aux");
        let prelude = root.join("tools/oracles/adapters/oracle-js-prelude.js");
        let script = format!(
            "#!/bin/sh\nexec '{}' \"$1\" '{}'\n",
            built.display().to_string().replace('\'', "'\\''"),
            prelude.display().to_string().replace('\'', "'\\''"),
        );
        fs::write(&shim, script).map_err(|err| format!("write {}: {err}", shim.display()))?;
        let mut perms = fs::metadata(&shim)
            .map_err(|err| format!("stat {}: {err}", shim.display()))?
            .permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&shim, perms)
            .map_err(|err| format!("chmod {}: {err}", shim.display()))?;
        Ok(shim)
    }
    #[cfg(not(unix))]
    {
        let _ = smoke_dir;
        Ok(root.join("tools/oracles/adapters/bin/oracle-aux"))
    }
}

fn verify_html5lib_report(text: &str, label: &str) -> Result<String, String> {
    let doc = json::parse(text).map_err(|err| format!("{label} JSON invalid: {err}"))?;
    let obj = json::as_object(&doc, label)?;
    let total = json::get_u64(obj, "totalRuns", label)?;
    let matched = json::get_u64(obj, "matched", label)?;
    let token_mismatches = json::get_u64(obj, "tokenMismatches", label)?;
    let error_mismatches = json::get_u64(obj, "errorMismatches", label)?;
    let harness_errors = json::get_u64(obj, "harnessErrors", label)?;
    if total == 0 {
        return Err(format!("{label} smoke ran 0 cases"));
    }
    if matched != total || token_mismatches != 0 || error_mismatches != 0 || harness_errors != 0 {
        return Err(format!(
            "{label} smoke failed: {matched}/{total} matched (token={token_mismatches}, error={error_mismatches}, harness={harness_errors})"
        ));
    }
    Ok(format!("{matched}/{total} matched"))
}

fn verify_test262_report(text: &str) -> Result<String, String> {
    let doc = json::parse(text).map_err(|err| format!("test262 JSON invalid: {err}"))?;
    let obj = json::as_object(&doc, "test262")?;
    let tier_map = json::get_obj(obj, "tiers", "test262")?;
    let interpreter = json::get_obj(tier_map, "tier0-interpreter", "test262.tiers")?;
    let total = json::get_u64(interpreter, "total", "test262.tier0")?;
    let passed = json::get_u64(interpreter, "passed", "test262.tier0")?;
    let harness_errors = json::get_u64(interpreter, "harness_errors", "test262.tier0")?;
    if total == 0 {
        return Err("test262 smoke ran 0 cases".to_owned());
    }
    if passed != total || harness_errors != 0 {
        return Err(format!(
            "test262 smoke failed: {passed}/{total} passed (harness_errors={harness_errors})"
        ));
    }
    Ok(format!("{passed}/{total} passed"))
}

fn verify_wpt_dom_report(text: &str) -> Result<String, String> {
    let doc = json::parse(text).map_err(|err| format!("wpt-dom JSON invalid: {err}"))?;
    let obj = json::as_object(&doc, "wpt-dom")?;
    let totals = json::get_obj(obj, "totals", "wpt-dom")?;
    let subtests = json::get_u64(totals, "subtests", "wpt-dom.totals")?;
    let pass = json::get_u64(totals, "pass", "wpt-dom.totals")?;
    let fail = json::get_u64(totals, "fail", "wpt-dom.totals")?;
    let error = json::get_u64(totals, "error", "wpt-dom.totals")?;
    let unsupported = json::get_u64(totals, "unsupported", "wpt-dom.totals")?;
    if subtests == 0 {
        return Err("wpt-dom smoke ran 0 subtests".to_owned());
    }
    if pass != subtests || fail != 0 || error != 0 || unsupported != 0 {
        return Err(format!(
            "wpt-dom smoke failed: {pass}/{subtests} passed (fail={fail}, error={error}, unsupported={unsupported})"
        ));
    }
    Ok(format!("{pass}/{subtests} passed"))
}

fn verify_wast_report(text: &str) -> Result<String, String> {
    let doc = json::parse(text).map_err(|err| format!("wasm JSON invalid: {err}"))?;
    let obj = json::as_object(&doc, "wasm")?;
    let totals = json::get_obj(obj, "totals", "wasm")?;
    let total = json::get_u64(totals, "directives", "wasm.totals")?;
    let matched = json::get_u64(totals, "matched", "wasm.totals")?;
    let failures = json::get_u64(totals, "failures", "wasm.totals")?;
    let unimplemented = json::get_u64(totals, "unimplemented", "wasm.totals")?;
    let parse_errors = json::get_u64(totals, "parseErrors", "wasm.totals")?;
    if total == 0 {
        return Err("wasm smoke ran 0 directives".to_owned());
    }
    if matched != total || failures != 0 || unimplemented != 0 || parse_errors != 0 {
        return Err(format!(
            "wasm smoke failed: {matched}/{total} matched (failures={failures}, unimplemented={unimplemented}, parseErrors={parse_errors})"
        ));
    }
    Ok(format!("{matched}/{total} matched"))
}

fn verify_oracle_report(text: &str) -> Result<String, String> {
    let doc = json::parse(text).map_err(|err| format!("oracle JSON invalid: {err}"))?;
    let obj = json::as_object(&doc, "oracle")?;
    let comparisons = json::get_u64(obj, "comparisons", "oracle")?;
    let agreements = json::get_u64(obj, "agreements", "oracle")?;
    let discrepancies = json::get_array(obj, "discrepancies", "oracle")?;
    if comparisons == 0 {
        return Err("oracle smoke performed 0 comparisons".to_owned());
    }
    if agreements != comparisons || !discrepancies.is_empty() {
        return Err(format!(
            "oracle smoke failed: {agreements}/{comparisons} agreed ({} discrepancies)",
            discrepancies.len()
        ));
    }
    Ok(format!("{agreements}/{comparisons} agreed"))
}

fn verify_parse_audit_report(text: &str, mode: &str) -> Result<(), String> {
    let doc = json::parse(text).map_err(|err| format!("parse audit {mode} JSON invalid: {err}"))?;
    let obj = json::as_object(&doc, mode)?;
    let failures = json::get_array(obj, "failures", mode)?;
    if !failures.is_empty() {
        return Err(format!(
            "parse audit {mode} reported {} failure(s)",
            failures.len()
        ));
    }
    if mode == "html5lib-parse" {
        let tree_files = json::get_u64(obj, "treeFiles", mode)?;
        let tree_parsed = json::get_u64(obj, "treeParsedFiles", mode)?;
        let tok_files = json::get_u64(obj, "tokenizerFiles", mode)?;
        let tok_parsed = json::get_u64(obj, "tokenizerParsedFiles", mode)?;
        if tree_files + tok_files == 0 || tree_parsed != tree_files || tok_parsed != tok_files {
            return Err(format!(
                "parse audit {mode} incomplete: tree={tree_parsed}/{tree_files} tokenizer={tok_parsed}/{tok_files}"
            ));
        }
    } else {
        let files = json::get_u64(obj, "files", mode)?;
        let parsed = json::get_u64(obj, "parsedFiles", mode)?;
        if files == 0 || parsed != files {
            return Err(format!("parse audit {mode} incomplete: {parsed}/{files}"));
        }
    }
    Ok(())
}

fn check_smoke_receipts(root: &Path) -> Result<(), String> {
    for rel in SMOKE_RECEIPTS {
        let path = root.join(rel);
        if !path.is_file() {
            return Err(format!("missing smoke receipt {}", path.display()));
        }
        run_step(
            root,
            "python3",
            &[
                "-B",
                "tools/evidence/receipt.py",
                "--check",
                rel,
                "--verify-raw",
            ],
        )?;
    }
    Ok(())
}

fn run_fuzz_compile_check(root: &Path, cargo: &str) -> Result<(), String> {
    run_step(
        root,
        cargo,
        &[
            "check",
            "--locked",
            "--manifest-path",
            "fuzz/Cargo.toml",
            "--bins",
        ],
    )
}

fn run_cargo_deny(root: &Path) -> Result<StepOutcome, String> {
    let strict = env::var("CI").is_ok();
    match Command::new("cargo-deny")
        .arg("check")
        .current_dir(root)
        .status()
    {
        Ok(status) if status.success() => Ok(StepOutcome::Pass("cargo-deny clean".to_owned())),
        Ok(status) => Err(format!("cargo-deny check exited with {status}")),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound && !strict => {
            let msg = "cargo-deny not on PATH; skipped locally (required in CI)".to_owned();
            eprintln!("note: {msg}");
            Ok(StepOutcome::Skip(msg))
        }
        Err(err) => Err(format!("failed to launch cargo-deny: {err}")),
    }
}

fn run_oxlint(root: &Path) -> Result<StepOutcome, String> {
    if !root.join("package.json").is_file() {
        return Ok(StepOutcome::Skip("no package.json".to_owned()));
    }
    let strict = env::var("CI").is_ok();
    if !root.join("node_modules/.bin/oxlint").exists() && !strict {
        let msg =
            "node_modules/.bin/oxlint not installed; skipped locally (required in CI)".to_owned();
        eprintln!("note: {msg}");
        return Ok(StepOutcome::Skip(msg));
    }
    run_step(root, "pnpm", &["lint"])?;
    run_step(root, "pnpm", &["check:wpt-exclusions"])?;
    Ok(StepOutcome::Pass(
        "oxlint and wpt-exclusions clean".to_owned(),
    ))
}

/// Cross-language binding parity for the versioned `libaux_engine` C ABI.
///
/// Spec: SPEC §21 (versioned C ABI with generated bindings). The C header is the
/// contract: every binding must carry the same status codes, the same symbols
/// and the same ABI and host-contract versions, so a drifted binding fails here
/// instead of at a consumer.
fn run_binding_parity(root: &Path) -> Result<StepOutcome, String> {
    if !root.join("bindings/check.py").is_file() {
        return Ok(StepOutcome::Skip("no bindings/check.py".to_owned()));
    }
    run_step(root, "python3", &["bindings/check.py"])?;
    Ok(StepOutcome::Pass("binding parity clean".to_owned()))
}

fn probe_git_meta(root: &Path) -> Result<GitMeta, String> {
    let script = r#"import json, sys
from pathlib import Path
sys.path.insert(0, str(Path(sys.argv[1]) / "tools" / "evidence"))
import receipt
state = receipt.probe_git(Path(sys.argv[1]))
state["startedAt"] = receipt.now_rfc3339_utc()
print(json.dumps(state))
"#;
    let output = Command::new("python3")
        .args(["-B", "-c", script])
        .arg(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|err| format!("probe git metadata via python3: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "probe git metadata failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let stdout = String::from_utf8(output.stdout)
        .map_err(|_| "git metadata output was not UTF-8".to_owned())?;
    let doc = json::parse(stdout.trim())?;
    let obj = json::as_object(&doc, "gitMeta")?;
    let string_field = |key: &str| -> Result<String, String> {
        match obj.get(key) {
            Some(json::JsonValue::String(s)) => Ok(s.clone()),
            _ => Err(format!("gitMeta.{key}: expected string")),
        }
    };
    let dirty = match obj.get("dirty") {
        Some(json::JsonValue::Bool(b)) => *b,
        _ => return Err("gitMeta.dirty: expected boolean".to_owned()),
    };
    Ok(GitMeta {
        engine_sha: string_field("engineSha")?,
        tree_hash: string_field("treeHash")?,
        dirty,
        started_at: string_field("startedAt")?,
    })
}

fn write_verify_report(
    report_path: &Path,
    platform: &str,
    gate: &str,
    records: &[StepRecord],
) -> Result<(u64, u64, u64, u64, u64), String> {
    use std::fmt::Write as _;
    let mut passed = 0_u64;
    let mut failed = 0_u64;
    let mut skipped = 0_u64;
    let mut unrun = 0_u64;
    for row in records {
        match row.status {
            StepStatus::Pass => passed += 1,
            StepStatus::Fail => failed += 1,
            StepStatus::Skip => skipped += 1,
            StepStatus::Unrun => unrun += 1,
        }
    }
    let total = passed + failed + skipped + unrun;

    let mut body = String::from("{\n");
    let _ = writeln!(body, "  \"schema\": \"aux-engine/verify-report/1\",");
    let _ = writeln!(body, "  \"platform\": {},", json::escape_string(platform));
    let _ = writeln!(body, "  \"gate\": {},", json::escape_string(gate));
    let _ = writeln!(body, "  \"passed\": {passed},");
    let _ = writeln!(body, "  \"failed\": {failed},");
    let _ = writeln!(body, "  \"skipped\": {skipped},");
    let _ = writeln!(body, "  \"unrun\": {unrun},");
    let _ = writeln!(body, "  \"total\": {total},");
    body.push_str("  \"steps\": [\n");
    for (index, row) in records.iter().enumerate() {
        let comma = if index + 1 == records.len() { "" } else { "," };
        let _ = writeln!(
            body,
            "    {{\"id\": {}, \"status\": {}, \"detail\": {}}}{comma}",
            json::escape_string(row.id),
            json::escape_string(row.status.as_str()),
            json::escape_string(&row.detail),
        );
    }
    body.push_str("  ]\n}\n");
    fs::write(report_path, body)
        .map_err(|err| format!("write {}: {err}", report_path.display()))?;
    Ok((passed, failed, skipped, unrun, total))
}

fn emit_verify_report_and_receipt(
    root: &Path,
    platform: &str,
    gate: &str,
    git: &GitMeta,
    records: &[StepRecord],
) -> Result<PathBuf, String> {
    let verify_dir = root.join("target/verify");
    fs::create_dir_all(&verify_dir)
        .map_err(|err| format!("create {}: {err}", verify_dir.display()))?;
    let report_path = verify_dir.join(format!("ci-{platform}.json"));
    remove_stale_report(&report_path)?;

    let (passed, failed, skipped, unrun, total) =
        write_verify_report(&report_path, platform, gate, records)?;

    if git.dirty {
        eprintln!(
            "note: git tree is dirty; skipping aux-engine/receipt/2 emission for {} (clean SHA required)",
            report_path.display()
        );
        return Ok(report_path);
    }

    let current_exe =
        env::current_exe().map_err(|err| format!("locate current xtask executable: {err}"))?;
    let argv: Vec<String> = env::args().collect();
    let argv_json = format!(
        "[{}]",
        argv.iter()
            .map(|arg| json::escape_string(arg))
            .collect::<Vec<_>>()
            .join(",")
    );
    let script = r#"import json, sys
from pathlib import Path
repo_root = Path(sys.argv[1])
report_path = Path(sys.argv[2])
binary_path = Path(sys.argv[3])
gate = sys.argv[4]
started_at = sys.argv[5]
engine_sha = sys.argv[6]
tree_hash = sys.argv[7]
argv = json.loads(sys.argv[8])
passed, failed, skip, unrun, total = (int(v) for v in sys.argv[9:14])
sys.path.insert(0, str(repo_root / "tools" / "evidence"))
import receipt
out = receipt.write_receipt_for_file(
    report_path,
    gate=gate,
    repo_root=repo_root,
    binary_path=binary_path,
    argv=argv,
    started_at=started_at,
    ended_at=receipt.now_rfc3339_utc(),
    corpus=receipt.make_corpus("workspace-verify"),
    selection=receipt.make_selection("full", None, total),
    counts=receipt.make_counts(passed=passed, failed=failed, skip=skip, unrun=unrun),
    process_model="orchestrator",
    git_state={"engineSha": engine_sha, "treeHash": tree_hash, "dirty": False},
)
receipt.check_file(out, verify_raw=True)
print(f"Verify receipt: {out}")
"#;
    let status = Command::new("python3")
        .args(["-B", "-c", script])
        .arg(root)
        .arg(&report_path)
        .arg(&current_exe)
        .arg(gate)
        .arg(&git.started_at)
        .arg(&git.engine_sha)
        .arg(&git.tree_hash)
        .arg(&argv_json)
        .arg(passed.to_string())
        .arg(failed.to_string())
        .arg(skipped.to_string())
        .arg(unrun.to_string())
        .arg(total.to_string())
        .current_dir(root)
        .status()
        .map_err(|err| format!("emit verify receipt via python3: {err}"))?;
    if !status.success() {
        return Err(format!("verify receipt emission failed with {status}"));
    }
    Ok(report_path)
}

fn run_step(root: &Path, program: &str, args: &[&str]) -> Result<(), String> {
    println!("==> {} {}", program, args.join(" "));
    let status = Command::new(program)
        .args(args)
        .current_dir(root)
        .status()
        .map_err(|err| format!("failed to spawn '{program}': {err}"))?;
    if !status.success() {
        return Err(format!(
            "command `{} {}` failed with {status}",
            program,
            args.join(" ")
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    #[cfg(unix)]
    #[test]
    #[cfg_attr(miri, ignore = "starts processes, which Miri cannot do")]
    fn specgen_check_fails_without_the_webref_corpus() -> Result<(), String> {
        let root = std::env::temp_dir().join(format!("xtask-specgen-{}", std::process::id()));
        let debug = root.join("target/debug");
        std::fs::create_dir_all(&debug).map_err(|err| err.to_string())?;
        // Stands in for an `ae-specgen` whose emit and check succeed.
        let stub = debug.join("ae-specgen");
        let _ = std::fs::remove_file(&stub);
        std::os::unix::fs::symlink("/usr/bin/true", &stub).map_err(|err| err.to_string())?;
        let corpora = root.join("corpora").display().to_string();
        let outcome = super::run_specgen_check(&root, &root.join("target"), &corpora);
        let _ = std::fs::remove_dir_all(&root);
        match outcome {
            Err(detail) if detail.contains("webref") => Ok(()),
            other => Err(format!(
                "a missing corpus must fail the step, got {other:?}"
            )),
        }
    }

    use super::{
        perf_lab_args, verify_html5lib_report, verify_oracle_report, verify_parse_audit_report,
        verify_test262_report, verify_wast_report, verify_wpt_dom_report,
    };

    #[test]
    fn smoke_validators_accept_full_passes() -> Result<(), String> {
        verify_html5lib_report(
            r#"{"totalRuns":2,"matched":2,"tokenMismatches":0,"errorMismatches":0,"harnessErrors":0}"#,
            "html5lib-tokenizer",
        )?;
        verify_test262_report(
            r#"{"tiers":{"tier0-interpreter":{"total":2,"passed":2,"harness_errors":0}}}"#,
        )?;
        verify_wpt_dom_report(
            r#"{"totals":{"subtests":1,"pass":1,"fail":0,"error":0,"unsupported":0}}"#,
        )?;
        verify_wast_report(
            r#"{"totals":{"directives":1,"matched":1,"failures":0,"unimplemented":0,"parseErrors":0}}"#,
        )?;
        verify_oracle_report(r#"{"comparisons":2,"agreements":2,"discrepancies":[]}"#)?;
        verify_parse_audit_report(r#"{"files":1,"parsedFiles":1,"failures":[]}"#, "wasm-parse")?;
        verify_parse_audit_report(
            r#"{"treeFiles":1,"treeParsedFiles":1,"tokenizerFiles":1,"tokenizerParsedFiles":1,"failures":[]}"#,
            "html5lib-parse",
        )?;
        Ok(())
    }

    #[test]
    fn smoke_validators_reject_mismatches_and_zero_runs() {
        assert!(
            verify_html5lib_report(
                r#"{"totalRuns":0,"matched":0,"tokenMismatches":0,"errorMismatches":0,"harnessErrors":0}"#,
                "html5lib-tokenizer",
            )
            .is_err()
        );
        assert!(
            verify_html5lib_report(
                r#"{"totalRuns":2,"matched":1,"tokenMismatches":1,"errorMismatches":0,"harnessErrors":0}"#,
                "html5lib-tokenizer",
            )
            .is_err()
        );
        assert!(
            verify_test262_report(
                r#"{"tiers":{"tier0-interpreter":{"total":2,"passed":1,"harness_errors":0}}}"#,
            )
            .is_err()
        );
        assert!(
            verify_wpt_dom_report(
                r#"{"totals":{"subtests":1,"pass":0,"fail":1,"error":0,"unsupported":0}}"#,
            )
            .is_err()
        );
        assert!(
            verify_wast_report(
                r#"{"totals":{"directives":1,"matched":0,"failures":1,"unimplemented":0,"parseErrors":0}}"#,
            )
            .is_err()
        );
        assert!(
            verify_oracle_report(
                r#"{"comparisons":2,"agreements":1,"discrepancies":[{"referenceEngine":"v8"}]}"#,
            )
            .is_err()
        );
        assert!(
            verify_parse_audit_report(r#"{"files":2,"parsedFiles":1,"failures":[]}"#, "wasm-parse")
                .is_err()
        );
    }

    #[test]
    fn perf_forwards_the_reference_browser_to_the_lab() -> Result<(), String> {
        let args = [
            "--enforce",
            "--chrome-bin",
            "/c/chrome",
            "--chromedriver-bin",
            "/c/driver",
            "--out",
            "t.json",
        ]
        .map(str::to_owned);
        assert_eq!(
            perf_lab_args(Path::new("/w"), args)?,
            [
                "--out",
                "/w/t.json",
                "--enforce",
                "--chrome-bin",
                "/c/chrome",
                "--chromedriver-bin",
                "/c/driver"
            ]
        );
        assert!(perf_lab_args(Path::new("/w"), ["--chrome-bin".to_owned()]).is_err());
        assert!(perf_lab_args(Path::new("/w"), ["--bogus".to_owned()]).is_err());
        Ok(())
    }
}
