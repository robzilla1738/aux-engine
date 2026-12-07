//! Vendored WHATWG URL corpora driven through the shipped `ae-url` parser.

use std::fs;
use std::path::PathBuf;

use ae_specgen::{JsonValue, parse_json};
use ae_url::{Url, UrlError, domain_to_ascii};

fn corpus(name: &str) -> Result<JsonValue, String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../corpora/wpt/url/resources")
        .join(name);
    let text =
        fs::read_to_string(&path).map_err(|err| format!("read {}: {err}", path.display()))?;
    parse_json(&text).map_err(|err| format!("parse {}: {err}", path.display()))
}

fn string_field<'a>(object: &'a JsonValue, key: &str) -> Result<&'a str, String> {
    object
        .get(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("missing string {key}"))
}

#[test]
fn toascii_matches_the_vendored_whatwg_corpus() -> Result<(), String> {
    let root = corpus("toascii.json")?;
    let cases = root
        .as_array()
        .ok_or("toascii.json root must be an array")?;
    let mut failures = Vec::new();
    let mut ran = 0usize;
    for case in cases {
        let Some(object) = case.as_object() else {
            continue;
        };
        let input = string_field(case, "input")?;
        let expected = object.get("output").ok_or("toascii case missing output")?;
        ran += 1;
        let actual = domain_to_ascii(input, false);
        let mismatch = match expected {
            JsonValue::Null => actual
                .ok()
                .map(|got| format!("expected failure, got {got}")),
            JsonValue::String(expected) => match actual {
                Ok(got) if got == *expected => None,
                Ok(got) => Some(format!("expected {expected}, got {got}")),
                Err(err) => Some(format!("expected {expected}, got error {err}")),
            },
            _ => {
                return Err(format!(
                    "toascii output for {input} is not a string or null"
                ));
            }
        };
        if let Some(detail) = mismatch {
            failures.push(format!("{input}: {detail}"));
        }
    }
    if ran == 0 {
        return Err("toascii.json contained no cases".to_owned());
    }
    finish(ran, &failures)
}

#[test]
fn urltestdata_matches_the_vendored_whatwg_corpus() -> Result<(), String> {
    let root = corpus("urltestdata.json")?;
    let cases = root
        .as_array()
        .ok_or("urltestdata.json root must be an array")?;
    let mut failures = Vec::new();
    let mut ran = 0usize;
    for case in cases {
        if case.as_object().is_none() {
            continue;
        }
        let input = string_field(case, "input")?;
        let base = match case.get("base") {
            Some(JsonValue::Null) => None,
            Some(JsonValue::String(base)) => Some(base.as_str()),
            _ => return Err(format!("case {input} has no base")),
        };
        ran += 1;
        let parsed = parse_against(input, base);
        if case.get("failure").and_then(JsonValue::as_bool) == Some(true) {
            if parsed.is_ok() {
                failures.push(format!("{input} (base {base:?}) parsed and should fail"));
            }
            continue;
        }
        let url = match parsed {
            Ok(url) => url,
            Err(err) => {
                failures.push(format!("{input} (base {base:?}) failed: {err}"));
                continue;
            }
        };
        for (field, actual) in component_pairs(&url) {
            match case.get(field) {
                None => {}
                Some(JsonValue::String(expected)) if actual == *expected => {}
                Some(JsonValue::String(expected)) => failures.push(format!(
                    "{input} (base {base:?}) {field}: expected {expected}, got {actual}"
                )),
                Some(_) => {
                    return Err(format!("{input} field {field} is not a string"));
                }
            }
        }
    }
    if ran == 0 {
        return Err("urltestdata.json contained no cases".to_owned());
    }
    finish(ran, &failures)
}

fn parse_against(input: &str, base: Option<&str>) -> Result<Url, UrlError> {
    match base {
        None => Url::parse(input),
        Some(base) => {
            let base = Url::parse(base)?;
            Url::parse_with_base(input, Some(&base))
        }
    }
}

fn component_pairs(url: &Url) -> [(&'static str, String); 11] {
    [
        ("href", url.href()),
        ("origin", url.origin().serialize()),
        ("protocol", url.protocol()),
        ("username", url.username().to_owned()),
        ("password", url.password().to_owned()),
        ("host", url.host()),
        ("hostname", url.hostname()),
        ("port", url.port_str()),
        ("pathname", url.pathname()),
        ("search", url.search()),
        ("hash", url.hash()),
    ]
}

#[test]
fn setters_match_the_vendored_whatwg_corpus() -> Result<(), String> {
    let root = corpus("setters_tests.json")?;
    let object = root
        .as_object()
        .ok_or("setters_tests.json root must be an object")?;
    let mut failures = Vec::new();
    let mut ran = 0usize;
    for (attribute, cases) in object {
        if attribute == "comment" {
            continue;
        }
        let cases = cases
            .as_array()
            .ok_or_else(|| format!("{attribute} is not an array"))?;
        for case in cases {
            let href = string_field(case, "href")?;
            let new_value = string_field(case, "new_value")?;
            let expected = case
                .get("expected")
                .and_then(JsonValue::as_object)
                .ok_or_else(|| format!("{attribute} {href} missing expected"))?;
            ran += 1;
            let mut url = match Url::parse(href) {
                Ok(url) => url,
                Err(err) => {
                    failures.push(format!("{attribute} constructor {href} failed: {err}"));
                    continue;
                }
            };
            apply_setter(&mut url, attribute, new_value)
                .map_err(|err| format!("{attribute}: {err}"))?;
            for (field, want) in expected {
                let Some(want) = want.as_str() else {
                    return Err(format!(
                        "{attribute} {href} expected {field} is not a string"
                    ));
                };
                let got =
                    component(&url, field).map_err(|err| format!("{attribute} {href}: {err}"))?;
                if got != want {
                    failures.push(format!(
                        "{attribute} set {new_value:?} on {href} {field}: expected {want}, got {got}"
                    ));
                }
            }
        }
    }
    if ran == 0 {
        return Err("setters_tests.json contained no cases".to_owned());
    }
    finish(ran, &failures)
}

fn apply_setter(url: &mut Url, attribute: &str, value: &str) -> Result<(), String> {
    match attribute {
        "protocol" => url.set_protocol(value),
        "username" => url.set_username(value),
        "password" => url.set_password(value),
        "host" => url.set_host(value),
        "hostname" => url.set_hostname(value),
        "port" => url.set_port(value),
        "pathname" => url.set_pathname(value),
        "search" => url.set_search(value),
        "hash" => url.set_hash(value),
        "href" => {
            if let Ok(parsed) = Url::parse(value) {
                *url = parsed;
            }
        }
        other => return Err(format!("no setter for {other}")),
    }
    Ok(())
}

fn component(url: &Url, field: &str) -> Result<String, String> {
    Ok(match field {
        "href" => url.href(),
        "origin" => url.origin().serialize(),
        "protocol" => url.protocol(),
        "username" => url.username().to_owned(),
        "password" => url.password().to_owned(),
        "host" => url.host(),
        "hostname" => url.hostname(),
        "port" => url.port_str(),
        "pathname" => url.pathname(),
        "search" => url.search(),
        "hash" => url.hash(),
        other => return Err(format!("unknown URL field {other}")),
    })
}

fn finish(ran: usize, failures: &[String]) -> Result<(), String> {
    if failures.is_empty() {
        assert!(ran > 0);
        return Ok(());
    }
    let mut report = format!("{} of {ran} cases failed\n", failures.len());
    for failure in failures.iter().take(25) {
        report.push_str(failure);
        report.push('\n');
    }
    Err(report)
}
