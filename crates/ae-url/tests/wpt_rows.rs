//! Deterministic in-process runner for the WPT `/url` rows owned by `ae-url`.
//!
//! The runner drives the vendored, pinned WPT corpora (`corpus-pins.toml`
//! `[corpus.wpt]`) through the shipped parser exactly the way the upstream
//! browser tests do, counts one row per upstream subtest, and can emit a
//! machine-readable report to `$AUX_WPT_REPORT` for evidence.
//!
//! Rows the browser tests own but this crate cannot serve (iframe +
//! document-encoding pipelines, lone-surrogate JavaScript strings) are recorded
//! as `unclaimed` with the reason, never silently dropped and never counted as
//! passes.
//!
//! Spec: WHATWG URL Standard §4 (parsing/serialization) and §3.3 (host parser
//! `ToASCII` of UTS #46).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

use ae_specgen::{JsonValue, parse_json};
use ae_url::{Url, domain_to_ascii};

fn resources_dir() -> PathBuf {
    PathBuf::from(env!("AUX_CORPORA_DIR")).join("wpt/url/resources")
}

fn corpus(name: &str) -> Result<JsonValue, String> {
    let path = resources_dir().join(name);
    let text =
        fs::read_to_string(&path).map_err(|err| format!("read {}: {err}", path.display()))?;
    parse_json(&text).map_err(|err| format!("parse {}: {err}", path.display()))
}

/// Converts unpaired `\uD800`-`\uDFFF` JSON escapes to `U+FFFD`.
///
/// `IdnaTestV2.json` carries two rows whose input is `a\ud900z`. WHATWG Infra
/// ("convert to a scalar value string") replaces every lone surrogate with
/// U+FFFD before any consumer sees the string, and Rust `str` cannot hold a
/// lone surrogate at all, so this is the corpus-side input conversion the spec
/// requires — not a change to what the row asserts. Paired surrogates (astral
/// code points) are left untouched.
fn scalar_value_string_escapes(text: &str) -> String {
    let hex_value = |slice: &str| u32::from_str_radix(slice, 16).ok();
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let rest = &text[index..];
        if let Some(tail) = rest.strip_prefix("\\u")
            && tail.len() >= 4
            && let Some(unit) = hex_value(&tail[..4])
        {
            if (0xD800..=0xDBFF).contains(&unit) {
                // A following low surrogate makes this a valid astral pair.
                let paired = tail[4..].strip_prefix("\\u").is_some_and(|next| {
                    next.len() >= 4
                        && hex_value(&next[..4]).is_some_and(|low| (0xDC00..=0xDFFF).contains(&low))
                });
                if paired {
                    out.push_str(&rest[..12]);
                    index += 12;
                    continue;
                }
                out.push_str("\\uFFFD");
                index += 6;
                continue;
            }
            if (0xDC00..=0xDFFF).contains(&unit) {
                out.push_str("\\uFFFD");
                index += 6;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap_or('\u{FFFD}');
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

/// Loads a corpus whose JSON may contain lone-surrogate escapes.
fn corpus_scalar(name: &str) -> Result<JsonValue, String> {
    let path = resources_dir().join(name);
    let text =
        fs::read_to_string(&path).map_err(|err| format!("read {}: {err}", path.display()))?;
    let text = scalar_value_string_escapes(&text);
    parse_json(&text).map_err(|err| format!("parse {}: {err}", path.display()))
}

fn string_field<'a>(object: &'a JsonValue, key: &str) -> Result<&'a str, String> {
    object
        .get(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("missing string {key}"))
}

/// Outcome of one upstream row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    /// The shipped parser matches the corpus expectation.
    Pass,
    /// The shipped parser disagrees with the corpus expectation.
    Fail,
}

/// Per-source tallies for one WPT file's rows.
#[derive(Debug, Default, Clone, Copy)]
struct Tally {
    pass: usize,
    fail: usize,
    unclaimed: usize,
}

impl Tally {
    fn record(&mut self, row: Row) {
        match row {
            Row::Pass => self.pass += 1,
            Row::Fail => self.fail += 1,
        }
    }

    fn measured(self) -> usize {
        self.pass + self.fail
    }
}

/// Failure detail, kept for the assertion message and the report.
struct Failures {
    source: &'static str,
    rows: Vec<String>,
}

/// Runs one corpus and returns its tally plus the first failures.
fn run_corpus(
    source: &'static str,
    rows: impl IntoIterator<Item = (String, Row)>,
) -> (Tally, Failures) {
    let mut tally = Tally::default();
    let mut failures = Failures {
        source,
        rows: Vec::new(),
    };
    for (label, row) in rows {
        tally.record(row);
        if row == Row::Fail {
            failures.rows.push(label);
        }
    }
    (tally, failures)
}

/// `IdnaTestV2.json` through `Url::parse("https://<input>/x")`, matching
/// `IdnaTestV2.any.js`: `host`, `hostname`, `pathname`, and `href` must all
/// agree with the corpus.
///
/// Spec: WHATWG URL §3.3 (host parser, `ToASCII`).
fn idna_test_v2_rows() -> Result<(Tally, Failures), String> {
    let root = corpus_scalar("IdnaTestV2.json")?;
    let cases = root
        .as_array()
        .ok_or("IdnaTestV2.json root must be an array")?;
    let rows = cases.iter().filter_map(|case| {
        // Comment strings are not rows; an empty input cannot go through the
        // URL parser, exactly as the upstream test notes.
        let object = case.as_object()?;
        let input = object.get("input")?.as_str()?;
        if input.is_empty() {
            return None;
        }
        let expected = object.get("output")?;
        let label = format!("ToASCII({input:?})");
        let row = match expected {
            JsonValue::Null => match Url::parse(&format!("https://{input}/x")) {
                Ok(url) => {
                    return Some((
                        format!("{label}: expected failure, got {}", url.href()),
                        Row::Fail,
                    ));
                }
                Err(_) => Row::Pass,
            },
            JsonValue::String(want) => match Url::parse(&format!("https://{input}/x")) {
                Ok(url) => {
                    let mut mismatch = Vec::new();
                    if url.hostname() != *want {
                        mismatch.push(format!("hostname {} != {want}", url.hostname()));
                    }
                    if url.host() != *want {
                        mismatch.push(format!("host {} != {want}", url.host()));
                    }
                    if url.pathname() != "/x" {
                        mismatch.push(format!("pathname {} != /x", url.pathname()));
                    }
                    let href = format!("https://{want}/x");
                    if url.href() != href {
                        mismatch.push(format!("href {} != {href}", url.href()));
                    }
                    if mismatch.is_empty() {
                        return Some((label, Row::Pass));
                    }
                    return Some((format!("{label}: {}", mismatch.join("; ")), Row::Fail));
                }
                Err(err) => {
                    return Some((
                        format!("{label}: expected {want}, got error {err}"),
                        Row::Fail,
                    ));
                }
            },
            _ => return Some((format!("{label}: output is not string or null"), Row::Fail)),
        };
        Some((label, row))
    });
    Ok(run_corpus("IdnaTestV2.json", rows))
}

/// `toascii.json` through the host parser's `ToASCII` entry point.
///
/// Spec: WHATWG URL §3.3 step 3 (domain to ASCII).
fn toascii_rows() -> Result<(Tally, Failures), String> {
    let root = corpus("toascii.json")?;
    let cases = root
        .as_array()
        .ok_or("toascii.json root must be an array")?;
    let rows = cases.iter().filter_map(|case| {
        case.as_object()?;
        let input = string_field(case, "input").ok()?;
        let label = format!("toascii({input:?})");
        match case.get("output") {
            Some(JsonValue::Null) => Some(match domain_to_ascii(input, false) {
                Ok(got) => (format!("{label}: expected failure, got {got}"), Row::Fail),
                Err(_) => (label, Row::Pass),
            }),
            Some(JsonValue::String(want)) => Some(match domain_to_ascii(input, false) {
                Ok(got) if got == *want => (label, Row::Pass),
                Ok(got) => (format!("{label}: expected {want}, got {got}"), Row::Fail),
                Err(err) => (
                    format!("{label}: expected {want}, got error {err}"),
                    Row::Fail,
                ),
            }),
            _ => Some((format!("{label}: output is not string or null"), Row::Fail)),
        }
    });
    Ok(run_corpus("toascii.json", rows))
}

/// `urltestdata.json` through the parser, matching `url-constructor.any.js`.
///
/// Spec: WHATWG URL §4.4 (basic URL parser).
fn urltestdata_rows(name: &'static str) -> Result<(Tally, Failures), String> {
    // The JavaScript-only rows use lone-surrogate escapes; WHATWG Infra
    // converts the input to a scalar value string (replacing unpaired
    // surrogates with U+FFFD and pairing valid surrogate pairs) before the URL
    // parser runs, which `corpus_scalar` performs.
    let root = if name.contains("javascript-only") {
        corpus_scalar(name)?
    } else {
        corpus(name)?
    };
    let cases = root.as_array().ok_or("urltestdata root must be an array")?;
    let rows = cases.iter().filter_map(|case| {
        case.as_object()?;
        let input = string_field(case, "input").ok()?;
        let base = match case.get("base") {
            Some(JsonValue::Null) => None,
            Some(JsonValue::String(base)) => Some(base.as_str()),
            _ => return Some((format!("{input}: no base"), Row::Fail)),
        };
        let label = format!("parse({input:?}, base={base:?})");
        let parsed = match base {
            None => Url::parse(input),
            Some(base) => match Url::parse(base) {
                Ok(base) => Url::parse_with_base(input, Some(&base)),
                Err(err) => {
                    return Some((format!("{label}: base failed: {err}"), Row::Fail));
                }
            },
        };
        if case.get("failure").and_then(JsonValue::as_bool) == Some(true) {
            return Some(match parsed {
                Ok(url) => (format!("{label}: parsed as {}", url.href()), Row::Fail),
                Err(_) => (label, Row::Pass),
            });
        }
        let url = match parsed {
            Ok(url) => url,
            Err(err) => return Some((format!("{label}: failed: {err}"), Row::Fail)),
        };
        let mut mismatch = Vec::new();
        for (field, actual) in [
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
        ] {
            match case.get(field) {
                None => {}
                Some(JsonValue::String(expected)) if actual == *expected => {}
                Some(JsonValue::String(expected)) => {
                    mismatch.push(format!("{field}: expected {expected}, got {actual}"));
                }
                Some(_) => mismatch.push(format!("{field}: corpus value is not a string")),
            }
        }
        if let Some(JsonValue::String(expected)) = case.get("searchParams") {
            let actual = url.search_params().serialize();
            if actual != *expected {
                mismatch.push(format!("searchParams: expected {expected}, got {actual}"));
            }
        }
        Some((
            format!("{label}: {}", mismatch.join("; ")),
            if mismatch.is_empty() {
                Row::Pass
            } else {
                Row::Fail
            },
        ))
    });
    Ok(run_corpus(name, rows))
}

/// `setters_tests.json` through the URL attribute setters, matching
/// `url-setters.any.js`.
///
/// Spec: WHATWG URL §6.1 (`URL` class setters).
fn setters_rows() -> Result<(Tally, Failures), String> {
    let root = corpus("setters_tests.json")?;
    let object = root
        .as_object()
        .ok_or("setters_tests.json root must be an object")?;
    let mut rows = Vec::new();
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
            let label = format!("{attribute} {new_value:?} on {href}");
            let Some(expected) = case.get("expected").and_then(JsonValue::as_object) else {
                rows.push((format!("{label}: missing expected"), Row::Fail));
                continue;
            };
            let mut url = match Url::parse(href) {
                Ok(url) => url,
                Err(err) => {
                    rows.push((format!("{label}: constructor failed: {err}"), Row::Fail));
                    continue;
                }
            };
            let applied = apply_setter(&mut url, attribute, new_value);
            if let Err(err) = applied {
                rows.push((format!("{label}: setter failed: {err}"), Row::Fail));
                continue;
            }
            let mut mismatch = Vec::new();
            for (field, want) in expected {
                let Some(want) = want.as_str() else {
                    mismatch.push(format!("{field}: corpus value is not a string"));
                    continue;
                };
                let got = match component(&url, field) {
                    Ok(got) => got,
                    Err(err) => {
                        mismatch.push(err);
                        continue;
                    }
                };
                if got != want {
                    mismatch.push(format!("{field}: expected {want}, got {got}"));
                }
            }
            rows.push((
                format!("{label}: {}", mismatch.join("; ")),
                if mismatch.is_empty() {
                    Row::Pass
                } else {
                    Row::Fail
                },
            ));
        }
    }
    Ok(run_corpus("setter_tests.json", rows))
}

/// Applies one `setters_tests.json` attribute, exactly as `url-setters.any.js`
/// does. Only the `href` setter can fail; component setters ignore values the
/// parser rejects.
///
/// Spec: WHATWG URL §6.1 (`URL` class setters).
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
        "href" => url.set_href(value).map_err(|err| err.to_string())?,
        other => return Err(format!("no setter for {other}")),
    }
    Ok(())
}

/// Reads one URL component by the corpus field name.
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

/// The URL record `url-setters-stripping.any.js` starts every row from.
/// `urlRecord(scheme)` in the upstream file.
fn stripping_record(scheme: &str) -> Result<Url, String> {
    let href = Record {
        scheme,
        ..Record::default()
    }
    .href();
    Url::parse(&href).map_err(|err| format!("record {href}: {err}"))
}

/// `urlString({...})` from the upstream file, with the record's defaults.
struct Record<'a> {
    scheme: &'a str,
    username: &'a str,
    password: &'a str,
    host: &'a str,
    port: &'a str,
    pathname: &'a str,
    search: &'a str,
    hash: &'a str,
}

impl Default for Record<'_> {
    fn default() -> Self {
        Self {
            scheme: "https",
            username: "username",
            password: "password",
            host: "host",
            port: "8000",
            pathname: "path",
            search: "query",
            hash: "fragment",
        }
    }
}

impl Record<'_> {
    fn href(&self) -> String {
        format!(
            "{}://{}:{}@{}:{}/{}?{}#{}",
            self.scheme,
            self.username,
            self.password,
            self.host,
            self.port,
            self.pathname,
            self.search,
            self.hash
        )
    }
}

/// Renders one observed component together with the record it belongs to.
fn pair(component: &str, href: &str) -> String {
    format!("{component:?} in {href:?}")
}

/// Compares an observed component/href rendering with its expectation.
fn check_row(label: String, actual: &str, expected: &str) -> (String, Row) {
    if actual == expected {
        (label, Row::Pass)
    } else {
        (
            format!("{label}: got {actual}, expected {expected}"),
            Row::Fail,
        )
    }
}

/// One `(scheme, code point)` iteration of the upstream loop.
struct StrippingCase {
    scheme: &'static str,
    cp: u32,
}

impl StrippingCase {
    fn cp_string(&self) -> String {
        char::from_u32(self.cp).unwrap_or('\u{0}').to_string()
    }

    /// Only tab, LF, and CR are stripped from setter input.
    fn stripped(&self) -> bool {
        matches!(self.cp, 0x09 | 0x0A | 0x0D)
    }

    fn pct(&self) -> String {
        format!("%{:02X}", self.cp)
    }

    fn expected_scheme(&self) -> &'static str {
        match (self.scheme, self.stripped()) {
            ("https", true) => "http",
            ("https", false) => "https",
            (_, true) => "wpt--",
            (_, false) => "wpt++",
        }
    }

    fn label(&self, property: &str, kind: &str) -> String {
        format!(
            "Setting {property} with {kind} U+{:04X} ({}:)",
            self.cp, self.scheme
        )
    }

    /// The three input shapes the upstream file mutates each property with.
    fn shapes(&self) -> [(&'static str, String); 3] {
        let cp = self.cp_string();
        [
            ("leading", format!("{cp}test")),
            ("middle", format!("te{cp}st")),
            ("trailing", format!("test{cp}")),
        ]
    }

    fn protocol_rows(&self, rows: &mut Vec<(String, Row)>) {
        let replacement = if self.scheme == "https" {
            "http"
        } else {
            "wpt--"
        };
        let cp = self.cp_string();
        for (kind, value) in [
            ("leading", format!("{cp}{replacement}")),
            ("before inserted colon", format!("{replacement}{cp}")),
        ] {
            let mut url = match stripping_record(self.scheme) {
                Ok(url) => url,
                Err(err) => {
                    rows.push((err, Row::Fail));
                    continue;
                }
            };
            url.set_protocol(&value);
            let actual = pair(&url.protocol(), &url.href());
            let expected = pair(
                &format!("{}:", self.expected_scheme()),
                &Record {
                    scheme: self.expected_scheme(),
                    ..Record::default()
                }
                .href(),
            );
            rows.push(check_row(self.label("protocol", kind), &actual, &expected));
        }
    }

    fn credential_rows(&self, rows: &mut Vec<(String, Row)>) {
        for property in ["username", "password"] {
            for (kind, value) in self.shapes() {
                let pct = self.pct();
                let expected = match kind {
                    "leading" => format!("{pct}test"),
                    "middle" => format!("te{pct}st"),
                    _ => format!("test{pct}"),
                };
                let mut url = match stripping_record(self.scheme) {
                    Ok(url) => url,
                    Err(err) => {
                        rows.push((err, Row::Fail));
                        continue;
                    }
                };
                let (username, password) = if property == "username" {
                    url.set_username(&value);
                    (expected, "password".to_owned())
                } else {
                    url.set_password(&value);
                    ("username".to_owned(), expected)
                };
                let actual = pair(&url.protocol(), &url.href());
                let expected = pair(
                    &format!("{}:", self.scheme),
                    &Record {
                        scheme: self.scheme,
                        username: &username,
                        password: &password,
                        ..Record::default()
                    }
                    .href(),
                );
                rows.push(check_row(self.label(property, kind), &actual, &expected));
            }
        }
    }

    fn host_rows(&self, rows: &mut Vec<(String, Row)>) {
        for property in ["host", "hostname"] {
            for (kind, value) in self.shapes() {
                let encoded = if self.scheme == "https" {
                    self.cp_string()
                } else {
                    self.pct()
                };
                let expected_part = match kind {
                    "leading" => format!("{encoded}test"),
                    "middle" => format!("te{encoded}st"),
                    _ => format!("test{encoded}"),
                };
                let expected = if self.cp == 0x00 || (self.scheme == "https" && self.cp == 0x1F) {
                    "host".to_owned()
                } else if self.stripped() {
                    "test".to_owned()
                } else {
                    expected_part
                };
                let mut url = match stripping_record(self.scheme) {
                    Ok(url) => url,
                    Err(err) => {
                        rows.push((err, Row::Fail));
                        continue;
                    }
                };
                if property == "host" {
                    url.set_host(&value);
                } else {
                    url.set_hostname(&value);
                }
                let actual = pair(&url.host(), &url.href());
                let expected = pair(
                    &format!("{expected}:8000"),
                    &Record {
                        scheme: self.scheme,
                        host: &expected,
                        ..Record::default()
                    }
                    .href(),
                );
                rows.push(check_row(self.label(property, kind), &actual, &expected));
            }
        }
    }

    fn port_rows(&self, rows: &mut Vec<(String, Row)>) {
        let cp = self.cp_string();
        for (kind, value, expected) in [
            (
                "leading",
                format!("{cp}9000"),
                if self.stripped() { "9000" } else { "8000" },
            ),
            (
                "middle",
                format!("90{cp}00"),
                if self.stripped() { "9000" } else { "90" },
            ),
            ("trailing", format!("9000{cp}"), "9000"),
        ] {
            let mut url = match stripping_record(self.scheme) {
                Ok(url) => url,
                Err(err) => {
                    rows.push((err, Row::Fail));
                    continue;
                }
            };
            url.set_port(&value);
            let actual = pair(&url.port_str(), &url.href());
            let expected = pair(
                expected,
                &Record {
                    scheme: self.scheme,
                    port: expected,
                    ..Record::default()
                }
                .href(),
            );
            rows.push(check_row(self.label("port", kind), &actual, &expected));
        }
    }

    fn document_rows(&self, rows: &mut Vec<(String, Row)>) {
        let pct = self.pct();
        for (property, separator) in [("pathname", "/"), ("search", "?"), ("hash", "#")] {
            for (kind, value) in self.shapes() {
                let expected = if self.stripped() {
                    "test".to_owned()
                } else {
                    match kind {
                        "leading" => format!("{pct}test"),
                        "middle" => format!("te{pct}st"),
                        _ => format!("test{pct}"),
                    }
                };
                let mut url = match stripping_record(self.scheme) {
                    Ok(url) => url,
                    Err(err) => {
                        rows.push((err, Row::Fail));
                        continue;
                    }
                };
                let actual_property = match property {
                    "pathname" => {
                        url.set_pathname(&value);
                        url.pathname()
                    }
                    "search" => {
                        url.set_search(&value);
                        url.search()
                    }
                    _ => {
                        url.set_hash(&value);
                        url.hash()
                    }
                };
                let (pathname, search, hash) = match property {
                    "pathname" => (expected.clone(), "query".to_owned(), "fragment".to_owned()),
                    "search" => ("path".to_owned(), expected.clone(), "fragment".to_owned()),
                    _ => ("path".to_owned(), "query".to_owned(), expected.clone()),
                };
                let actual = pair(&actual_property, &url.href());
                let expected = pair(
                    &format!("{separator}{expected}"),
                    &Record {
                        scheme: self.scheme,
                        pathname: &pathname,
                        search: &search,
                        hash: &hash,
                        ..Record::default()
                    }
                    .href(),
                );
                rows.push(check_row(self.label(property, kind), &actual, &expected));
            }
        }
    }

    /// The direct `searchParams` rows. The upstream "previously obtained
    /// searchParams" variants need a live view over the URL, which `ae-url`
    /// exposes as a snapshot (`UrlSearchParams::parse`), so they are counted as
    /// unclaimed by the caller.
    fn search_params_rows(&self, rows: &mut Vec<(String, Row)>) {
        for (kind, value) in self.shapes() {
            let expected = if self.stripped() {
                "test".to_owned()
            } else {
                value.clone()
            };
            let mut url = match stripping_record(self.scheme) {
                Ok(url) => url,
                Err(err) => {
                    rows.push((err, Row::Fail));
                    continue;
                }
            };
            url.set_search(&value);
            let pairs: Vec<String> = ae_url::UrlSearchParams::parse(&url.search())
                .iter()
                .map(|(name, item)| format!("({name:?}, {item:?})"))
                .collect();
            rows.push(check_row(
                self.label("search", kind),
                &format!("[{}]", pairs.join(", ")),
                &format!("[({expected:?}, \"\")]"),
            ));
        }
    }
}

/// `url-setters-stripping.any.js`: leading/trailing C0 controls in setter
/// inputs are stripped only for tab/LF/CR, and each setter has its own
/// percent-encode set.
///
/// Spec: WHATWG URL §6.1 (`URL` class setters) and §4.4 (state override).
fn setter_stripping_rows() -> (Tally, Failures) {
    // The upstream file only exercises these code points on both schemes.
    const CODEPOINTS: [u32; 5] = [0x00, 0x09, 0x0A, 0x0D, 0x1F];
    let mut rows = Vec::new();
    let mut unclaimed = 0usize;
    for scheme in ["https", "wpt++"] {
        for cp in CODEPOINTS {
            let case = StrippingCase { scheme, cp };
            case.protocol_rows(&mut rows);
            case.credential_rows(&mut rows);
            case.host_rows(&mut rows);
            case.port_rows(&mut rows);
            case.document_rows(&mut rows);
            case.search_params_rows(&mut rows);
            // One unclaimed row per shape for the live-searchParams variants.
            unclaimed += 3;
        }
    }
    let mut tally = Tally {
        pass: 0,
        fail: 0,
        unclaimed,
    };
    let mut failures = Failures {
        source: "url-setters-stripping.any.js",
        rows: Vec::new(),
    };
    for (label, row) in rows {
        tally.record(row);
        if row == Row::Fail {
            failures.rows.push(label);
        }
    }
    (tally, failures)
}

/// `url-statics-parse.any.js` and `url-statics-canparse.any.js`: the static
/// parse/can-parse rows. JavaScript stringifies `undefined` before the URL
/// parser sees it, so those rows parse the string `"undefined"`.
fn statics_rows() -> (Tally, Failures) {
    const PARSE: &str = "url-statics-parse.any.js";
    const CAN_PARSE: &str = "url-statics-canparse.any.js";
    // (input, base, expected success). Both upstream files carry their own
    // table; the parse table also asserts `URL.parse` returns a fresh object,
    // which a Rust `Url` value satisfies by construction.
    const PARSE_CASES: [(&str, Option<&str>, bool); 7] = [
        ("undefined", None, false),
        ("aaa:b", None, true),
        ("undefined", Some("aaa:b"), false),
        ("aaa:/b", None, true),
        ("undefined", Some("aaa:/b"), true),
        ("https://test:test", None, false),
        ("a", Some("https://b/"), true),
    ];
    const CAN_PARSE_CASES: [(&str, Option<&str>, bool); 8] = [
        ("undefined", None, false),
        ("aaa:b", None, true),
        ("undefined", Some("aaa:b"), false),
        ("undefined", Some("https://test:test/"), false),
        ("aaa:/b", None, true),
        ("undefined", Some("aaa:/b"), true),
        ("https://test:test", None, false),
        ("a", Some("https://b/"), true),
    ];
    let mut tally = Tally::default();
    let mut failures = Failures {
        source: PARSE,
        rows: Vec::new(),
    };
    for (source, cases) in [(PARSE, &PARSE_CASES[..]), (CAN_PARSE, &CAN_PARSE_CASES[..])] {
        for (input, base, expected) in cases {
            let outcome = match base {
                None => Url::parse(input),
                Some(base) => match Url::parse(base) {
                    Ok(base) => Url::parse_with_base(input, Some(&base)),
                    Err(_) => Url::parse("\u{0}invalid-base"),
                },
            };
            let matches_expectation = outcome.is_ok() == *expected;
            tally.record(if matches_expectation {
                Row::Pass
            } else {
                Row::Fail
            });
            if !matches_expectation {
                failures.rows.push(format!(
                    "{source}: parse({input:?}, base={base:?}) success {} != {expected}",
                    outcome.is_ok()
                ));
            }
        }
    }
    // `url-tojson.any.js`: JSON.stringify(new URL("https://example.com/")).
    let tojson = Url::parse("https://example.com/")
        .map(|url| format!("\"{}\"", url.href()))
        .unwrap_or_default();
    let expected = "\"https://example.com/\"".to_owned();
    let passed = tojson == expected;
    tally.record(if passed { Row::Pass } else { Row::Fail });
    if !passed {
        failures
            .rows
            .push(format!("url-tojson.any.js: {tojson} != {expected}"));
    }
    (tally, failures)
}

/// `percent-encoding.window.js` (UTF-8 column): the query and fragment are
/// UTF-8 percent-encoded when the URL is parsed from a scalar value string.
///
/// The non-UTF-8 columns re-encode document bytes in the document's legacy
/// encoding inside an iframe, which belongs to the HTML/Encoding pipeline, so
/// only the always-UTF-8 fragment plus the UTF-8 query column are measured
/// here.
fn percent_encoding_rows() -> Result<(Tally, Failures, usize), String> {
    let root = corpus("percent-encoding.json")?;
    let units = root
        .as_array()
        .ok_or("percent-encoding.json root must be an array")?;
    let mut rows = Vec::new();
    let mut unclaimed = 0usize;
    for unit in units {
        let Some(object) = unit.as_object() else {
            continue;
        };
        let input = string_field(unit, "input")?;
        let outputs = object
            .get("output")
            .and_then(JsonValue::as_object)
            .ok_or("percent-encoding unit missing output")?;
        unclaimed += outputs.len().saturating_sub(1);
        let Some(JsonValue::String(expected)) = outputs.get("utf-8") else {
            return Err(format!(
                "percent-encoding unit {input:?} has no utf-8 output"
            ));
        };
        let href = format!("https://doesnotmatter.invalid/?{input}#{input}");
        let label = format!("Input {input:?} with encoding utf-8");
        match Url::parse(&href) {
            Err(err) => rows.push((format!("{label}: parse failed: {err}"), Row::Fail)),
            Ok(url) => {
                let mut mismatch = Vec::new();
                if url.search() != format!("?{expected}") {
                    mismatch.push(format!("search {} != ?{expected}", url.search()));
                }
                if url.hash() != format!("#{expected}") {
                    mismatch.push(format!("hash {} != #{expected}", url.hash()));
                }
                rows.push((
                    format!("{label}: {}", mismatch.join("; ")),
                    if mismatch.is_empty() {
                        Row::Pass
                    } else {
                        Row::Fail
                    },
                ));
            }
        }
    }
    let (mut tally, failures) = run_corpus("percent-encoding.json", rows);
    tally.unclaimed = unclaimed;
    Ok((tally, failures, unclaimed))
}

/// Writes `$AUX_WPT_REPORT` when set, so evidence collection never depends on
/// stdout interleaving with the test harness.
fn write_report(tallies: &BTreeMap<&str, Tally>) -> Result<(), String> {
    let Some(path) = std::env::var_os("AUX_WPT_REPORT") else {
        return Ok(());
    };
    let path = PathBuf::from(path);
    let mut report = String::new();
    let total_pass: usize = tallies.values().map(|tally| tally.pass).sum();
    let total_fail: usize = tallies.values().map(|tally| tally.fail).sum();
    let total_unclaimed: usize = tallies.values().map(|tally| tally.unclaimed).sum();
    report.push_str("{\n  \"suite\": \"wpt/url\",\n  \"crate\": \"ae-url\",\n");
    writeln!(
        report,
        "  \"totals\": {{\"pass\": {total_pass}, \"fail\": {total_fail}, \"unclaimed\": {total_unclaimed}, \"measured\": {}}},",
        total_pass + total_fail
    )
    .map_err(|err| err.to_string())?;
    report.push_str("  \"rows\": {\n");
    let mut entries: Vec<_> = tallies.iter().collect();
    entries.sort_by_key(|(source, _)| *source);
    for (index, (source, tally)) in entries.iter().enumerate() {
        writeln!(
            report,
            "    \"{source}\": {{\"pass\": {}, \"fail\": {}, \"unclaimed\": {}, \"measured\": {}}}{}",
            tally.pass,
            tally.fail,
            tally.unclaimed,
            tally.measured(),
            if index + 1 < entries.len() { "," } else { "" }
        )
        .map_err(|err| err.to_string())?;
    }
    report.push_str("  }\n}\n");
    fs::write(&path, report).map_err(|err| format!("write {}: {err}", path.display()))
}

#[test]
fn wpt_url_rows_are_measured_and_green() -> Result<(), String> {
    let mut tallies = BTreeMap::new();
    let mut failures = Vec::new();
    let (percent_tally, percent_failures, _) = percent_encoding_rows()?;
    for (name, outcome) in [
        ("IdnaTestV2.json", idna_test_v2_rows()?),
        ("toascii.json", toascii_rows()?),
        ("urltestdata.json", urltestdata_rows("urltestdata.json")?),
        (
            "urltestdata-javascript-only.json",
            urltestdata_rows("urltestdata-javascript-only.json")?,
        ),
        ("setters_tests.json", setters_rows()?),
        ("url-setters-stripping.any.js", setter_stripping_rows()),
        ("url-statics-parse.any.js", statics_rows()),
        ("percent-encoding.json", (percent_tally, percent_failures)),
    ] {
        let (tally, failed) = outcome;
        tallies.insert(name, tally);
        if !failed.rows.is_empty() {
            failures.push(failed);
        }
    }
    write_report(&tallies)?;

    if failures.is_empty() {
        return Ok(());
    }
    let mut report = String::new();
    for failed in &failures {
        writeln!(
            report,
            "{}: {} of {} measured rows failed",
            failed.source,
            failed.rows.len(),
            tallies[failed.source].measured()
        )
        .map_err(|err| err.to_string())?;
        for row in failed.rows.iter().take(20) {
            report.push_str(row);
            report.push('\n');
        }
    }
    Err(report)
}
