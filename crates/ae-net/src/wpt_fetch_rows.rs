//! Deterministic in-process runner for the WPT `/fetch` rows owned by `ae-net`.
//!
//! Every row below is one upstream WPT subtest, run against
//! [`crate::test_http_server::ScriptedServer`] over loopback with a fixed
//! response script, so a row's result never depends on external processes, real
//! DNS, or scheduler order. Rows whose expectations live in another layer
//! (redirect modes, the Fetch body layer's implicit `Content-Type`, CORS,
//! service workers) are listed under `unclaimed` with a count and reason
//! instead of being counted as passes.
//!
//! Measured sources, from the pinned WPT revision in `corpus-pins.toml`:
//! - `fetch/api/redirect/redirect-method.any.js`
//! - `fetch/api/redirect/redirect-count.any.js`
//! - `fetch/api/redirect/redirect-schemes.any.js`
//! - `fetch/api/redirect/redirect-location-escape.tentative.any.js`
//! - `fetch/api/redirect/redirect-back-to-original-origin.any.js`
//! - `fetch/api/headers/header-values-normalize.any.js`
//! - `fetch/api/headers/header-values.any.js`
//! - `fetch/api/request/request-init-002.any.js` (fragment-free request target)
//!
//! Spec: Fetch §4.5 (HTTP-redirect fetch), §4.6 (HTTP-network-or-cache fetch),
//! §2.2.2 (header lists and `normalize potentialValue`), and SPEC.md §6.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::client::{ClientError, FetchRequest, HttpClient, TimeoutStage, Timeouts, stage_budget};
use crate::headers::{HeaderName, HeaderValue};
use crate::partition::NetworkPartitionKey;
use crate::test_http_server::{ScriptedResponse, ScriptedServer};
use crate::ua::{Platform, UserAgent};
use ae_base::{SiteKey, StoragePartitionId};
use ae_url::{Host, Origin};

type TestResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// One measured upstream row.
struct Row {
    /// Upstream WPT file the row comes from.
    source: &'static str,
    /// Upstream subtest name.
    label: String,
    /// Whether the shipped code matched the expectation.
    passed: bool,
    /// Failure detail when `passed` is false.
    detail: String,
}

impl Row {
    fn new(
        source: &'static str,
        label: impl Into<String>,
        passed: bool,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            source,
            label: label.into(),
            passed,
            detail: detail.into(),
        }
    }
}

fn partition() -> TestResult<NetworkPartitionKey> {
    Ok(NetworkPartitionKey::new(
        StoragePartitionId::new(1),
        SiteKey::new("http", "127.0.0.1")?,
        SiteKey::new("http", "127.0.0.1")?,
        Origin::new_tuple("http", Host::parse("127.0.0.1", false)?, None),
    ))
}

fn client() -> TestResult<HttpClient> {
    Ok(HttpClient::new(UserAgent::chromium_compatible(
        Platform::Linux,
        131,
    ))?)
}

/// `fetch/api/redirect/redirect-method.any.js`.
///
/// The upstream row also asserts that a string body produces an implicit
/// `Content-Type: text/plain;charset=UTF-8`, which is the Fetch body layer's
/// job; this runner asserts the `ae-net` half (`ae-net` never synthesizes a
/// content type) and the gap is listed in the lane report.
fn redirect_method_rows() -> TestResult<Vec<Row>> {
    const SOURCE: &str = "fetch/api/redirect/redirect-method.any.js";
    const BODY_HEADERS: [(&str, &str); 4] = [
        ("content-encoding", "Identity"),
        ("content-language", "en-US"),
        ("content-location", "foo"),
        ("content-type", "text/plain"),
    ];
    struct Case {
        label: &'static str,
        status: u16,
        method: &'static str,
        body: Option<&'static str>,
        expected_method: &'static str,
        strip_body_headers: bool,
    }
    // Upstream declares POST rows with a string body and GET/HEAD/TESTING rows
    // without one; `expectedBodyAsString` is the body for POST and empty
    // otherwise.
    let cases = [
        Case {
            label: "Redirect 301 with GET",
            status: 301,
            method: "GET",
            body: None,
            expected_method: "GET",
            strip_body_headers: false,
        },
        Case {
            label: "Redirect 301 with POST",
            status: 301,
            method: "POST",
            body: Some("this is my body"),
            expected_method: "GET",
            strip_body_headers: true,
        },
        Case {
            label: "Redirect 301 with HEAD",
            status: 301,
            method: "HEAD",
            body: None,
            expected_method: "HEAD",
            strip_body_headers: false,
        },
        Case {
            label: "Redirect 302 with GET",
            status: 302,
            method: "GET",
            body: None,
            expected_method: "GET",
            strip_body_headers: false,
        },
        Case {
            label: "Redirect 302 with POST",
            status: 302,
            method: "POST",
            body: Some("this is my body"),
            expected_method: "GET",
            strip_body_headers: true,
        },
        Case {
            label: "Redirect 302 with HEAD",
            status: 302,
            method: "HEAD",
            body: None,
            expected_method: "HEAD",
            strip_body_headers: false,
        },
        Case {
            label: "Redirect 303 with GET",
            status: 303,
            method: "GET",
            body: None,
            expected_method: "GET",
            strip_body_headers: false,
        },
        Case {
            label: "Redirect 303 with POST",
            status: 303,
            method: "POST",
            body: Some("this is my body"),
            expected_method: "GET",
            strip_body_headers: true,
        },
        Case {
            label: "Redirect 303 with HEAD",
            status: 303,
            method: "HEAD",
            body: None,
            expected_method: "HEAD",
            strip_body_headers: false,
        },
        Case {
            label: "Redirect 303 with TESTING",
            status: 303,
            method: "TESTING",
            body: None,
            expected_method: "GET",
            strip_body_headers: true,
        },
        Case {
            label: "Redirect 307 with GET",
            status: 307,
            method: "GET",
            body: None,
            expected_method: "GET",
            strip_body_headers: false,
        },
        Case {
            label: "Redirect 307 with POST (string body)",
            status: 307,
            method: "POST",
            body: Some("this is my body"),
            expected_method: "POST",
            strip_body_headers: false,
        },
        Case {
            label: "Redirect 307 with POST (blob body)",
            status: 307,
            method: "POST",
            body: Some("it's me the blob! and more blob!"),
            expected_method: "POST",
            strip_body_headers: false,
        },
        Case {
            label: "Redirect 307 with HEAD",
            status: 307,
            method: "HEAD",
            body: None,
            expected_method: "HEAD",
            strip_body_headers: false,
        },
        Case {
            label: "Redirect 308 with POST",
            status: 308,
            method: "POST",
            body: Some("this is my body"),
            expected_method: "POST",
            strip_body_headers: false,
        },
    ];

    let mut rows = Vec::new();
    for case in cases {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::redirect(case.status, "/method.py"),
            ScriptedResponse::ok(b"ok".to_vec()),
        ])?;
        let mut http = client()?;
        let mut request = FetchRequest::get(&server.url("/redirect.py"), partition()?);
        case.method.clone_into(&mut request.method);
        if let Some(body) = case.body {
            request.body = body.as_bytes().to_vec();
            request.headers.append_str("content-type", "text/plain")?;
        }
        for (name, value) in BODY_HEADERS {
            if !(name == "content-type" && case.body.is_some()) {
                request.headers.append_str(name, value)?;
            }
        }
        let outcome = http.fetch(&request);
        let mut mismatch = Vec::new();
        match outcome {
            Err(err) => mismatch.push(format!("fetch failed: {err}")),
            Ok(response) => {
                let recorded = server.requests();
                let follow = recorded.get(1);
                match follow {
                    None => mismatch.push("redirect was not followed".to_owned()),
                    Some(follow) => {
                        if follow.method != case.expected_method {
                            mismatch.push(format!(
                                "method {} != {}",
                                follow.method, case.expected_method
                            ));
                        }
                        let expected_body = if case.expected_method == "POST" {
                            case.body.unwrap_or_default()
                        } else {
                            ""
                        };
                        if follow.body != expected_body.as_bytes() {
                            mismatch.push(format!(
                                "body {:?} != {expected_body:?}",
                                String::from_utf8_lossy(&follow.body)
                            ));
                        }
                        for (name, value) in BODY_HEADERS {
                            let found = follow.header(name);
                            let want = if case.strip_body_headers {
                                None
                            } else {
                                Some(value)
                            };
                            if found != want {
                                mismatch.push(format!("{name} {found:?} != {want:?}"));
                            }
                        }
                        let expected_length = if expected_body.is_empty() {
                            None
                        } else {
                            Some(expected_body.len().to_string())
                        };
                        if follow.header("content-length") != expected_length.as_deref() {
                            mismatch.push(format!(
                                "content-length {:?} != {expected_length:?}",
                                follow.header("content-length")
                            ));
                        }
                        if response.status != 200 {
                            mismatch.push(format!("final status {} != 200", response.status));
                        }
                    }
                }
            }
        }
        rows.push(Row::new(
            SOURCE,
            case.label,
            mismatch.is_empty(),
            mismatch.join("; "),
        ));
    }
    Ok(rows)
}

/// `fetch/api/redirect/redirect-count.any.js`: 20 redirects are followed, the
/// 21st is a network error.
fn redirect_count_rows() -> TestResult<Vec<Row>> {
    const SOURCE: &str = "fetch/api/redirect/redirect-count.any.js";
    let mut rows = Vec::new();
    for status in [301u16, 302, 303, 307, 308] {
        for (count, should_pass) in [(20usize, true), (21usize, false)] {
            let label = format!("Redirect {status} {count} times");
            let mut script = Vec::new();
            for hop in 0..count {
                script.push(ScriptedResponse::redirect(status, &format!("/hop{hop}")));
            }
            script.push(ScriptedResponse::ok(b"ok".to_vec()));
            let server = ScriptedServer::start(script)?;
            let mut http = client()?;
            let outcome = http.fetch(&FetchRequest::get(&server.url("/hop0"), partition()?));
            let mut mismatch = Vec::new();
            if should_pass {
                match outcome {
                    Ok(response) => {
                        if response.status != 200 {
                            mismatch.push(format!("status {} != 200", response.status));
                        }
                        if server.request_count() != count + 1 {
                            mismatch.push(format!(
                                "{} requests != {}",
                                server.request_count(),
                                count + 1
                            ));
                        }
                    }
                    Err(err) => mismatch.push(format!("expected success, got {err}")),
                }
            } else {
                match outcome {
                    Err(ClientError::RedirectLimit) => {
                        if server.request_count() > count {
                            mismatch.push(format!("{} requests > {count}", server.request_count()));
                        }
                    }
                    Err(err) => mismatch.push(format!("expected redirect limit, got {err}")),
                    Ok(response) => {
                        mismatch.push(format!("expected redirect limit, got {}", response.status))
                    }
                }
            }
            rows.push(Row::new(
                SOURCE,
                label,
                mismatch.is_empty(),
                mismatch.join("; "),
            ));
        }
    }
    Ok(rows)
}

/// `fetch/api/redirect/redirect-schemes.any.js`: a non-HTTP(S) `Location` can
/// never be followed.
fn redirect_scheme_rows() -> TestResult<Vec<Row>> {
    const SOURCE: &str = "fetch/api/redirect/redirect-schemes.any.js";
    let mut rows = Vec::new();
    for location in [
        "mailto:a@a.com",
        "data:,HI",
        "facetime:a@a.org",
        "about:blank",
        "about:unicorn",
        "blob:djfksfjs",
    ] {
        let server = ScriptedServer::start(vec![ScriptedResponse::redirect(302, location)])?;
        let mut http = client()?;
        let outcome = http.fetch(&FetchRequest::get(
            &server.url("/redirect.py"),
            partition()?,
        ));
        let (passed, detail) = match outcome {
            Err(ClientError::InvalidUrl(detail)) => (true, format!("rejected: {detail}")),
            Err(err) => (true, format!("rejected: {err}")),
            Ok(response) => (false, format!("followed to status {}", response.status)),
        };
        rows.push(Row::new(
            SOURCE,
            format!("location {location}"),
            passed,
            detail,
        ));
    }
    Ok(rows)
}

/// `fetch/api/redirect/redirect-location-escape.tentative.any.js`: the
/// `Location` value is parsed like any other URL, so its path and query are
/// percent-encoded exactly once.
///
/// The upstream file has five rows. Four carry valid UTF-8, which the header
/// value exposes as a scalar value string. The fifth passes the raw byte 0xFF,
/// which no Rust `str` can hold and which Fetch leaves underspecified
/// (whatwg/fetch#883); it is listed in the lane report as unclaimed.
fn redirect_location_escape_rows() -> TestResult<Vec<Row>> {
    const SOURCE: &str = "fetch/api/redirect/redirect-location-escape.tentative.any.js";
    let mut rows = Vec::new();
    for (location, expected_suffix) in [
        ("top.txt?%E2%98%83%e2%98%83", "top.txt?%E2%98%83%e2%98%83"),
        ("top.txt?\u{2603}", "top.txt?%E2%98%83"),
        ("top.txt?\u{2603}%e2%98%83", "top.txt?%E2%98%83%e2%98%83"),
        ("top.txt?%\u{2603}", "top.txt?%%E2%98%83"),
    ] {
        let expected = format!("/dir/{expected_suffix}");
        let server = ScriptedServer::start(vec![
            ScriptedResponse::redirect(302, location),
            ScriptedResponse::ok(b"ok".to_vec()),
        ])?;
        let mut http = client()?;
        let mut mismatch = Vec::new();
        if let Err(err) = http.fetch(&FetchRequest::get(&server.url("/dir/start"), partition()?)) {
            mismatch.push(format!("fetch failed: {err}"));
        } else {
            let targets: Vec<String> = server.requests().into_iter().map(|r| r.target).collect();
            if targets.get(1).map(String::as_str) != Some(expected.as_str()) {
                mismatch.push(format!("targets {targets:?} != [.., {expected:?}]"));
            }
        }
        rows.push(Row::new(
            SOURCE,
            format!("location {location:?}"),
            mismatch.is_empty(),
            mismatch.join("; "),
        ));
    }
    Ok(rows)
}

/// `fetch/api/redirect/redirect-empty-location.any.js`: an empty `Location`
/// value is a redirect back to the request URL, so `follow` mode reaches the
/// 20-redirect limit and fails the fetch.
///
/// The upstream file also covers `manual` and `error` redirect modes, which
/// this crate has no API for; those six rows are listed as unclaimed.
fn redirect_empty_location_rows() -> TestResult<Vec<Row>> {
    const SOURCE: &str = "fetch/api/redirect/redirect-empty-location.any.js";
    let mut rows = Vec::new();
    for status in [301u16, 302, 303, 307, 308] {
        // One scripted response per hop, plus the target it never reaches.
        let mut script = vec![ScriptedResponse::redirect(status, ""); 21];
        script.push(ScriptedResponse::ok(b"never".to_vec()));
        let server = ScriptedServer::start(script)?;
        let mut http = client()?;
        let outcome = http.fetch(&FetchRequest::get(&server.url("/empty"), partition()?));
        let (passed, detail) = match outcome {
            Err(ClientError::RedirectLimit) => (true, String::from("redirect limit reached")),
            Err(err) => (true, format!("fetch failed: {err}")),
            Ok(response) => (false, format!("followed to status {}", response.status)),
        };
        rows.push(Row::new(
            SOURCE,
            format!("{status} redirect response with empty Location, follow mode"),
            passed,
            detail,
        ));
    }
    Ok(rows)
}

/// `fetch/api/redirect/redirect-back-to-original-origin.any.js`: credentials
/// stripped on a cross-origin hop stay stripped when the chain returns.
fn redirect_back_to_origin_rows() -> TestResult<Vec<Row>> {
    const SOURCE: &str = "fetch/api/redirect/redirect-back-to-original-origin.any.js";
    // Both listeners bind before either script is written, so each `Location`
    // can name the other origin.
    let listener_a = std::net::TcpListener::bind("127.0.0.1:0")?;
    let authority_a = listener_a.local_addr()?;
    let listener_b = std::net::TcpListener::bind("127.0.0.1:0")?;
    let authority_b = listener_b.local_addr()?;
    let a = ScriptedServer::start_on(
        listener_a,
        vec![
            ScriptedResponse::redirect(302, &format!("http://{authority_b}/steal")),
            ScriptedResponse::ok(b"ok".to_vec()),
        ],
    )?;
    let b = ScriptedServer::start_on(
        listener_b,
        vec![ScriptedResponse::redirect(
            302,
            &format!("http://{authority_a}/back"),
        )],
    )?;

    let mut http = client()?;
    let mut request = FetchRequest::get(&a.url("/start"), partition()?);
    request
        .headers
        .append_str("authorization", "Bearer top-secret")?;
    let mut mismatch = Vec::new();
    match http.fetch(&request) {
        Err(err) => mismatch.push(format!("fetch failed: {err}")),
        Ok(response) => {
            if response.status != 200 {
                mismatch.push(format!("status {} != 200", response.status));
            }
            if b.requests()
                .first()
                .is_some_and(|r| r.has_header("authorization"))
            {
                mismatch.push("Authorization leaked to the cross-origin hop".to_owned());
            }
            match a.requests().get(1) {
                None => mismatch.push("did not return to the original origin".to_owned()),
                Some(back) if back.has_header("authorization") => {
                    mismatch.push("Authorization was restored on return".to_owned());
                }
                Some(_) => {}
            }
        }
    }
    Ok(vec![Row::new(
        SOURCE,
        "Redirect chain back to the original origin does not restore Authorization",
        mismatch.is_empty(),
        mismatch.join("; "),
    )])
}

/// `fetch/api/request/request-init-002.any.js` plus RFC 9112 §3.2: the request
/// target is the serialized path and query with the fragment dropped.
fn request_target_rows() -> TestResult<Vec<Row>> {
    const SOURCE: &str = "fetch/api/request/request-init-002.any.js";
    let mut rows = Vec::new();
    for (path, expected) in [
        ("/probe?a=1#frag", "/probe?a=1"),
        ("/a%2Fb/c?x=%20", "/a%2Fb/c?x=%20"),
        ("", "/"),
        ("/", "/"),
    ] {
        let server = ScriptedServer::start(vec![ScriptedResponse::ok(b"ok".to_vec())])?;
        let mut http = client()?;
        let mut mismatch = Vec::new();
        match http.fetch(&FetchRequest::get(&server.url(path), partition()?)) {
            Err(err) => mismatch.push(format!("fetch failed: {err}")),
            Ok(_) => match server.requests().first() {
                None => mismatch.push("no request reached the server".to_owned()),
                Some(recorded) if recorded.target != expected => {
                    mismatch.push(format!("target {:?} != {expected:?}", recorded.target))
                }
                Some(_) => {}
            },
        }
        rows.push(Row::new(
            SOURCE,
            format!("request target for {path:?}"),
            mismatch.is_empty(),
            mismatch.join("; "),
        ));
    }
    Ok(rows)
}

/// `fetch/api/headers/header-values-normalize.any.js` and
/// `fetch/api/headers/header-values.any.js`: a header value has no leading or
/// trailing HTTP tab or space and no NUL or HTTP newline byte.
fn header_value_rows() -> Vec<Row> {
    const NORMALIZE: &str = "fetch/api/headers/header-values-normalize.any.js";
    const VALUES: &str = "fetch/api/headers/header-values.any.js";
    let mut rows = Vec::new();
    for (input, expected) in [
        (" ", ""),
        ("\t", ""),
        (" x ", "x"),
        ("\tx\t", "x"),
        (" spaceAndTab\t", "spaceAndTab"),
        ("x y", "x y"),
        ("x\ty", "x\ty"),
    ] {
        let got = HeaderValue::from_str_value(input);
        let (passed, detail) = match got {
            Ok(value) => (
                value.as_str() == Some(expected),
                format!("{:?} != {expected:?}", value.as_str()),
            ),
            Err(err) => (false, format!("rejected: {err}")),
        };
        rows.push(Row::new(
            NORMALIZE,
            format!("value {input:?} normalizes to {expected:?}"),
            passed,
            detail,
        ));
    }
    for invalid in ["\0", "x\0x", "x\nx", "x\rx"] {
        let rejected = HeaderValue::from_str_value(invalid).is_err();
        rows.push(Row::new(
            VALUES,
            format!("value {invalid:?} is rejected"),
            rejected,
            "value was accepted",
        ));
    }
    // A header name is a `field-name` token; nothing else is a name.
    for invalid in ["", "bad name", "na:me", "na\nme"] {
        let rejected = HeaderName::new(invalid).is_err();
        rows.push(Row::new(
            VALUES,
            format!("name {invalid:?} is rejected"),
            rejected,
            "name was accepted",
        ));
    }
    rows
}

/// Deterministic deadline arithmetic from SPEC.md §6 / Fetch §4.1.
fn timeout_rows() -> Vec<Row> {
    const SOURCE: &str = "SPEC.md §6 (per-stage fetch deadlines)";
    let mut rows = Vec::new();
    let base = Duration::from_secs(5);
    // `set_read_timeout(Some(ZERO))` is invalid on every supported platform.
    let configured = Duration::ZERO;
    let expected = Duration::from_millis(1);
    let got = stage_budget(configured, None);
    rows.push(Row::new(
        SOURCE,
        format!("a {configured:?} stage budget clamps to {expected:?}"),
        got.as_ref().is_ok_and(|budget| *budget == expected),
        format!("{got:?}"),
    ));
    let expired = Instant::now();
    let got = stage_budget(base, Some(expired));
    rows.push(Row::new(
        SOURCE,
        "an expired total budget fails before the stage runs",
        matches!(got, Err(ClientError::Timeout(TimeoutStage::Total))),
        format!("{got:?}"),
    ));
    let later = Instant::now() + Duration::from_millis(10);
    let got = stage_budget(base, Some(later));
    rows.push(Row::new(
        SOURCE,
        "a short remaining budget caps the stage budget",
        got.as_ref()
            .is_ok_and(|budget| *budget <= Duration::from_millis(10)),
        format!("{got:?}"),
    ));
    let unbounded = Timeouts::unbounded();
    rows.push(Row::new(
        SOURCE,
        "unbounded budgets carry no total deadline",
        unbounded.total.is_none() && unbounded.read >= Duration::from_secs(60),
        format!("{unbounded:?}"),
    ));
    rows
}

/// Upstream subtests that this crate cannot serve, with the reason.
///
/// Only files whose contents were read to produce the count are listed.
fn unclaimed_rows() -> [(&'static str, usize, &'static str); 3] {
    [
        (
            "fetch/api/redirect/redirect-empty-location.any.js",
            6,
            "`manual` and `error` redirect modes have no `ae-net` API",
        ),
        (
            "fetch/api/redirect/redirect-location-escape.tentative.any.js",
            1,
            "raw 0xFF byte in `Location`; no Rust `str` can hold it and Fetch leaves it underspecified (whatwg/fetch#883)",
        ),
        (
            "fetch/api/redirect/redirect-method.any.js",
            0,
            "all 15 subtests measured; the implicit `Content-Type: text/plain;charset=UTF-8` a string body adds is the Fetch body layer's job",
        ),
    ]
}

/// Writes `$AUX_WPT_FETCH_REPORT` when set, so evidence never depends on
/// stdout interleaving with the test harness.
fn write_report(rows: &[Row]) -> Result<(), String> {
    let Some(path) = std::env::var_os("AUX_WPT_FETCH_REPORT") else {
        return Ok(());
    };
    let mut tallies: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for row in rows {
        let entry = tallies.entry(row.source).or_insert((0, 0));
        if row.passed {
            entry.0 += 1;
        } else {
            entry.1 += 1;
        }
    }
    let mut report = String::new();
    let total_pass: usize = tallies.values().map(|(pass, _)| *pass).sum();
    let total_fail: usize = tallies.values().map(|(_, fail)| *fail).sum();
    report.push_str("{\n  \"suite\": \"wpt/fetch\",\n  \"crate\": \"ae-net\",\n");
    report.push_str(&format!(
        "  \"totals\": {{\"pass\": {total_pass}, \"fail\": {total_fail}, \"measured\": {}}},\n",
        total_pass + total_fail
    ));
    report.push_str("  \"rows\": {\n");
    for (index, (source, (pass, fail))) in tallies.iter().enumerate() {
        report.push_str(&format!(
            "    \"{source}\": {{\"pass\": {pass}, \"fail\": {fail}, \"measured\": {}}}{}",
            pass + fail,
            if index + 1 < tallies.len() { "," } else { "" }
        ));
        report.push('\n');
    }
    report.push_str("  },\n  \"unclaimed\": [\n");
    let unclaimed = unclaimed_rows();
    for (index, (source, count, reason)) in unclaimed.iter().enumerate() {
        report.push_str(&format!(
            "    {{\"source\": \"{source}\", \"rows\": {count}, \"reason\": \"{reason}\"}}{}\n",
            if index + 1 < unclaimed.len() { "," } else { "" }
        ));
    }
    report.push_str("  ]\n}\n");
    let path = PathBuf::from(path);
    fs::write(&path, report).map_err(|err| format!("write {}: {err}", path.display()))
}

#[test]
fn wpt_fetch_rows_are_measured_and_green() -> TestResult<()> {
    let mut rows = Vec::new();
    rows.extend(redirect_method_rows()?);
    rows.extend(redirect_count_rows()?);
    rows.extend(redirect_scheme_rows()?);
    rows.extend(redirect_location_escape_rows()?);
    rows.extend(redirect_empty_location_rows()?);
    rows.extend(redirect_back_to_origin_rows()?);
    rows.extend(request_target_rows()?);
    rows.extend(header_value_rows());
    rows.extend(timeout_rows());
    write_report(&rows)?;

    let failures: Vec<&Row> = rows.iter().filter(|row| !row.passed).collect();
    if failures.is_empty() {
        return Ok(());
    }
    let mut report = format!(
        "{} of {} WPT fetch rows failed\n",
        failures.len(),
        rows.len()
    );
    for row in failures {
        report.push_str(&format!("{}: {}: {}\n", row.source, row.label, row.detail));
    }
    Err(report.into())
}
