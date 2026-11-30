#![forbid(unsafe_code)]

//! Workspace verification runner (`cargo xtask verify` / `cargo xtask ledger`).

mod ledger;

use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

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
        "verify" => run_verify(&root),
        "ledger" => run_ledger(&root),
        other => Err(format!(
            "unknown xtask command '{other}' (expected 'verify' or 'ledger')"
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

fn run_ledger(root: &Path) -> Result<(), String> {
    let report = ledger::audit_workspace(root)?;
    println!("Aux Engine Unsafe Ledger & Anti-Slop Audit");
    for row in &report.crates {
        println!(
            "  {:<18} tier={}  unsafe={}/{}",
            row.name, row.tier, row.actual_unsafe, row.max_unsafe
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

fn run_verify(root: &Path) -> Result<(), String> {
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());

    run_step(root, &cargo, &["fmt", "--all", "--", "--check"])?;
    run_step(root, &cargo, &["build", "--workspace", "--all-targets"])?;
    run_step(
        root,
        &cargo,
        &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ],
    )?;
    run_step(root, &cargo, &["test", "--workspace"])?;
    run_specgen_check(root, &cargo)?;
    run_corpus_smokes(root, &cargo)?;
    run_parse_audits(root, &cargo)?;
    run_oracle_smoke(root)?;
    run_fuzz_compile_check(root, &cargo)?;

    run_cargo_deny(root)?;
    run_ledger(root)?;
    run_oxlint(root)?;

    println!("All Aux Engine verification gates passed.");
    Ok(())
}

fn run_specgen_check(root: &Path, cargo: &str) -> Result<(), String> {
    let out = root.join("target/specgen-verify");
    let out_arg = out.display().to_string();
    run_step(
        root,
        cargo,
        &[
            "run",
            "--quiet",
            "-p",
            "ae-specgen",
            "--",
            "--emit",
            &out_arg,
        ],
    )?;
    run_step(
        root,
        cargo,
        &[
            "run",
            "--quiet",
            "-p",
            "ae-specgen",
            "--",
            "--check",
            &out_arg,
        ],
    )
}

fn run_corpus_smokes(root: &Path, cargo: &str) -> Result<(), String> {
    let rows = [
        (
            "wpt",
            "tools/testing/fixtures/wpt/fixture_double.py",
            "tools/testing/fixtures/wpt/cases",
            "target/smoke/wpt.json",
        ),
        (
            "test262",
            "tools/testing/fixtures/test262/fixture_double.py",
            "tools/testing/fixtures/test262/cases",
            "target/smoke/test262.json",
        ),
        (
            "html5lib-tree",
            "tools/testing/fixtures/html5lib/tree/fixture_double.py",
            "tools/testing/fixtures/html5lib/tree",
            "target/smoke/html-tree.json",
        ),
        (
            "html5lib-tokenizer",
            "tools/testing/fixtures/html5lib/tokenizer/fixture_double.py",
            "tools/testing/fixtures/html5lib/tokenizer",
            "target/smoke/html-tokenizer.json",
        ),
    ];
    for (mode, adapter, tests, out) in rows {
        run_step(
            root,
            cargo,
            &[
                "run",
                "--quiet",
                "-p",
                "ae-testing",
                "--bin",
                "corpus_smoke",
                "--",
                mode,
                "--adapter",
                adapter,
                "--tests",
                tests,
                "--baseline",
                "tools/testing/fixtures/wpt/baseline.json",
                "--timeout-ms",
                "30000",
                "--out",
                out,
            ],
        )?;
    }
    Ok(())
}

fn run_parse_audits(root: &Path, cargo: &str) -> Result<(), String> {
    let fixture_rows = [
        (
            "test262-parse",
            "x",
            "tools/testing/fixtures/test262/cases",
            "target/smoke/test262-parse-audit.json",
        ),
        (
            "html5lib-parse",
            "x",
            "tools/testing/fixtures/html5lib",
            "target/smoke/html5lib-parse-audit.json",
        ),
        (
            "wasm-parse",
            "x",
            "tools/testing/fixtures/wasm/cases",
            "target/smoke/wasm-parse-audit.json",
        ),
    ];
    for row in fixture_rows {
        run_one_parse_audit(root, cargo, row)?;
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
            run_one_parse_audit(root, cargo, (mode, "x", corpus.as_str(), out))?;
        }
    }
    Ok(())
}

fn run_one_parse_audit(
    root: &Path,
    cargo: &str,
    (mode, adapter, tests, out): (&str, &str, &str, &str),
) -> Result<(), String> {
    run_step(
        root,
        cargo,
        &[
            "run",
            "--quiet",
            "-p",
            "ae-testing",
            "--bin",
            "corpus_smoke",
            "--",
            mode,
            "--adapter",
            adapter,
            "--tests",
            tests,
            "--out",
            out,
        ],
    )?;
    let evidence = std::fs::read_to_string(root.join(out))
        .map_err(|e| format!("read parse audit evidence {out}: {e}"))?;
    if evidence.contains("\"failures\": []") {
        Ok(())
    } else {
        Err(format!(
            "parse audit {mode} reported corpus loader failures; see {out}"
        ))
    }
}

fn run_oracle_smoke(root: &Path) -> Result<(), String> {
    run_step(
        root,
        "node",
        &[
            "tools/oracles/run-differential-oracle.ts",
            "--case-id",
            "pixel-smoke",
            "--kind",
            "pixel-rgba8",
            "--input",
            "tools/testing/fixtures/oracle/input.json",
            "--output",
            "target/smoke/oracle.json",
            "--aux",
            "tools/testing/fixtures/oracle/aux_fixture_double.py",
            "--reference",
            "reference=tools/testing/fixtures/oracle/reference_fixture_double.py",
        ],
    )
}

fn run_fuzz_compile_check(root: &Path, cargo: &str) -> Result<(), String> {
    run_step(
        root,
        cargo,
        &["check", "--manifest-path", "fuzz/Cargo.toml", "--bins"],
    )
}

fn run_cargo_deny(root: &Path) -> Result<(), String> {
    let strict = env::var("CI").is_ok();
    match Command::new("cargo-deny")
        .arg("check")
        .current_dir(root)
        .status()
    {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("cargo-deny check exited with {status}")),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound && !strict => {
            eprintln!("note: cargo-deny not on PATH; skipping locally (required in CI)");
            Ok(())
        }
        Err(err) => Err(format!("failed to launch cargo-deny: {err}")),
    }
}

fn run_oxlint(root: &Path) -> Result<(), String> {
    if !root.join("package.json").is_file() {
        return Ok(());
    }
    let strict = env::var("CI").is_ok();
    if !root.join("node_modules/.bin/oxlint").exists() && !strict {
        eprintln!(
            "note: node_modules/.bin/oxlint not installed; run `pnpm install` to enable JS/TS lint"
        );
        return Ok(());
    }
    run_step(root, "pnpm", &["lint"])?;
    run_step(root, "pnpm", &["check:wpt-exclusions"])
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
