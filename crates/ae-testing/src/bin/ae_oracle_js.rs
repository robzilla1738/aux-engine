#![forbid(unsafe_code)]

//! Aux Engine js-completion oracle adapter.
//!
//! Spec: Aux Engine SPEC §24 (differential oracles). Executes the input spec's
//! `source` program in a real `ae-js-vm` realm under the exact shared oracle
//! prelude (`tools/oracles/adapters/oracle-js-prelude.js`) that reference
//! engines run, captures the normalized print channel and completion outcome,
//! and emits the oracle output protocol on stdout. Error message text never
//! enters the payload: only the spec-defined constructor class, matching the
//! reference-adapter normalization.

use std::env;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use ae_js_vm::Realm;
use ae_specgen::json::{JsonValue, parse_json};

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn main() -> ExitCode {
    // The same stack budget a page thread gets, so depth limits compare.
    ae_base::stack::declare_main_thread();
    match run() {
        Ok(output) => {
            if writeln!(std::io::stdout().lock(), "{output}").is_err() {
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(message) => {
            let _ = writeln!(std::io::stderr().lock(), "ae-oracle-js: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<String, String> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() != 2 {
        return Err("usage: ae-oracle-js <spec.json> <prelude.js>".to_owned());
    }
    let spec_text =
        fs::read_to_string(&args[0]).map_err(|err| format!("read spec {}: {err}", args[0]))?;
    let prelude =
        fs::read_to_string(&args[1]).map_err(|err| format!("read prelude {}: {err}", args[1]))?;
    let spec = parse_json(&spec_text).map_err(|err| format!("parse spec json: {err}"))?;
    let case_id = json_string(&spec, "caseId")?;
    let kind = json_string(&spec, "kind")?;
    if kind != "js-completion" {
        return Err(format!(
            "ae-oracle-js only serves js-completion, not '{kind}'"
        ));
    }
    let source = json_string(&spec, "source")?;

    // The same try/catch envelope the reference adapters use, so a thrown
    // completion is observed identically in every engine. The outcome is
    // recorded in globals the host reads afterward.
    let wrapped = format!(
        "{prelude}\ntry {{\n{source}\nglobalThis.__oracleOutcome = 'normal';\nglobalThis.__oracleErrorClass = '';\n}} catch (__oracleError) {{\nglobalThis.__oracleOutcome = 'throw';\nglobalThis.__oracleErrorClass = __oracleError && __oracleError.constructor ? __oracleError.constructor.name : typeof __oracleError;\n}}\n"
    );

    let mut realm = Realm::new().map_err(|err| format!("realm boot: {err}"))?;
    if let Err(_err) = realm.eval(&wrapped) {
        // A host-level failure (syntax error in the envelope, VM host error)
        // is distinct from a thrown completion: report it honestly.
        let payload = "{\"prints\":[],\"outcome\":\"engine-error\",\"errorClass\":\"host-eval\"}";
        return Ok(oracle_output(&case_id, &kind, payload));
    }

    let prints_len = read_usize(&mut realm, "__oraclePrints.length")?;
    let mut prints = Vec::with_capacity(prints_len);
    for index in 0..prints_len {
        let normalized = read_string(
            &mut realm,
            &format!("__oracleNormalize(__oraclePrints[{index}])"),
        )?;
        prints.push(normalized);
    }
    let outcome = read_string(&mut realm, "__oracleOutcome")?;
    let error_class = read_string(&mut realm, "__oracleErrorClass")?;

    let mut payload = String::from("{\"prints\":[");
    for (index, print) in prints.iter().enumerate() {
        if index > 0 {
            payload.push(',');
        }
        payload.push_str(&json_escape(print));
    }
    payload.push_str("],\"outcome\":");
    payload.push_str(&json_escape(&outcome));
    payload.push_str(",\"errorClass\":");
    payload.push_str(&json_escape(&error_class));
    payload.push('}');
    Ok(oracle_output(&case_id, &kind, &payload))
}

fn read_string(realm: &mut Realm, expression: &str) -> Result<String, String> {
    let outcome = realm
        .eval(expression)
        .map_err(|err| format!("read '{expression}': {err}"))?;
    Ok(outcome.value)
}

fn read_usize(realm: &mut Realm, expression: &str) -> Result<usize, String> {
    let text = read_string(realm, expression)?;
    text.trim_matches('"')
        .parse::<usize>()
        .map_err(|_| format!("'{expression}' did not evaluate to a usize (got {text})"))
}

fn json_string(value: &JsonValue, key: &str) -> Result<String, String> {
    let JsonValue::Object(object) = value else {
        return Err("spec root must be an object".to_owned());
    };
    let Some(JsonValue::String(text)) = object.get(key) else {
        return Err(format!("spec missing string field '{key}'"));
    };
    Ok(text.clone())
}

fn json_escape(text: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(BASE64_ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(BASE64_ALPHABET[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(BASE64_ALPHABET[(n >> 6) as usize & 63] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(BASE64_ALPHABET[n as usize & 63] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn oracle_output(case_id: &str, kind: &str, payload: &str) -> String {
    let _ = PathBuf::new();
    format!(
        "{{\"engine\":\"aux\",\"caseId\":{},\"kind\":{},\"width\":null,\"height\":null,\"payloadBase64\":\"{}\"}}",
        json_escape(case_id),
        json_escape(kind),
        base64_encode(payload.as_bytes())
    )
}
