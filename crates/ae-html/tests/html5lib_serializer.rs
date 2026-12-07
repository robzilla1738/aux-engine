//! html5lib serializer corpus, driven through `serialize_html5lib`.

use std::fs;
use std::path::Path;

use ae_html::{Html5libQuotes, Html5libSerializeOptions, Html5libToken, serialize_html5lib};
use serde_json::Value;

fn attrs(value: &Value) -> Result<Vec<(String, String)>, String> {
    match value {
        Value::Object(map) if map.is_empty() => Ok(Vec::new()),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or("missing attribute name")?
                    .to_owned();
                let value = item
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                Ok((name, value))
            })
            .collect(),
        other => Err(format!("unsupported attribute list {other}")),
    }
}

fn token(event: &Value) -> Result<Html5libToken, String> {
    let array = event.as_array().ok_or("serializer event is not an array")?;
    let kind = array
        .first()
        .and_then(Value::as_str)
        .ok_or("missing event kind")?;
    match kind {
        "StartTag" => Ok(Html5libToken::StartTag {
            name: array
                .get(2)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            attrs: attrs(array.get(3).ok_or("missing start-tag attributes")?)?,
        }),
        "EmptyTag" => Ok(Html5libToken::EmptyTag {
            name: array
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            attrs: attrs(array.get(2).ok_or("missing empty-tag attributes")?)?,
        }),
        "EndTag" => Ok(Html5libToken::EndTag {
            name: array
                .get(2)
                .or_else(|| array.get(1))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        }),
        "Characters" => Ok(Html5libToken::Characters(
            array
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        )),
        "Comment" => Ok(Html5libToken::Comment(
            array
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        )),
        "Doctype" => Ok(Html5libToken::Doctype {
            name: array
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            public_id: array
                .get(2)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            system_id: array
                .get(3)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        }),
        other => Err(format!("unsupported serializer event {other}")),
    }
}

fn options_from(value: Option<&Value>) -> Html5libSerializeOptions {
    let mut options = Html5libSerializeOptions::default();
    let Some(object) = value.and_then(Value::as_object) else {
        return options;
    };
    if let Some(mode) = object.get("quote_attr_values") {
        options.quote_attr_values =
            if mode.as_bool() == Some(true) || mode.as_str() == Some("always") {
                Html5libQuotes::Always
            } else if mode.as_str() == Some("spec") {
                Html5libQuotes::Spec
            } else {
                Html5libQuotes::Legacy
            };
    }
    if let Some(quote) = object.get("quote_char").and_then(Value::as_str) {
        options.quote_char = quote.chars().next().unwrap_or('"');
        options.use_best_quote_char = false;
    }
    if let Some(value) = object
        .get("minimize_boolean_attributes")
        .and_then(Value::as_bool)
    {
        options.minimize_boolean_attributes = value;
    }
    if let Some(value) = object.get("use_trailing_solidus").and_then(Value::as_bool) {
        options.use_trailing_solidus = value;
    }
    if let Some(value) = object
        .get("space_before_trailing_solidus")
        .and_then(Value::as_bool)
    {
        options.space_before_trailing_solidus = value;
    }
    if let Some(value) = object.get("escape_lt_in_attrs").and_then(Value::as_bool) {
        options.escape_lt_in_attrs = value;
    }
    if let Some(value) = object.get("escape_rcdata").and_then(Value::as_bool) {
        options.escape_rcdata = value;
    }
    if let Some(value) = object.get("omit_optional_tags").and_then(Value::as_bool) {
        options.omit_optional_tags = value;
    }
    if let Some(value) = object.get("strip_whitespace").and_then(Value::as_bool) {
        options.strip_whitespace = value;
    }
    if let Some(value) = object.get("inject_meta_charset").and_then(Value::as_bool) {
        options.inject_meta_charset = value;
    }
    if let Some(encoding) = object.get("encoding").and_then(Value::as_str) {
        options.encoding = Some(encoding.to_owned());
    }
    options
}

fn accepted(test: &Value) -> Vec<String> {
    test.get("expected")
        .or_else(|| test.get("xhtml"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn html5lib_serializer_corpus() -> Result<(), String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/html5lib/serializer");
    let mut files = Vec::new();
    for entry in fs::read_dir(&root).map_err(|err| err.to_string())? {
        let path = entry.map_err(|err| err.to_string())?.path();
        if path.extension().is_some_and(|ext| ext == "test") {
            files.push(path);
        }
    }
    files.sort();
    let mut total = 0usize;
    let mut failures = Vec::new();
    for path in files {
        let json: Value =
            serde_json::from_str(&fs::read_to_string(&path).map_err(|err| err.to_string())?)
                .map_err(|err| format!("{}: {err}", path.display()))?;
        let tests = json
            .get("tests")
            .and_then(Value::as_array)
            .ok_or("missing tests array")?;
        for test in tests {
            total += 1;
            let description = test
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("unnamed");
            let input = test
                .get("input")
                .and_then(Value::as_array)
                .ok_or("missing input")?;
            let tokens = input.iter().map(token).collect::<Result<Vec<_>, _>>()?;
            let actual = serialize_html5lib(&tokens, &options_from(test.get("options")));
            let expected = accepted(test);
            if !expected.iter().any(|candidate| candidate == &actual) {
                failures.push(format!(
                    "{}::{description}: expected {expected:?}, got {actual:?}",
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("fixture")
                ));
            }
        }
    }
    if total == 0 {
        return Err("serializer corpus contained no tests".to_owned());
    }
    if failures.is_empty() {
        return Ok(());
    }
    let mut report = format!("{} of {total} serializer cases failed\n", failures.len());
    for failure in failures.iter().take(20) {
        report.push_str(failure);
        report.push('\n');
    }
    Err(report)
}
