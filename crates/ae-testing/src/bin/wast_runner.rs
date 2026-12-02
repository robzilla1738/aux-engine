//! Measure upstream WebAssembly `.wast` scripts with the ae-wasm-backed executor.

use ae_testing::wasm_suite::{AeWasmExecutor, WastCommandStatus, load_wast, run_wast_directives};
use std::env;
use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut stdout = io::stdout().lock();
    let mut paths = Vec::new();
    let mut full_failures = false;
    for arg in env::args().skip(1) {
        if arg == "--full-failures" {
            full_failures = true;
        } else {
            paths.push(arg);
        }
    }
    if paths.is_empty() {
        let _ = writeln!(stdout, "usage: wast_runner <file.wast>...");
        return ExitCode::from(2);
    }
    let mut failed = false;
    for path in paths {
        let directives = match load_wast(std::path::Path::new(&path)) {
            Ok(directives) => directives,
            Err(err) => {
                let _ = writeln!(stdout, "{path}: parse-error {err}");
                failed = true;
                continue;
            }
        };
        let executor = AeWasmExecutor::new();
        let report = run_wast_directives(&directives, &executor);
        let unimplemented = report
            .failures
            .iter()
            .filter(|failure| matches!(failure.status, WastCommandStatus::Unimplemented(_)))
            .count();
        let real_failures = report.failures.len() - unimplemented;
        let _ = writeln!(
            stdout,
            "{path}: matched={}/{} failures={} unimplemented={}",
            report.matched, report.total, real_failures, unimplemented
        );
        let shown = if full_failures {
            report.failures.len()
        } else {
            report.failures.len().min(40)
        };
        for failure in report.failures.iter().take(shown) {
            let _ = writeln!(
                stdout,
                "  directive {}: {:?}",
                failure.directive_index, failure.status
            );
        }
        if real_failures != 0 {
            failed = true;
        }
    }
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}
