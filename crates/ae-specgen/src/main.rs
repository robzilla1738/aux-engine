#![forbid(unsafe_code)]

//! CLI entry point for `ae-specgen` (`--emit <dir>` / `--check <dir>`).

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ae_specgen::bindings_emit::{
    check_bindings_dir, generate_bindings, parse_absent_manifest, parse_native_map,
    write_bindings_dir,
};
use ae_specgen::webref::load_webref_idl_dir;
use ae_specgen::{
    GeneratedFile, SpecGenError, emit_manifest_json, emit_webref_property_registry,
    generate_all_from_dir, generate_embedded_all,
};

enum CliMode {
    Emit(PathBuf),
    Check(PathBuf),
    CheckWebRef,
    EmitBindings(PathBuf),
    CheckBindings(PathBuf),
}

struct CliArgs {
    mode: CliMode,
    specs_dir: Option<PathBuf>,
    webref_css_dir: Option<PathBuf>,
    webref_dir: Option<PathBuf>,
    absent_manifest: Option<PathBuf>,
    native_map: Option<PathBuf>,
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

/// `--webref-css <dir>`: emit or check the generated CSS property registry.
fn run_webref_css(dir: &Path, mode: CliMode) -> Result<String, String> {
    let file = emit_webref_property_registry(dir).map_err(|err| err.to_string())?;
    match mode {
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
        CliMode::CheckWebRef | CliMode::EmitBindings(_) | CliMode::CheckBindings(_) => {
            Err("--webref-css combines with --emit <file> or --check <file> only".to_owned())
        }
    }
}

fn run() -> Result<String, String> {
    let args = parse_args(env::args().skip(1))?;
    if let Some(dir) = &args.webref_css_dir {
        return run_webref_css(dir, args.mode);
    }
    let out_dir = match args.mode {
        CliMode::CheckWebRef => {
            let dir = args
                .webref_dir
                .ok_or_else(|| "--check-webref requires --webref <idl_dir>".to_owned())?;
            let corpus = load_webref_idl_dir(&dir).map_err(|err| err.to_string())?;
            let win = corpus.window_exposed_interfaces().len();
            return Ok(format!(
                "parsed {} webref IDL file(s) (skipped {}), {} interfaces, {} window-exposed, {} namespaces, {} mixins, sha256={}",
                corpus.parsed_files.len(),
                corpus.skipped_files.len(),
                corpus.document.interfaces.len(),
                win,
                corpus.document.namespaces.len(),
                corpus.document.mixins.len(),
                corpus.corpus_sha256
            ));
        }
        CliMode::EmitBindings(ref out_dir) | CliMode::CheckBindings(ref out_dir) => {
            let is_emit = matches!(args.mode, CliMode::EmitBindings(_));
            let webref_dir = args
                .webref_dir
                .ok_or_else(|| "bindings mode requires --webref <idl_dir>".to_owned())?;
            let absent_path = args.absent_manifest.unwrap_or_else(|| {
                PathBuf::from("crates/ae-specgen/specs/webidl-window-absent.json")
            });
            let map_path = args
                .native_map
                .unwrap_or_else(|| PathBuf::from("crates/ae-specgen/specs/webidl-native-map.json"));
            let corpus = load_webref_idl_dir(&webref_dir).map_err(|err| err.to_string())?;
            let absent_src = fs::read_to_string(&absent_path)
                .map_err(|err| format!("read {}: {err}", absent_path.display()))?;
            let map_src = fs::read_to_string(&map_path)
                .map_err(|err| format!("read {}: {err}", map_path.display()))?;
            let absent = parse_absent_manifest(&absent_src).map_err(|err| err.to_string())?;
            let native_map = parse_native_map(&map_src).map_err(|err| err.to_string())?;
            let files =
                generate_bindings(&corpus, &absent, &native_map).map_err(|err| err.to_string())?;
            if is_emit {
                write_bindings_dir(out_dir, &files).map_err(|err| err.to_string())?;
                return Ok(format!(
                    "emitted {} WebIDL binding file(s) and manifest.json to {}",
                    files.len(),
                    out_dir.display()
                ));
            }
            check_bindings_dir(out_dir, &files).map_err(|err| err.to_string())?;
            return Ok(format!(
                "verified {} WebIDL binding file(s) and manifest.json in {}",
                files.len(),
                out_dir.display()
            ));
        }
        CliMode::Emit(dir) => (true, dir),
        CliMode::Check(dir) => (false, dir),
    };
    let files = match &args.specs_dir {
        Some(dir) => generate_all_from_dir(dir),
        None => generate_embedded_all(),
    }
    .map_err(|err: SpecGenError| err.to_string())?;

    if out_dir.0 {
        emit_to_dir(&out_dir.1, &files)
    } else {
        check_dir(&out_dir.1, &files)
    }
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<CliArgs, String> {
    let mut mode: Option<CliMode> = None;
    let mut specs_dir: Option<PathBuf> = None;
    let mut webref_css_dir: Option<PathBuf> = None;
    let mut webref_dir: Option<PathBuf> = None;
    let mut absent_manifest: Option<PathBuf> = None;
    let mut native_map: Option<PathBuf> = None;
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
            "--emit-bindings" => {
                let dir = iter
                    .next()
                    .ok_or_else(|| "--emit-bindings requires an output directory".to_owned())?;
                mode = Some(CliMode::EmitBindings(PathBuf::from(dir)));
            }
            "--check-bindings" => {
                let dir = iter
                    .next()
                    .ok_or_else(|| "--check-bindings requires an output directory".to_owned())?;
                mode = Some(CliMode::CheckBindings(PathBuf::from(dir)));
            }
            "--check-webref" => {
                mode = Some(CliMode::CheckWebRef);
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
            "--webref" => {
                let dir = iter
                    .next()
                    .ok_or_else(|| "--webref requires a webref ed/idl directory".to_owned())?;
                webref_dir = Some(PathBuf::from(dir));
            }
            "--absent-manifest" => {
                let path = iter
                    .next()
                    .ok_or_else(|| "--absent-manifest requires a JSON file".to_owned())?;
                absent_manifest = Some(PathBuf::from(path));
            }
            "--native-map" => {
                let path = iter
                    .next()
                    .ok_or_else(|| "--native-map requires a JSON file".to_owned())?;
                native_map = Some(PathBuf::from(path));
            }
            other => {
                return Err(format!(
                    "unknown argument '{other}' (usage: ae-specgen [--specs <dir> | --webref-css <dir>] [--webref <idl_dir>] [--absent-manifest <file>] [--native-map <file>] --emit <out> | --check <out> | --emit-bindings <out> | --check-bindings <out> | --check-webref)"
                ));
            }
        }
    }

    let mode = mode.ok_or_else(|| {
        "expected --emit, --check, --emit-bindings, --check-bindings, or --check-webref".to_owned()
    })?;
    Ok(CliArgs {
        mode,
        specs_dir,
        webref_css_dir,
        webref_dir,
        absent_manifest,
        native_map,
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
