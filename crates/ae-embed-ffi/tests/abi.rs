//! Calls the C ABI directly and through the built `libaux_engine` cdylib.
//!
//! The cdylib artifact is `target/<profile>/libaux_engine.dylib` on macOS
//! (`libaux_engine.so` on Unix, `aux_engine.dll` on Windows), next to the
//! test binary's profile directory (`target/<profile>/deps/<test>`).

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use aux_engine::{
    AUX_ENGINE_CONTRACT_ERROR, AUX_ENGINE_EVAL_ERROR, AUX_ENGINE_INVALID_LENGTH,
    AUX_ENGINE_INVALID_UTF8, AUX_ENGINE_NULL_POINTER, AUX_ENGINE_OK, AUX_ENGINE_TRUNCATED,
    aux_engine_abi_version, aux_engine_contract_version, aux_engine_eval,
    aux_engine_host_roundtrip,
};

#[test]
fn abi_version_is_three() {
    assert_eq!(aux_engine_abi_version(), 3);
}

#[test]
fn contract_version_matches_the_rust_contract() {
    assert_eq!(
        aux_engine_contract_version(),
        ae_embed::host::CONTRACT_VERSION
    );
}

#[test]
fn host_roundtrip_drives_the_contract_from_c() -> Result<(), String> {
    let mut out = vec![0_u8; 256];
    let mut out_len = 0_usize;
    let status = aux_engine_host_roundtrip(out.as_mut_ptr(), out.len(), &raw mut out_len);
    if status != AUX_ENGINE_OK {
        return Err(format!("status {status}"));
    }
    out.truncate(out_len);
    let text = String::from_utf8(out).map_err(|e| e.to_string())?;
    for needle in [
        "\"value\":\"3\"",
        "\"stale_rejected\":true",
        "\"history_typed\":true",
        "\"lost\":true",
        "\"recovered\":true",
        "\"revoked\":true",
    ] {
        if !text.contains(needle) {
            return Err(format!("missing {needle} in {text}"));
        }
    }
    Ok(())
}

#[test]
fn host_roundtrip_reports_null_and_truncation() {
    let mut out_len = usize::MAX;
    assert_eq!(
        aux_engine_host_roundtrip(std::ptr::null_mut(), 4, &raw mut out_len),
        AUX_ENGINE_NULL_POINTER
    );
    let mut out = [0_u8; 4];
    let mut out_len = usize::MAX;
    assert_eq!(
        aux_engine_host_roundtrip(out.as_mut_ptr(), out.len(), &raw mut out_len),
        AUX_ENGINE_TRUNCATED
    );
    assert!(out_len > 4);
    assert_ne!(AUX_ENGINE_CONTRACT_ERROR, AUX_ENGINE_OK);
}

#[test]
fn eval_adds_one_and_two() -> Result<(), String> {
    let text = eval_ok(b"1+2", 8)?;
    if text != "3" {
        return Err(text);
    }
    Ok(())
}

#[test]
fn null_truncated_and_invalid_utf8_return_status_codes() {
    let mut out = [0x5Au8; 4];
    let mut out_len = usize::MAX;
    let expression = b"1+2";

    let null_expression = aux_engine_eval(
        std::ptr::null(),
        0,
        out.as_mut_ptr(),
        out.len(),
        &raw mut out_len,
    );
    assert_eq!(null_expression, AUX_ENGINE_NULL_POINTER);

    let null_length = aux_engine_eval(
        expression.as_ptr(),
        expression.len(),
        out.as_mut_ptr(),
        out.len(),
        std::ptr::null_mut(),
    );
    assert_eq!(null_length, AUX_ENGINE_NULL_POINTER);

    let null_out = aux_engine_eval(
        expression.as_ptr(),
        expression.len(),
        std::ptr::null_mut(),
        4,
        &raw mut out_len,
    );
    assert_eq!(null_out, AUX_ENGINE_NULL_POINTER);

    let bad = [0xFFu8];
    let invalid = aux_engine_eval(
        bad.as_ptr(),
        bad.len(),
        out.as_mut_ptr(),
        out.len(),
        &raw mut out_len,
    );
    assert_eq!(invalid, AUX_ENGINE_INVALID_UTF8);

    let huge = aux_engine_eval(
        expression.as_ptr(),
        usize::MAX,
        out.as_mut_ptr(),
        out.len(),
        &raw mut out_len,
    );
    assert_eq!(huge, AUX_ENGINE_INVALID_LENGTH);

    out_len = 0;
    let truncated = aux_engine_eval(
        expression.as_ptr(),
        expression.len(),
        std::ptr::null_mut(),
        0,
        &raw mut out_len,
    );
    assert_eq!(truncated, AUX_ENGINE_TRUNCATED);
    assert_eq!(out_len, 1);
    assert_eq!(out, [0x5Au8; 4]);

    let thrown = aux_engine_eval(
        b"nope".as_ptr(),
        4,
        out.as_mut_ptr(),
        out.len(),
        &raw mut out_len,
    );
    assert_eq!(thrown, AUX_ENGINE_EVAL_ERROR);
    assert_eq!(out_len, 0);
}

#[test]
fn header_matches_the_abi() -> Result<(), String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../bindings/c/aux_engine.h");
    let text = fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    for needle in [
        "uint32_t aux_engine_abi_version(void);",
        "int32_t aux_engine_eval(",
        "const uint8_t *expression",
        "size_t expression_len",
        "uint8_t *out",
        "size_t capacity",
        "size_t *out_len",
        "#define AUX_ENGINE_ABI_VERSION 3",
        "#define AUX_ENGINE_OK 0",
        "#define AUX_ENGINE_NULL_POINTER 1",
        "#define AUX_ENGINE_INVALID_UTF8 2",
        "#define AUX_ENGINE_TRUNCATED 3",
        "#define AUX_ENGINE_EVAL_ERROR 4",
        "#define AUX_ENGINE_INVALID_LENGTH 5",
        "#define AUX_ENGINE_CONTRACT_VERSION 3",
        "#define AUX_ENGINE_CONTRACT_ERROR 6",
        "uint16_t aux_engine_contract_version(void);",
        "int32_t aux_engine_host_roundtrip(",
    ] {
        if !text.contains(needle) {
            return Err(format!("header missing {needle}"));
        }
    }
    Ok(())
}

#[test]
fn python_ctypes_loads_the_cdylib() -> Result<(), String> {
    let dylib = cdylib_path()?;
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/aux_engine_smoke.py");
    let output = Command::new("python3")
        .arg(&script)
        .arg(&dylib)
        .output()
        .map_err(|error| format!("failed to spawn python3: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stdout.contains("skip:") {
        return Err(format!(
            "python skipped a built cdylib at {}: {stdout}{stderr}",
            dylib.display()
        ));
    }
    if !output.status.success() {
        return Err(format!("python smoke failed: {stdout}{stderr}"));
    }
    if !stdout.contains("version=3") || !stdout.contains("value=3") {
        return Err(format!("python smoke output: {stdout}{stderr}"));
    }
    Ok(())
}

fn eval_ok(expression: &[u8], capacity: usize) -> Result<String, String> {
    let mut out = vec![0u8; capacity];
    let mut out_len = usize::MAX;
    let status = aux_engine_eval(
        expression.as_ptr(),
        expression.len(),
        out.as_mut_ptr(),
        out.len(),
        &raw mut out_len,
    );
    if status != AUX_ENGINE_OK {
        return Err(format!("status {status}"));
    }
    let bytes = out.get(..out_len).ok_or("out_len exceeds capacity")?;
    String::from_utf8(bytes.to_vec()).map_err(|error| error.to_string())
}

fn cdylib_path() -> Result<PathBuf, String> {
    let exe = env::current_exe().map_err(|error| error.to_string())?;
    let name = cdylib_file_name();
    // Cargo places test binaries either in `<target>/<profile>/deps` or, for
    // cdylib crates, under `<target>/<profile>/build/<pkg>/<hash>/out`. The
    // cdylib itself always lands in `<target>/<profile>`, so walk up the
    // executable's ancestors and probe each directory directly.
    let candidates: Vec<PathBuf> = exe.ancestors().skip(1).map(|dir| dir.join(name)).collect();
    for candidate in &candidates {
        if candidate.is_file() {
            return Ok(candidate.clone());
        }
    }
    Err(format!(
        "cdylib not found (looked for {} under {})",
        name,
        candidates
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

fn cdylib_file_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "aux_engine.dll"
    } else if cfg!(target_os = "macos") {
        "libaux_engine.dylib"
    } else {
        "libaux_engine.so"
    }
}
