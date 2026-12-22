#![forbid(unsafe_code)]

//! CLI entry point for `ae-idl` (`--input <idl> --emit <rust> | --check <rust> [--fuzz-out <dir>] [--vest-out <dir>]`).

use std::env;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use ae_idl::{check_files, codegen_fuzz, codegen_rust, codegen_vest, compile_dir, write_files};

enum Mode {
    Emit(PathBuf),
    Check(PathBuf),
}

struct Args {
    input: PathBuf,
    mode: Mode,
    fuzz_out: Option<PathBuf>,
    vest_out: Option<PathBuf>,
}

fn main() -> ExitCode {
    match run() {
        Ok(msg) => {
            let _ = writeln!(io::stdout().lock(), "{msg}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            let _ = writeln!(io::stderr().lock(), "ae-idl error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<String, String> {
    let args = parse_args(env::args().skip(1))?;
    let schema = compile_dir(&args.input).map_err(|e| e.to_string())?;
    let rust_files = codegen_rust::generate_rust_modules(&schema);
    let fuzz_files = args
        .fuzz_out
        .as_ref()
        .map(|_| codegen_fuzz::generate_fuzz_targets(&schema));
    let vest_files = args
        .vest_out
        .as_ref()
        .map(|_| codegen_vest::generate_vest_specs(&schema));

    match args.mode {
        Mode::Emit(out_dir) => {
            write_files(&out_dir, &rust_files).map_err(|e| e.to_string())?;
            let fuzz_count = match (&args.fuzz_out, &fuzz_files) {
                (Some(dir), Some(files)) => {
                    write_files(dir, files).map_err(|e| e.to_string())?;
                    files.len()
                }
                _ => 0,
            };
            let vest_count = match (&args.vest_out, &vest_files) {
                (Some(dir), Some(files)) => {
                    write_files(dir, files).map_err(|e| e.to_string())?;
                    files.len()
                }
                _ => 0,
            };
            Ok(format!(
                "emitted {} Rust file(s), {} fuzz target(s), and {} Vest spec(s)",
                rust_files.len(),
                fuzz_count,
                vest_count
            ))
        }
        Mode::Check(out_dir) => {
            check_files(&out_dir, &rust_files).map_err(|e| e.to_string())?;
            let fuzz_count = match (&args.fuzz_out, &fuzz_files) {
                (Some(dir), Some(files)) => {
                    check_files(dir, files).map_err(|e| e.to_string())?;
                    files.len()
                }
                _ => 0,
            };
            let vest_count = match (&args.vest_out, &vest_files) {
                (Some(dir), Some(files)) => {
                    check_files(dir, files).map_err(|e| e.to_string())?;
                    files.len()
                }
                _ => 0,
            };
            Ok(format!(
                "checked {} Rust file(s), {} fuzz target(s), and {} Vest spec(s): up to date",
                rust_files.len(),
                fuzz_count,
                vest_count
            ))
        }
    }
}

fn parse_args(iter: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut input: Option<PathBuf> = None;
    let mut mode: Option<Mode> = None;
    let mut fuzz_out: Option<PathBuf> = None;
    let mut vest_out: Option<PathBuf> = None;
    let mut args = iter;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--input" => {
                let p = args
                    .next()
                    .ok_or_else(|| "--input requires a directory".to_owned())?;
                input = Some(PathBuf::from(p));
            }
            "--emit" => {
                let p = args
                    .next()
                    .ok_or_else(|| "--emit requires a directory".to_owned())?;
                mode = Some(Mode::Emit(PathBuf::from(p)));
            }
            "--check" => {
                let p = args
                    .next()
                    .ok_or_else(|| "--check requires a directory".to_owned())?;
                mode = Some(Mode::Check(PathBuf::from(p)));
            }
            "--fuzz-out" => {
                let p = args
                    .next()
                    .ok_or_else(|| "--fuzz-out requires a directory".to_owned())?;
                fuzz_out = Some(PathBuf::from(p));
            }
            "--vest-out" => {
                let p = args
                    .next()
                    .ok_or_else(|| "--vest-out requires a directory".to_owned())?;
                vest_out = Some(PathBuf::from(p));
            }
            other => {
                return Err(format!(
                    "unknown argument '{other}' (usage: ae-idl --input <dir> (--emit <dir> | --check <dir>) [--fuzz-out <dir>] [--vest-out <dir>])"
                ));
            }
        }
    }

    Ok(Args {
        input: input.ok_or_else(|| "missing --input <dir>".to_owned())?,
        mode: mode.ok_or_else(|| "expected --emit <dir> or --check <dir>".to_owned())?,
        fuzz_out,
        vest_out,
    })
}
