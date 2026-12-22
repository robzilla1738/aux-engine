#![forbid(unsafe_code)]

//! CLI entry point for `ae-specgen` (`--emit <dir>` / `--check <dir>`).

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ae_specgen::{
    GeneratedFile, SpecGenError, emit_manifest_json, emit_webref_property_registry,
    generate_all_from_dir, generate_embedded_all,
};

enum CliMode {
    Emit(PathBuf),
    Check(PathBuf),
}

struct CliArgs {
    mode: CliMode,
    specs_dir: Option<PathBuf>,
    webref_css_dir: Option<PathBuf>,
}

fn main() -> ExitCode {
    match run() {
        Ok(summary) => {
            let _ = writeln!(io::stdout().lock(), "{summary}");
            ExitCode::SUCCESS
        }
        Err(msg) => {
            let _ = writeln!(io::stderr().lock(), "ae-specgen error: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<String, String> {
    let args = parse_args(env::args().skip(1))?;
    if let Some(dir) = &args.webref_css_dir {
        let file = emit_webref_property_registry(dir).map_err(|err| err.to_string())?;
        return match args.mode {
            CliMode::Emit(path) => {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|err| format!("failed to create {}: {err}", parent.display()))?;
                }
                fs::write(&path, &file.source)
                    .map_err(|err| format!("failed to write {}: {err}", path.display()))?;
                Ok(format!(
                    "emitted {} (sha256={}) to {}",
                    file.filename,
                    file.output_sha256,
                    path.display()
                ))
            }
            CliMode::Check(path) => {
                let existing = fs::read_to_string(&path)
                    .map_err(|err| format!("{} unreadable: {err}", path.display()))?;
                if existing == file.source {
                    Ok(format!(
                        "verified {} (sha256={}) in {}",
                        file.filename,
                        file.output_sha256,
                        path.display()
                    ))
                } else {
                    Err(format!("{} differs from generated output", path.display()))
                }
            }
        };
    }
    let files = match &args.specs_dir {
        Some(dir) => generate_all_from_dir(dir),
        None => generate_embedded_all(),
    }
    .map_err(|err: SpecGenError| err.to_string())?;

    match args.mode {
        CliMode::Emit(out_dir) => emit_to_dir(&out_dir, &files),
        CliMode::Check(out_dir) => check_dir(&out_dir, &files),
    }
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<CliArgs, String> {
    let mut mode: Option<CliMode> = None;
    let mut specs_dir: Option<PathBuf> = None;
    let mut webref_css_dir: Option<PathBuf> = None;
    let mut iter = args.peekable();

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--emit" => {
                let dir = iter
                    .next()
                    .ok_or_else(|| "--emit requires an output directory".to_owned())?;
                mode = Some(CliMode::Emit(PathBuf::from(dir)));
            }
            "--check" => {
                let dir = iter
                    .next()
                    .ok_or_else(|| "--check requires an output directory".to_owned())?;
                mode = Some(CliMode::Check(PathBuf::from(dir)));
            }
            "--specs" => {
                let dir = iter
                    .next()
                    .ok_or_else(|| "--specs requires a snapshot directory".to_owned())?;
                specs_dir = Some(PathBuf::from(dir));
            }
            "--webref-css" => {
                let dir = iter
                    .next()
                    .ok_or_else(|| "--webref-css requires a directory".to_owned())?;
                webref_css_dir = Some(PathBuf::from(dir));
            }
            other => {
                return Err(format!(
                    "unknown argument '{other}' (usage: ae-specgen [--specs <dir> | --webref-css <dir>] --emit <out> | --check <out>)"
                ));
            }
        }
    }

    let mode =
        mode.ok_or_else(|| "expected either --emit <out_dir> or --check <out_dir>".to_owned())?;
    Ok(CliArgs {
        mode,
        specs_dir,
        webref_css_dir,
    })
}

fn emit_to_dir(out_dir: &Path, files: &BTreeMap<String, GeneratedFile>) -> Result<String, String> {
    fs::create_dir_all(out_dir)
        .map_err(|err| format!("failed to create {}: {err}", out_dir.display()))?;

    for (filename, file) in files {
        let path = out_dir.join(filename);
        fs::write(&path, &file.source)
            .map_err(|err| format!("failed to write {}: {err}", path.display()))?;
    }

    let manifest_path = out_dir.join("manifest.json");
    let manifest = emit_manifest_json(files);
    fs::write(&manifest_path, manifest)
        .map_err(|err| format!("failed to write {}: {err}", manifest_path.display()))?;

    Ok(format!(
        "emitted {} spec table file(s) and manifest.json to {}",
        files.len(),
        out_dir.display()
    ))
}

fn check_dir(out_dir: &Path, files: &BTreeMap<String, GeneratedFile>) -> Result<String, String> {
    let mut drift = Vec::new();
    for (filename, file) in files {
        let path = out_dir.join(filename);
        match fs::read_to_string(&path) {
            Ok(existing) if existing == file.source => {}
            Ok(_) => drift.push(format!("{} differs from generated output", path.display())),
            Err(err) => drift.push(format!("{} unreadable: {err}", path.display())),
        }
    }

    let manifest_path = out_dir.join("manifest.json");
    let expected_manifest = emit_manifest_json(files);
    match fs::read_to_string(&manifest_path) {
        Ok(existing) if existing == expected_manifest => {}
        Ok(_) => drift.push(format!(
            "{} differs from generated manifest",
            manifest_path.display()
        )),
        Err(err) => drift.push(format!("{} unreadable: {err}", manifest_path.display())),
    }

    if !drift.is_empty() {
        return Err(drift.join("; "));
    }
    Ok(format!(
        "verified {} spec table file(s) and manifest.json in {}",
        files.len(),
        out_dir.display()
    ))
}
