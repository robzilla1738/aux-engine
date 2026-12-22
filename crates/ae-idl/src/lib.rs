#![forbid(unsafe_code)]

//! Interface compiler for Aux Engine `.aeidl` IPC definitions.
//!
//! Compiles bounded, versioned, handle-ownership-aware `.aeidl` schemas into:
//! - canonical, zero-panic Rust wire codecs and endpoint handler traits;
//! - round-trip, canonicality, truncation, bit-flip, and handle-rejection tests;
//! - single-line trace decoders;
//! - standalone structure-aware libFuzzer targets.
//!
//! Spec: Aux Engine SPEC §4 (Capability-Based IPC).

pub mod ast;
pub mod codegen_fuzz;
pub mod codegen_rust;
pub mod codegen_vest;
pub mod parser;
pub mod validate;

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

use validate::Schema;

/// Top-level error returned by `ae-idl`.
#[derive(Debug)]
pub enum IdlError {
    /// Filesystem error reading inputs or writing generated artifacts.
    Io(String),
    /// Syntax error in an `.aeidl` file.
    Parse(String),
    /// Semantic error in schema validation.
    Validate(validate::ValidationError),
}

impl fmt::Display for IdlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) | Self::Parse(msg) => f.write_str(msg),
            Self::Validate(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for IdlError {}

/// Parses and validates all `*.aeidl` files in `dir` in sorted filename order.
///
/// # Errors
/// Returns [`IdlError`] if reading, parsing, or validating any schema fails.
pub fn compile_dir(dir: &Path) -> Result<Schema, IdlError> {
    let entries =
        fs::read_dir(dir).map_err(|err| IdlError::Io(format!("read {}: {err}", dir.display())))?;
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|err| IdlError::Io(format!("dir entry in {}: {err}", dir.display())))?
            .path();
        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("aeidl") {
            paths.push(path);
        }
    }
    paths.sort();
    if paths.is_empty() {
        return Err(IdlError::Io(format!(
            "no .aeidl files found in {}",
            dir.display()
        )));
    }

    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let src = fs::read_to_string(&path)
            .map_err(|err| IdlError::Io(format!("read {}: {err}", path.display())))?;
        let parsed = parser::parse_file(&src)
            .map_err(|err| IdlError::Parse(format!("{}:{err}", path.display())))?;
        files.push(parsed);
    }

    validate::validate(files).map_err(IdlError::Validate)
}

/// Emits generated files to `out_dir`.
///
/// # Errors
/// Returns [`IdlError::Io`] if writing fails.
pub fn write_files(out_dir: &Path, files: &BTreeMap<String, String>) -> Result<(), IdlError> {
    fs::create_dir_all(out_dir)
        .map_err(|err| IdlError::Io(format!("create {}: {err}", out_dir.display())))?;
    for (name, content) in files {
        let path = out_dir.join(name);
        fs::write(&path, content)
            .map_err(|err| IdlError::Io(format!("write {}: {err}", path.display())))?;
    }
    Ok(())
}

/// Verifies existing files in `out_dir` match `files` byte-for-byte.
///
/// # Errors
/// Returns [`IdlError::Io`] if any file is missing or differs.
pub fn check_files(out_dir: &Path, files: &BTreeMap<String, String>) -> Result<(), IdlError> {
    let mut drift = Vec::new();
    for (name, expected) in files {
        let path = out_dir.join(name);
        match fs::read_to_string(&path) {
            Ok(actual) if actual == *expected => {}
            Ok(_) => drift.push(format!("{} differs from generated output", path.display())),
            Err(err) => drift.push(format!("{} unreadable: {err}", path.display())),
        }
    }
    if drift.is_empty() {
        Ok(())
    } else {
        Err(IdlError::Io(drift.join("; ")))
    }
}

/// Formats generated Rust source via `rustfmt --edition 2024` when available.
#[must_use]
pub fn format_rust(source: &str) -> String {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    let Ok(mut child) = Command::new("rustfmt")
        .args(["--edition", "2024", "--emit", "stdout"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return source.to_owned();
    };
    if let Some(mut stdin) = child.stdin.take()
        && stdin.write_all(source.as_bytes()).is_err()
    {
        return source.to_owned();
    }
    match child.wait_with_output() {
        Ok(out) if out.status.success() => {
            String::from_utf8(out.stdout).unwrap_or_else(|_| source.to_owned())
        }
        _ => source.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_and_validate(sources: &[&str]) -> Result<Schema, String> {
        let mut files = Vec::new();
        for src in sources {
            files.push(parser::parse_file(src).map_err(|e| e.to_string())?);
        }
        validate::validate(files).map_err(|e| e.to_string())
    }

    #[test]
    fn rejects_unbounded_collections() {
        let bad = "interface Bad @id(1) @version(1) { struct S { name: string, } }";
        assert!(parse_and_validate(&[bad]).is_err());

        let bad_bytes = "interface Bad @id(1) @version(1) { struct S { raw: bytes, } }";
        assert!(parse_and_validate(&[bad_bytes]).is_err());

        let bad_vec = "interface Bad @id(1) @version(1) { struct S { items: vec<u8>, } }";
        assert!(parse_and_validate(&[bad_vec]).is_err());
    }

    #[test]
    fn rejects_unowned_handle_and_owned_non_handle() {
        let unowned = "interface H @id(1) @version(1) { handle Pipe; struct S { p: Pipe, } }";
        assert!(parse_and_validate(&[unowned]).is_err());

        let owned_prim = "interface H @id(1) @version(1) { struct S { p: owned u64, } }";
        assert!(parse_and_validate(&[owned_prim]).is_err());
    }

    #[test]
    fn rejects_duplicate_tags_and_interface_ids() {
        let dup_tag = "interface D @id(1) @version(1) { enum E { A = 1, B = 1, } }";
        assert!(parse_and_validate(&[dup_tag]).is_err());

        let a = "interface A @id(1) @version(1) { id X; }";
        let b = "interface B @id(1) @version(1) { id Y; }";
        assert!(parse_and_validate(&[a, b]).is_err());
    }

    #[test]
    fn rejects_version_zero_and_zero_bound_and_cycles() {
        let ver0 = "interface V @id(1) @version(0) { id X; }";
        assert!(parse_and_validate(&[ver0]).is_err());

        let b0 = "interface B @id(1) @version(1) { struct S { s: string[0], } }";
        assert!(parse_and_validate(&[b0]).is_err());

        let cycle = "interface C @id(1) @version(1) { struct A { b: B, } struct B { a: A, } }";
        assert!(parse_and_validate(&[cycle]).is_err());
    }

    #[test]
    fn propagates_owned_handle_transitiveness_and_omits_clone() -> Result<(), String> {
        let src = "
            interface Pipe @id(7) @version(1) {
                handle Fd;
                struct Inner { fd: owned Fd, }
                struct Outer { inner: Inner, }
                messages Client {
                    Open = 1 { outer: Outer, }
                }
            }
        ";
        let schema = parse_and_validate(&[src])?;
        let rust = codegen_rust::generate_rust_modules(&schema);
        let code = &rust["pipe.rs"];
        assert!(code.contains("pub struct Fd(RawHandle);"));
        assert!(!code.contains("Clone, PartialEq, Eq)]\npub struct Fd"));
        assert!(!code.contains("Clone, PartialEq, Eq)]\npub struct Inner"));
        assert!(!code.contains("Clone, PartialEq, Eq)]\npub struct Outer"));
        assert!(!code.contains("Clone, PartialEq, Eq)]\npub enum Client"));
        Ok(())
    }

    #[test]
    fn emits_legacy_header_len16_vest_and_handshake_fuzz_guards() -> Result<(), String> {
        let src = "
            interface LegacyDemo @id(9) @version(5) @legacy_header {
                const MAX_ITEMS = 128;
                messages Peer {
                    Hello = 1 @handshake {
                        min_v: u16,
                    }
                    Echo = 2 {
                        label: string16[64],
                        blob: bytes16[64],
                        items: vec16<u8>[MAX_ITEMS],
                    }
                }
            }
        ";
        let schema = parse_and_validate(&[src])?;
        let rust = codegen_rust::generate_rust_modules(&schema);
        let code = &rust["legacy_demo.rs"];
        assert!(code.contains("write_legacy_header(INTERFACE_VERSION, 1)"));
        assert!(code.contains("read_legacy_header(INTERFACE_VERSION, &[1])"));
        assert!(code.contains("write_str16"));
        assert!(code.contains("write_bytes16"));
        assert!(code.contains("write_len16"));

        let vest = codegen_vest::generate_vest_specs(&schema);
        let spec = &vest["legacy_demo.vest"];
        assert!(spec.contains("const MAX_ITEMS: u32 = 128;"));
        assert!(spec.contains("legacy 3-byte header"));
        assert!(spec.contains("utf8_bytes<len: u16le | { 0..=64 }>"));
        assert!(spec.contains("Vec<u8, len: u16le | { 0..=MAX_ITEMS }>"));

        let fuzz = codegen_fuzz::generate_fuzz_targets(&schema);
        let target = &fuzz["ipc_legacy_demo.rs"];
        assert!(target.contains("re.bytes[2..], data[2..]"));
        assert!(target.contains("re.bytes[2..], enc.bytes[2..]"));
        Ok(())
    }
}
