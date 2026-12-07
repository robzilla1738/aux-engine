//! Vendored WPT MIME type corpus through the shipped parser.

use std::fs;
use std::path::PathBuf;

use ae_net::MimeType;
use ae_specgen::{JsonValue, parse_json};

fn corpus(name: &str) -> Result<Vec<JsonValue>, String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../corpora/wpt/mimesniff/mime-types/resources")
        .join(name);
    let text =
        fs::read_to_string(&path).map_err(|err| format!("read {}: {err}", path.display()))?;
    let root = parse_json(&text).map_err(|err| format!("parse {}: {err}", path.display()))?;
    root.as_array()
        .ok_or_else(|| format!("{name} root must be an array"))
        .map(<[JsonValue]>::to_vec)
}

fn check(name: &str) -> Result<(), String> {
    let cases = corpus(name)?;
    let mut ran = 0usize;
    let mut failures = Vec::new();
    for case in cases {
        let Some(object) = case.as_object() else {
            continue;
        };
        let input = case
            .get("input")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("{name} case missing input"))?;
        ran += 1;
        let parsed = MimeType::parse(input);
        let actual = parsed.as_ref().map(MimeType::serialize).unwrap_or_default();
        let expected = match case.get("output") {
            Some(JsonValue::Null) | None => String::new(),
            Some(JsonValue::String(value)) => value.clone(),
            Some(_) => return Err(format!("{name} output for {input:?} is not a string")),
        };
        if actual != expected {
            failures.push(format!("{input:?}: expected {expected:?}, got {actual:?}"));
            continue;
        }
        if let Some(minimized) = case
            .get("minimizedMIMEType")
            .and_then(JsonValue::as_str)
            .filter(|value| !value.is_empty())
        {
            let essence = parsed.as_ref().map(MimeType::essence).unwrap_or_default();
            if essence != minimized {
                failures.push(format!(
                    "{input:?} minimized: expected {minimized}, got {essence}"
                ));
            }
        }
        if object.contains_key("encoding") {
            let actual_encoding = parsed.as_ref().and_then(MimeType::charset_encoding_name);
            let expected_encoding = match case.get("encoding") {
                Some(JsonValue::Null) => None,
                Some(JsonValue::String(value)) => Some(value.as_str()),
                _ => return Err(format!("{name} encoding for {input:?} is not a string")),
            };
            if actual_encoding != expected_encoding {
                failures.push(format!(
                    "{input:?} encoding: expected {expected_encoding:?}, got {actual_encoding:?}"
                ));
            }
        }
    }
    if ran == 0 {
        return Err(format!("{name} contained no cases"));
    }
    if failures.is_empty() {
        return Ok(());
    }
    let mut report = format!("{} of {ran} {name} cases failed\n", failures.len());
    for failure in failures.iter().take(20) {
        report.push_str(failure);
        report.push('\n');
    }
    Err(report)
}

#[test]
fn mime_types_json_matches_the_shipped_parser() -> Result<(), String> {
    check("mime-types.json")
}

#[test]
fn generated_mime_types_json_matches_the_shipped_parser() -> Result<(), String> {
    check("generated-mime-types.json")
}
