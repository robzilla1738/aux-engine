//! WHATWG URL `urltestdata.json` loader and explicit-executor runner.
//!
//! Spec: WHATWG URL Standard §4.4 (URL parsing) for the behavior under test.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

use ae_specgen::{JsonValue, parse_json};

/// Conditional base annotation used by newer WHATWG URL corpus entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlRelativeTo {
    /// Input parses against any non-null base.
    AnyBase,
    /// Input parses against a non-null base without an opaque path.
    NonOpaquePathBase,
}

/// Complete success component expectation from `urltestdata.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlSuccessExpectation {
    /// Serialized href.
    pub href: String,
    /// Optional serialized origin. Missing means the corpus does not test origin.
    pub origin: Option<String>,
    /// Scheme including trailing colon.
    pub protocol: String,
    /// Username component.
    pub username: String,
    /// Password component.
    pub password: String,
    /// Host including optional port.
    pub host: String,
    /// Hostname without port.
    pub hostname: String,
    /// Serialized port (empty when absent/default).
    pub port: String,
    /// Serialized path.
    pub pathname: String,
    /// Query including leading `?` when present.
    pub search: String,
    /// Fragment including leading `#` when present.
    pub hash: String,
}

/// Expected parse outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlExpectation {
    /// Parsing must succeed and match every supplied component.
    Success(Box<UrlSuccessExpectation>),
    /// Parsing the exact `(input, base)` pair must fail. `relative_to` is preserved as corpus
    /// provenance for adapters that generate conditional positive tests.
    Failure {
        /// Optional conditional-base annotation.
        relative_to: Option<UrlRelativeTo>,
    },
}

/// One object entry in `urltestdata.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlTestCase {
    /// Zero-based object-entry index (comment strings are not counted).
    pub case_index: usize,
    /// Input scalar value string.
    pub input: String,
    /// Optional serialized base URL.
    pub base: Option<String>,
    /// Expected parse outcome.
    pub expectation: UrlExpectation,
}

/// Complete URL components supplied by an engine adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlComponents {
    /// Serialized href.
    pub href: String,
    /// Serialized origin.
    pub origin: String,
    /// Scheme including trailing colon.
    pub protocol: String,
    /// Username component.
    pub username: String,
    /// Password component.
    pub password: String,
    /// Host including optional port.
    pub host: String,
    /// Hostname without port.
    pub hostname: String,
    /// Serialized port (empty when absent/default).
    pub port: String,
    /// Serialized path.
    pub pathname: String,
    /// Query including leading `?` when present.
    pub search: String,
    /// Fragment including leading `#` when present.
    pub hash: String,
}

/// Engine adapter infrastructure error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlExecutionError {
    /// Human-readable diagnostic.
    pub message: String,
}

impl fmt::Display for UrlExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for UrlExecutionError {}

/// Explicit WHATWG URL parser adapter.
pub trait UrlParserExecutor {
    /// Parses `input` with optional serialized `base`.
    ///
    /// Spec: WHATWG URL Standard §4.4 (URL parsing).
    ///
    /// # Errors
    /// Returns [`UrlExecutionError`] when parsing fails or the adapter cannot execute. The runner
    /// compares this result directly against the corpus expectation.
    fn parse_url(
        &self,
        input: &str,
        base: Option<&str>,
    ) -> Result<UrlComponents, UrlExecutionError>;
}

/// One differing component in a success comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlComponentMismatch {
    /// Component field name.
    pub field: &'static str,
    /// Expected serialization.
    pub expected: String,
    /// Actual serialization.
    pub actual: String,
}

/// Result classification for one URL case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlCaseStatus {
    /// Outcome and all tested components match.
    Match,
    /// Expected success but parsing failed.
    UnexpectedFailure {
        /// Executor diagnostic.
        error: String,
    },
    /// Expected failure but parsing succeeded.
    UnexpectedSuccess {
        /// Actual components.
        actual: Box<UrlComponents>,
    },
    /// Success outcome differed in one or more components.
    ComponentsMismatch {
        /// Differing fields.
        mismatches: Vec<UrlComponentMismatch>,
    },
}

/// One URL runner result row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlCaseResult {
    /// Zero-based object-entry index.
    pub case_index: usize,
    /// Input string.
    pub input: String,
    /// Base string.
    pub base: Option<String>,
    /// Result classification.
    pub status: UrlCaseStatus,
}

/// Aggregate URL suite report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlSuiteReport {
    /// Total object cases.
    pub total: usize,
    /// Exact matches.
    pub matched: usize,
    /// Non-matching rows.
    pub failures: Vec<UrlCaseResult>,
}

/// URL corpus load error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlSuiteError {
    /// Filesystem error.
    Io(String),
    /// JSON syntax or schema error.
    Format(String),
}

impl fmt::Display for UrlSuiteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "URL suite I/O error: {msg}"),
            Self::Format(msg) => write!(f, "URL suite format error: {msg}"),
        }
    }
}

impl std::error::Error for UrlSuiteError {}

/// Parses WHATWG `urltestdata.json` text. String entries are corpus comments and skipped;
/// object entries are strict test cases.
///
/// # Errors
/// Returns [`UrlSuiteError`] for malformed JSON or schema violations.
pub fn parse_urltestdata(input: &str) -> Result<Vec<UrlTestCase>, UrlSuiteError> {
    let root =
        parse_json(input).map_err(|err| UrlSuiteError::Format(format!("JSON error: {err}")))?;
    let rows = root
        .as_array()
        .ok_or_else(|| UrlSuiteError::Format("urltestdata root must be an array".to_owned()))?;
    let mut cases = Vec::new();
    for (row_index, row) in rows.iter().enumerate() {
        if row.as_str().is_some() {
            continue;
        }
        let object = row.as_object().ok_or_else(|| {
            UrlSuiteError::Format(format!(
                "entry {row_index} must be a string comment or object"
            ))
        })?;
        cases.push(parse_url_case(object, cases.len(), row_index)?);
    }
    if cases.is_empty() {
        return Err(UrlSuiteError::Format(
            "urltestdata contains no object test cases".to_owned(),
        ));
    }
    Ok(cases)
}

/// Loads WHATWG `urltestdata.json` from an explicit path.
///
/// # Errors
/// Returns [`UrlSuiteError`] if reading or parsing fails.
pub fn load_urltestdata(path: &Path) -> Result<Vec<UrlTestCase>, UrlSuiteError> {
    let source = fs::read_to_string(path)
        .map_err(|err| UrlSuiteError::Io(format!("failed to read {}: {err}", path.display())))?;
    parse_urltestdata(&source)
}

/// Executes URL cases through the explicit parser adapter.
///
/// Spec: WHATWG URL Standard §4.4 (URL parsing).
#[must_use]
pub fn run_url_suite(cases: &[UrlTestCase], executor: &dyn UrlParserExecutor) -> UrlSuiteReport {
    let mut matched = 0usize;
    let mut failures = Vec::new();
    for case in cases {
        let actual = executor.parse_url(&case.input, case.base.as_deref());
        let status = match (&case.expectation, actual) {
            (UrlExpectation::Success(expected), Ok(actual)) => {
                let mismatches = compare_url_components(expected, &actual);
                if mismatches.is_empty() {
                    UrlCaseStatus::Match
                } else {
                    UrlCaseStatus::ComponentsMismatch { mismatches }
                }
            }
            (UrlExpectation::Success(_), Err(err)) => {
                UrlCaseStatus::UnexpectedFailure { error: err.message }
            }
            (UrlExpectation::Failure { .. }, Ok(actual)) => UrlCaseStatus::UnexpectedSuccess {
                actual: Box::new(actual),
            },
            (UrlExpectation::Failure { .. }, Err(_)) => UrlCaseStatus::Match,
        };
        if status == UrlCaseStatus::Match {
            matched += 1;
        } else {
            failures.push(UrlCaseResult {
                case_index: case.case_index,
                input: case.input.clone(),
                base: case.base.clone(),
                status,
            });
        }
    }
    UrlSuiteReport {
        total: cases.len(),
        matched,
        failures,
    }
}

/// Compares expected and actual URL success components field-by-field.
#[must_use]
pub fn compare_url_components(
    expected: &UrlSuccessExpectation,
    actual: &UrlComponents,
) -> Vec<UrlComponentMismatch> {
    let mut mismatches = Vec::new();
    compare_field(&mut mismatches, "href", &expected.href, &actual.href);
    if let Some(expected_origin) = &expected.origin {
        compare_field(&mut mismatches, "origin", expected_origin, &actual.origin);
    }
    compare_field(
        &mut mismatches,
        "protocol",
        &expected.protocol,
        &actual.protocol,
    );
    compare_field(
        &mut mismatches,
        "username",
        &expected.username,
        &actual.username,
    );
    compare_field(
        &mut mismatches,
        "password",
        &expected.password,
        &actual.password,
    );
    compare_field(&mut mismatches, "host", &expected.host, &actual.host);
    compare_field(
        &mut mismatches,
        "hostname",
        &expected.hostname,
        &actual.hostname,
    );
    compare_field(&mut mismatches, "port", &expected.port, &actual.port);
    compare_field(
        &mut mismatches,
        "pathname",
        &expected.pathname,
        &actual.pathname,
    );
    compare_field(&mut mismatches, "search", &expected.search, &actual.search);
    compare_field(&mut mismatches, "hash", &expected.hash, &actual.hash);
    mismatches
}

fn compare_field(
    mismatches: &mut Vec<UrlComponentMismatch>,
    field: &'static str,
    expected: &str,
    actual: &str,
) {
    if expected != actual {
        mismatches.push(UrlComponentMismatch {
            field,
            expected: expected.to_owned(),
            actual: actual.to_owned(),
        });
    }
}

fn parse_url_case(
    object: &BTreeMap<String, JsonValue>,
    case_index: usize,
    row_index: usize,
) -> Result<UrlTestCase, UrlSuiteError> {
    let context = format!("entry {row_index}");
    let input = required_string(object, "input", &context)?;
    let base = match object.get("base") {
        Some(JsonValue::Null) => None,
        Some(JsonValue::String(base)) => Some(base.clone()),
        _ => {
            return Err(UrlSuiteError::Format(format!(
                "{context}.base must be null or a string"
            )));
        }
    };
    let failure = object.get("failure").and_then(JsonValue::as_bool) == Some(true);
    let relative_to = match object.get("relativeTo") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::String(raw)) if raw == "any-base" => Some(UrlRelativeTo::AnyBase),
        Some(JsonValue::String(raw)) if raw == "non-opaque-path-base" => {
            Some(UrlRelativeTo::NonOpaquePathBase)
        }
        Some(JsonValue::String(raw)) => {
            return Err(UrlSuiteError::Format(format!(
                "{context}.relativeTo has unsupported value '{raw}'"
            )));
        }
        Some(_) => {
            return Err(UrlSuiteError::Format(format!(
                "{context}.relativeTo must be a string"
            )));
        }
    };

    let expectation = if failure {
        if object.contains_key("href") {
            return Err(UrlSuiteError::Format(format!(
                "{context} may not contain both failure=true and href"
            )));
        }
        UrlExpectation::Failure { relative_to }
    } else {
        if relative_to.is_some() {
            return Err(UrlSuiteError::Format(format!(
                "{context}.relativeTo currently requires failure=true in urltestdata"
            )));
        }
        UrlExpectation::Success(Box::new(UrlSuccessExpectation {
            href: required_string(object, "href", &context)?,
            origin: optional_string(object, "origin", &context)?,
            protocol: required_string(object, "protocol", &context)?,
            username: required_string(object, "username", &context)?,
            password: required_string(object, "password", &context)?,
            host: required_string(object, "host", &context)?,
            hostname: required_string(object, "hostname", &context)?,
            port: required_string(object, "port", &context)?,
            pathname: required_string(object, "pathname", &context)?,
            search: required_string(object, "search", &context)?,
            hash: required_string(object, "hash", &context)?,
        }))
    };
    Ok(UrlTestCase {
        case_index,
        input,
        base,
        expectation,
    })
}

fn required_string(
    object: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<String, UrlSuiteError> {
    object
        .get(key)
        .and_then(JsonValue::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| UrlSuiteError::Format(format!("{context} missing string field '{key}'")))
}

fn optional_string(
    object: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<Option<String>, UrlSuiteError> {
    match object.get(key) {
        None => Ok(None),
        Some(JsonValue::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(UrlSuiteError::Format(format!(
            "{context}.{key} must be a string when present"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CORPUS: &str = r#"[
      "comment row",
      {
        "input": "http://example.org/foo bar",
        "base": null,
        "href": "http://example.org/foo%20bar",
        "origin": "http://example.org",
        "protocol": "http:",
        "username": "",
        "password": "",
        "host": "example.org",
        "hostname": "example.org",
        "port": "",
        "pathname": "/foo%20bar",
        "search": "",
        "hash": ""
      },
      {"input": "not a url", "base": null, "failure": true}
    ]"#;

    struct CorpusAnswerExecutor;

    impl UrlParserExecutor for CorpusAnswerExecutor {
        fn parse_url(
            &self,
            input: &str,
            _base: Option<&str>,
        ) -> Result<UrlComponents, UrlExecutionError> {
            if input == "not a url" {
                return Err(UrlExecutionError {
                    message: "invalid URL".to_owned(),
                });
            }
            Ok(UrlComponents {
                href: "http://example.org/foo%20bar".to_owned(),
                origin: "http://example.org".to_owned(),
                protocol: "http:".to_owned(),
                username: String::new(),
                password: String::new(),
                host: "example.org".to_owned(),
                hostname: "example.org".to_owned(),
                port: String::new(),
                pathname: "/foo%20bar".to_owned(),
                search: String::new(),
                hash: String::new(),
            })
        }
    }

    #[test]
    fn parses_urltestdata_and_runs_exact_component_comparison() -> Result<(), UrlSuiteError> {
        let cases = parse_urltestdata(CORPUS)?;
        assert_eq!(cases.len(), 2);
        assert!(matches!(
            cases[1].expectation,
            UrlExpectation::Failure { .. }
        ));
        let report = run_url_suite(&cases, &CorpusAnswerExecutor);
        assert_eq!(report.total, 2);
        assert_eq!(report.matched, 2);
        assert_eq!(report.failures.len(), 0);
        Ok(())
    }

    #[test]
    fn detects_component_mismatch() {
        let expected = UrlSuccessExpectation {
            href: "https://example/".to_owned(),
            origin: Some("https://example".to_owned()),
            protocol: "https:".to_owned(),
            username: String::new(),
            password: String::new(),
            host: "example".to_owned(),
            hostname: "example".to_owned(),
            port: String::new(),
            pathname: "/".to_owned(),
            search: String::new(),
            hash: String::new(),
        };
        let mut actual = UrlComponents {
            href: "https://example/".to_owned(),
            origin: "https://example".to_owned(),
            protocol: "https:".to_owned(),
            username: String::new(),
            password: String::new(),
            host: "example".to_owned(),
            hostname: "example".to_owned(),
            port: String::new(),
            pathname: "/wrong".to_owned(),
            search: String::new(),
            hash: String::new(),
        };
        let mismatches = compare_url_components(&expected, &actual);
        assert_eq!(mismatches.len(), 1);
        assert_eq!(mismatches[0].field, "pathname");
        actual.pathname = "/".to_owned();
        assert_eq!(compare_url_components(&expected, &actual).len(), 0);
    }

    #[test]
    fn rejects_malformed_urltestdata() {
        assert!(parse_urltestdata("{}").is_err());
        assert!(parse_urltestdata("[{\"input\":\"x\"}]").is_err());
        assert!(
            parse_urltestdata(
                "[{\"input\":\"x\",\"base\":null,\"failure\":true,\"href\":\"https://x/\"}]"
            )
            .is_err()
        );
    }
}
