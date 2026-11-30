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

    run_cargo_deny(root)?;
    run_ledger(root)?;
    run_oxlint(root)?;

    println!("All Aux Engine verification gates passed.");
    Ok(())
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
