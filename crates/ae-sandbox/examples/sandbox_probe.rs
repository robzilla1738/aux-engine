#![forbid(unsafe_code)]

//! Negative self-test probe for the Linux sandbox (`HOST-05`).
//!
//! Applies the requested [`SandboxProfile`] (default: `Renderer`), runs every
//! active isolation probe (`file-read`, `network`, `fork`, `exec`, `ptrace`,
//! `mprotect-exec`), prints the `chrome://sandbox`-style status report, and
//! exits `0` only when every probe is actively denied.

use std::io::{self, Write};
use std::process::ExitCode;

use ae_sandbox::{
    SandboxProfile, apply_current_process_sandbox, linux_sandbox_status, run_sandbox_self_test,
};

fn parse_profile(arg: Option<&str>) -> Result<SandboxProfile, String> {
    match arg.unwrap_or("renderer") {
        "renderer" => Ok(SandboxProfile::Renderer),
        "decoder" => Ok(SandboxProfile::Decoder),
        "network" => Ok(SandboxProfile::Network),
        "storage" => Ok(SandboxProfile::Storage),
        "gpu" => Ok(SandboxProfile::Gpu),
        "extension-host" => Ok(SandboxProfile::ExtensionHost),
        other => Err(format!("unknown sandbox profile '{other}'")),
    }
}

fn write_line(out: &mut impl Write, line: &str) {
    let _ = writeln!(out, "{line}");
}

fn main() -> ExitCode {
    let mut stderr = io::stderr().lock();
    let profile = match parse_profile(std::env::args().nth(1).as_deref()) {
        Ok(profile) => profile,
        Err(msg) => {
            write_line(&mut stderr, &msg);
            return ExitCode::from(2);
        }
    };

    if let Err(err) = apply_current_process_sandbox(profile) {
        write_line(&mut stderr, &format!("apply failed: {err}"));
        return ExitCode::from(3);
    }

    let report = run_sandbox_self_test();
    let mut stdout = io::stdout().lock();
    if let Some(status) = linux_sandbox_status() {
        let _ = write!(stdout, "{}", status.format_report());
    }
    if report.is_enforced() {
        write_line(&mut stdout, "probes: all denied");
        ExitCode::SUCCESS
    } else {
        write_line(
            &mut stdout,
            &format!("probes_failed: {}", report.failed_checks.join(", ")),
        );
        ExitCode::from(4)
    }
}
