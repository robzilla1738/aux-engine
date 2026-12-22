//! Vendored WHATWG MIME type corpus driven through the shipped parser.

use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

use ae_net::MimeType;
use ae_specgen::{JsonValue, parse_json};

fn corpus(name: &str) -> Result<JsonValue, String> {
    let path = PathBuf::from(env!("AUX_CORPORA_DIR"))
        .join("wpt/mimesniff/mime-types/resources")
        .join(name);
    let text =
        fs::read_to_string(&path).map_err(|err| format!("read {}: {err}", path.display()))?;
    parse_json(&text).map_err(|err| format!("parse {}: {err}", path.display()))
}

fn check(name: &str) -> Result<usize, String> {
    let root = corpus(name)?;
    let cases = root
        .as_array()
        .ok_or_else(|| format!("{name} root must be an array"))?;
    let objects = cases
        .iter()
        .filter(|case| case.as_object().is_some())
        .count();
    let mut ran = 0usize;
    let mut failures = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        if case.as_str().is_some() {
            continue;
        }
        if case.as_object().is_none() {
            return Err(format!("{name} entry {index} is not a string or object"));
        }
        let Some(input) = case.get("input").and_then(JsonValue::as_str) else {
            return Err(format!("{name} entry {index} is missing input"));
        };
        ran += 1;
        let parsed = MimeType::parse(input);
        let expected_output = match case.get("output") {
            Some(JsonValue::Null) => None,
            Some(JsonValue::String(value)) => Some(value.as_str()),
            _ => {
                return Err(format!(
                    "{name} output for entry {index} is not a string or null"
                ));
            }
        };
        let actual_output = parsed.as_ref().map(MimeType::serialize);
        if actual_output.as_deref() != expected_output {
            failures.push(format!(
                "{input:?}: expected {expected_output:?}, got {actual_output:?}"
            ));
        }
        if let Some(field) = case.get("minimizedMIMEType") {
            let Some(expected) = field.as_str() else {
                return Err(format!(
                    "{name} minimizedMIMEType for {input:?} is not a string"
                ));
            };
            let actual = match &parsed {
                Some(mime) => mime.minimized(),
                None => String::new(),
            };
            if actual != expected {
                failures.push(format!(
                    "{input:?} minimizedMIMEType: expected {expected:?}, got {actual:?}"
                ));
            }
        }
        if let Some(field) = case.get("encoding") {
            let expected = match field {
                JsonValue::Null => None,
                JsonValue::String(value) => Some(value.as_str()),
                _ => {
                    return Err(format!(
                        "{name} encoding for {input:?} is not a string or null"
                    ));
                }
            };
            let actual = parsed.as_ref().and_then(MimeType::charset_encoding_name);
            if actual != expected {
                failures.push(format!(
                    "{input:?} encoding: expected {expected:?}, got {actual:?}"
                ));
            }
        }
    }
    if ran == 0 || ran != objects {
        return Err(format!("{name} compared {ran} of {objects} objects"));
    }
    if failures.is_empty() {
        return Ok(ran);
    }
    let mut report = format!("{} of {ran} {name} cases failed\n", failures.len());
    for failure in failures.iter().take(20) {
        report.push_str(failure);
        report.push('\n');
    }
    if failures.len() > 20 {
        writeln!(report, "... {} more", failures.len() - 20).map_err(|err| err.to_string())?;
    }
    Err(report)
}

#[test]
fn mime_types_json_matches_the_shipped_parser() -> Result<(), String> {
    check("mime-types.json")?;
    Ok(())
}

#[test]
fn generated_mime_types_json_matches_the_shipped_parser() -> Result<(), String> {
    check("generated-mime-types.json")?;
    Ok(())
}

// MIME Sniffing §4.2: minimize a supported MIME type. The vendored corpus is a
// separate table from `mime-types.json`; every row compares the shipped
// `MimeType::minimized` result against the expected serialization.
fn check_minimized(name: &str) -> Result<usize, String> {
    let root = corpus(name)?;
    let cases = root
        .as_array()
        .ok_or_else(|| format!("{name} root must be an array"))?;
    let mut ran = 0usize;
    let mut failures = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        if case.as_object().is_none() {
            return Err(format!("{name} entry {index} is not an object"));
        }
        let input = case
            .get("input")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("{name} entry {index} is missing input"))?;
        let expected = case
            .get("output")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("{name} entry {index} is missing output"))?;
        ran += 1;
        let actual = MimeType::parse(input)
            .map(|mime| mime.minimized())
            .unwrap_or_default();
        if actual != expected {
            failures.push(format!(
                "{name} {input:?}: expected {expected:?}, got {actual:?}"
            ));
        }
    }
    if ran == 0 {
        return Err(format!("{name} contained no cases"));
    }
    if failures.is_empty() {
        return Ok(ran);
    }
    let mut report = format!("{} of {ran} {name} cases failed\n", failures.len());
    for failure in failures.iter().take(20) {
        report.push_str(failure);
        report.push('\n');
    }
    Err(report)
}

#[test]
fn mime_types_minimized_json_matches_the_shipped_minimizer() -> Result<(), String> {
    check_minimized("mime-types-minimized.json")?;
    Ok(())
}

// MIME Sniffing §4.6: MIME type groups. String entries are comments; object
// entries assert exact group membership with no additions or omissions.
fn check_groups(name: &str) -> Result<usize, String> {
    let root = corpus(name)?;
    let cases = root
        .as_array()
        .ok_or_else(|| format!("{name} root must be an array"))?;
    let mut ran = 0usize;
    let mut failures = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        if case.as_str().is_some() {
            continue;
        }
        if case.as_object().is_none() {
            return Err(format!("{name} entry {index} is not a string or object"));
        }
        let input = case
            .get("input")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("{name} entry {index} is missing input"))?;
        let expected = case
            .get("groups")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| format!("{name} entry {index} is missing groups"))?
            .iter()
            .map(|group| {
                group
                    .as_str()
                    .ok_or_else(|| format!("{name} entry {index} has a non-string group"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        ran += 1;
        let Some(mime) = MimeType::parse(input) else {
            failures.push(format!("{name} {input:?}: parse failed"));
            continue;
        };
        let actual = mime.groups();
        if actual != expected {
            failures.push(format!(
                "{name} {input:?}: expected {expected:?}, got {actual:?}"
            ));
        }
    }
    if ran == 0 {
        return Err(format!("{name} contained no cases"));
    }
    if failures.is_empty() {
        return Ok(ran);
    }
    let mut report = format!("{} of {ran} {name} cases failed\n", failures.len());
    for failure in failures.iter().take(20) {
        report.push_str(failure);
        report.push('\n');
    }
    Err(report)
}

#[test]
fn mime_groups_json_matches_the_shipped_group_model() -> Result<(), String> {
    check_groups("mime-groups.json")?;
    Ok(())
}

/// Writes `$AUX_WPT_MIME_REPORT` in `aux-engine/wpt-rows` format when requested.
#[test]
fn mime_report_writes_when_requested() -> Result<(), String> {
    let Some(report_path) = std::env::var_os("AUX_WPT_MIME_REPORT") else {
        return Ok(());
    };
    let rows = [
        (
            "generated-mime-types.json",
            check("generated-mime-types.json")?,
        ),
        ("mime-groups.json", check_groups("mime-groups.json")?),
        (
            "mime-types-minimized.json",
            check_minimized("mime-types-minimized.json")?,
        ),
        ("mime-types.json", check("mime-types.json")?),
    ];
    let total: usize = rows.iter().map(|(_, count)| *count).sum();
    let mut json = String::new();
    writeln!(
        json,
        "{{\n  \"suite\": \"wpt/mimesniff\",\n  \"crate\": \"ae-net\",\n  \"totals\": {{\"pass\": {total}, \"fail\": 0, \"measured\": {total}}},\n  \"rows\": {{"
    )
    .map_err(|err| err.to_string())?;
    for (index, (name, count)) in rows.iter().enumerate() {
        let comma = if index + 1 < rows.len() { "," } else { "" };
        writeln!(
            json,
            "    \"{name}\": {{\"pass\": {count}, \"fail\": 0, \"measured\": {count}}}{comma}"
        )
        .map_err(|err| err.to_string())?;
    }
    json.push_str("  }\n}\n");
    let path = PathBuf::from(report_path);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| format!("create {}: {err}", parent.display()))?;
    }
    fs::write(&path, json).map_err(|err| format!("write {}: {err}", path.display()))
}
