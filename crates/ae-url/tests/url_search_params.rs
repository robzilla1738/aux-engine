//! Deterministic rows ported from the WHATWG `URLSearchParams` WPT files.
//!
//! The upstream files are browser JavaScript; these rows exercise the same
//! expectations through the shipped Rust API (`Url::search_params`,
//! `UrlSearchParams`) without a JavaScript harness. Rows the API deliberately
//! does not provide (live `url.searchParams` identity/iteration mutation,
//! Web IDL `USVString` coercion from arbitrary values) are left to the JS
//! binding in `ae-js-vm` and are not claimed here.
//!
//! Spec: WHATWG URL §5.1 (`application/x-www-form-urlencoded`) and §6.2
//! (`URLSearchParams` class).

use std::fmt::Write as _;
use std::fs;

use ae_url::{Url, UrlSearchParams};

struct Row {
    source: &'static str,
    label: String,
    passed: bool,
    detail: String,
}

fn row(
    source: &'static str,
    label: impl Into<String>,
    passed: bool,
    detail: impl Into<String>,
) -> Row {
    Row {
        source,
        label: label.into(),
        passed,
        detail: detail.into(),
    }
}

fn expect_eq(source: &'static str, label: &str, actual: &str, expected: &str) -> Row {
    row(
        source,
        label,
        actual == expected,
        format!("expected {expected:?}, got {actual:?}"),
    )
}

fn expect_bool(source: &'static str, label: &str, actual: bool, expected: bool) -> Row {
    row(
        source,
        label,
        actual == expected,
        format!("expected {expected}, got {actual}"),
    )
}

#[allow(clippy::too_many_lines)]
fn constructor_rows() -> Vec<Row> {
    const SOURCE: &str = "urlsearchparams-constructor.any.js";
    let mut rows = vec![
        expect_eq(
            SOURCE,
            "Basic URLSearchParams construction",
            &UrlSearchParams::new().serialize(),
            "",
        ),
        expect_eq(
            SOURCE,
            "URLSearchParams constructor, no arguments",
            &UrlSearchParams::parse("").serialize(),
            "",
        ),
        expect_eq(
            SOURCE,
            "URLSearchParams constructor, string",
            &UrlSearchParams::parse("a=b").serialize(),
            "a=b",
        ),
        expect_eq(
            SOURCE,
            "URLSearchParams constructor, remove leading \"?\"",
            &UrlSearchParams::parse("?a=b").serialize(),
            "a=b",
        ),
        expect_eq(
            SOURCE,
            "URLSearchParams constructor, remove only one leading \"?\"",
            &UrlSearchParams::parse("??a=b").serialize(),
            "%3Fa=b",
        ),
        expect_eq(
            SOURCE,
            "URLSearchParams constructor, \"?\"",
            &UrlSearchParams::parse("?").serialize(),
            "",
        ),
        expect_eq(
            SOURCE,
            "URLSearchParams constructor, \"??\"",
            &UrlSearchParams::parse("??").serialize(),
            "%3F=",
        ),
    ];

    let parsed = UrlSearchParams::parse("&a&&& &&&&&a+b=& c&m%c3%b8%c3%b8");
    rows.push(expect_bool(
        SOURCE,
        "weird input has a",
        parsed.has("a", None),
        true,
    ));
    rows.push(expect_bool(
        SOURCE,
        "weird input has a b",
        parsed.has("a b", None),
        true,
    ));
    rows.push(expect_bool(
        SOURCE,
        "weird input has space",
        parsed.has(" ", None),
        true,
    ));
    rows.push(expect_bool(
        SOURCE,
        "weird input has leading-space c",
        parsed.has(" c", None),
        true,
    ));
    rows.push(expect_bool(
        SOURCE,
        "weird input has møø",
        parsed.has("møø", None),
        true,
    ));

    for (input, key, expected) in [
        ("id=0&value=%", "value", "%"),
        ("b=%2sf%2a", "b", "%2sf*"),
        ("b=%2%2af%2a", "b", "%2*f*"),
        ("b=%%2a", "b", "%*"),
        ("a=b+c", "a", "b c"),
        ("a+b=c", "a b", "c"),
        ("a=b%2Bc", "a", "b+c"),
        ("a%2Bb=c", "a+b", "c"),
        ("a=b%20c", "a", "b c"),
        ("a%20b=c", "a b", "c"),
        ("a=b\0c", "a", "b\0c"),
        ("a=b%00c", "a", "b\0c"),
        ("a=b\u{2384}", "a", "b\u{2384}"),
        ("a=b%e2%8e%84", "a", "b\u{2384}"),
        ("a=b\u{1f4a9}c", "a", "b\u{1f4a9}c"),
        ("a=b%f0%9f%92%a9c", "a", "b\u{1f4a9}c"),
    ] {
        let params = UrlSearchParams::parse(input);
        rows.push(expect_eq(
            SOURCE,
            &format!("Parse {input:?}"),
            params.get(key).unwrap_or("<missing>"),
            expected,
        ));
    }

    let equals = UrlSearchParams::parse("=");
    rows.push(expect_bool(
        SOURCE,
        "Parse = has empty name",
        equals.has("", None),
        true,
    ));
    rows.push(expect_eq(
        SOURCE,
        "Parse = value",
        equals.get("").unwrap_or("?"),
        "",
    ));
    rows.push(expect_eq(
        SOURCE,
        "Parse = serialize",
        &equals.serialize(),
        "=",
    ));
    rows
}

#[allow(clippy::too_many_lines)]
fn append_and_accessor_rows() -> Vec<Row> {
    const SOURCE: &str = "urlsearchparams-append.any.js";
    const GET: &str = "urlsearchparams-get.any.js";
    const GETALL: &str = "urlsearchparams-getall.any.js";
    const HAS: &str = "urlsearchparams-has.any.js";
    const DELETE: &str = "urlsearchparams-delete.any.js";
    const SET: &str = "urlsearchparams-set.any.js";
    const STRINGIFIER: &str = "urlsearchparams-stringifier.any.js";
    let mut rows = Vec::new();
    let mut params = UrlSearchParams::new();
    params.append("a", "b");
    params.append("a", "b");
    params.append("a", "c");
    rows.push(expect_eq(
        SOURCE,
        "Append same name",
        &params.serialize(),
        "a=b&a=b&a=c",
    ));
    let mut empty = UrlSearchParams::new();
    empty.append("", "");
    empty.append("", "");
    rows.push(expect_eq(
        SOURCE,
        "Append empty strings",
        &empty.serialize(),
        "=&=",
    ));

    let mut multi = UrlSearchParams::new();
    multi.append("first", "1");
    multi.append("second", "2");
    multi.append("third", "");
    multi.append("first", "10");
    rows.push(expect_eq(
        SOURCE,
        "Append multiple first",
        multi.get("first").unwrap_or("?"),
        "1",
    ));
    rows.push(expect_eq(
        SOURCE,
        "Append multiple second",
        multi.get("second").unwrap_or("?"),
        "2",
    ));
    rows.push(expect_eq(
        SOURCE,
        "Append multiple third",
        multi.get("third").unwrap_or("?"),
        "",
    ));

    let params = UrlSearchParams::parse("a=b&c=d&a=e");
    rows.push(expect_eq(
        GET,
        "Get basics first",
        params.get("a").unwrap_or("?"),
        "b",
    ));
    let params = UrlSearchParams::parse("a=&c=d&a=e");
    rows.push(expect_eq(
        GET,
        "Get empty first",
        params.get("a").unwrap_or("?"),
        "",
    ));

    let params = UrlSearchParams::parse("a=b&c=d&a=e");
    rows.push(expect_eq(
        GETALL,
        "GetAll basics",
        &params.get_all("a").join(","),
        "b,e",
    ));
    let params = UrlSearchParams::parse("a=1&a=2&a=3&a");
    rows.push(expect_eq(
        GETALL,
        "GetAll with bare key",
        &params.get_all("a").join(","),
        "1,2,3,",
    ));

    let params = UrlSearchParams::parse("a=b&a=d&c&e&");
    rows.push(expect_bool(
        HAS,
        "Two-argument has true",
        params.has("a", Some("b")),
        true,
    ));
    rows.push(expect_bool(
        HAS,
        "Two-argument has false",
        params.has("a", Some("c")),
        false,
    ));
    rows.push(expect_bool(
        HAS,
        "Two-argument has bare key",
        params.has("e", Some("")),
        true,
    ));
    let params = UrlSearchParams::parse("a=b&c=d&&");
    rows.push(expect_bool(
        HAS,
        "Has following trailing amp",
        params.has("c", None),
        true,
    ));

    let mut params = UrlSearchParams::parse("a=a&b=b&a=a&c=c");
    params.delete("a", None);
    rows.push(expect_eq(
        DELETE,
        "Delete basics",
        &params.serialize(),
        "b=b&c=c",
    ));
    let mut params = UrlSearchParams::parse("a=b&a=c&b=c&b=d");
    params.delete("a", Some("c"));
    params.delete("b", None);
    rows.push(expect_eq(
        DELETE,
        "Two-argument delete removes matching pairs",
        &params.serialize(),
        "a=b",
    ));

    let mut params = UrlSearchParams::parse("a=b&c=d&a=e");
    params.set("a", "B");
    rows.push(expect_eq(SET, "Set basics", &params.serialize(), "a=B&c=d"));
    let mut params = UrlSearchParams::parse("a=1&a=2&a=3");
    params.set("a", "4");
    rows.push(expect_eq(
        SET,
        "Set keeps first position",
        &params.serialize(),
        "a=4",
    ));

    let mut params = UrlSearchParams::new();
    params.append("a", "b c");
    rows.push(expect_eq(
        STRINGIFIER,
        "Serialize space",
        &params.serialize(),
        "a=b+c",
    ));
    let mut params = UrlSearchParams::new();
    params.append("", "");
    rows.push(expect_eq(
        STRINGIFIER,
        "Serialize empty name and value",
        &params.serialize(),
        "=",
    ));
    let mut params = UrlSearchParams::new();
    params.append("a", "b+c");
    rows.push(expect_eq(
        STRINGIFIER,
        "Serialize +",
        &params.serialize(),
        "a=b%2Bc",
    ));
    let mut params = UrlSearchParams::new();
    params.append("a", "*-._");
    rows.push(expect_eq(
        STRINGIFIER,
        "Serialize *-._",
        &params.serialize(),
        "a=*-._",
    ));
    let mut params = UrlSearchParams::new();
    params.append("a", "b\0c");
    rows.push(expect_eq(
        STRINGIFIER,
        "Serialize \\0",
        &params.serialize(),
        "a=b%00c",
    ));
    let mut params = UrlSearchParams::new();
    params.append("a", "b\u{1f4a9}c");
    rows.push(expect_eq(
        STRINGIFIER,
        "Serialize emoji",
        &params.serialize(),
        "a=b%F0%9F%92%A9c",
    ));
    let params = UrlSearchParams::parse("a=b&c=d&&e&&");
    rows.push(expect_eq(
        STRINGIFIER,
        "Serialize skips empty sequences",
        &params.serialize(),
        "a=b&c=d&e=",
    ));
    let params = UrlSearchParams::parse("id=0&value=%");
    rows.push(expect_eq(
        STRINGIFIER,
        "Serialize lone percent",
        &params.serialize(),
        "id=0&value=%25",
    ));
    let mut all_bytes_ok = true;
    for point in 0u32..=0xFF {
        let Some(ch) = char::from_u32(point) else {
            all_bytes_ok = false;
            break;
        };
        let text = ch.to_string();
        let mut params = UrlSearchParams::new();
        params.append(text.clone(), text.clone());
        let encoded = ae_url::form_urlencoded_encode_bytes(text.as_bytes());
        if params.serialize() != format!("{encoded}={encoded}") {
            all_bytes_ok = false;
            break;
        }
    }
    rows.push(row(
        STRINGIFIER,
        "Serialize U+0000 to U+00FF",
        all_bytes_ok,
        "URLSearchParams encoding diverged from x-www-form-urlencoded byte serializer",
    ));
    rows
}

fn sort_and_url_rows() -> Vec<Row> {
    const SORT: &str = "urlsearchparams-sort.any.js";
    const URL_SP: &str = "url-searchparams.any.js";
    let mut rows = Vec::new();
    for (input, expected) in [
        ("z=b&a=b&z=a&a=a", "a=b&a=a&z=b&z=a"),
        (
            "\u{FFFD}=x&\u{FFFC}&\u{FFFD}=a",
            "%EF%BF%BC=&%EF%BF%BD=x&%EF%BF%BD=a",
        ),
        ("\u{FB03}&\u{1F308}", "%F0%9F%8C%88=&%EF%AC%83="),
        ("é&e\u{FFFD}&e\u{0301}", "e%CC%81=&e%EF%BF%BD=&%C3%A9="),
        (
            "z=z&a=a&z=y&a=b&z=x&a=c&z=w&a=d&z=v&a=e&z=u&a=f&z=t&a=g",
            "a=a&a=b&a=c&a=d&a=e&a=f&a=g&z=z&z=y&z=x&z=w&z=v&z=u&z=t",
        ),
        ("bbb&bb&aaa&aa=x&aa=y", "aa=x&aa=y&aaa=&bb=&bbb="),
        ("z=z&=f&=t&=x", "=f&=t&=x&z=z"),
        ("a\u{1F308}&a\u{1F4A9}", "a%F0%9F%8C%88=&a%F0%9F%92%A9="),
    ] {
        let mut params = UrlSearchParams::parse(input);
        params.sort();
        rows.push(expect_eq(
            SORT,
            &format!("Parse and sort: {input}"),
            &params.serialize(),
            expected,
        ));
        let url = Url::parse(&format!("https://example/?{input}"));
        match url {
            Ok(url) => {
                let mut params = url.search_params();
                params.sort();
                rows.push(expect_eq(
                    SORT,
                    &format!("URL parse and sort: {input}"),
                    &params.serialize(),
                    expected,
                ));
            }
            Err(err) => rows.push(row(
                SORT,
                format!("URL parse and sort: {input}"),
                false,
                err.to_string(),
            )),
        }
    }

    match Url::parse("http://example.org/file??a=b&c=d") {
        Ok(url) => {
            rows.push(expect_eq(
                URL_SP,
                "URL.search with doubled ?",
                &url.search(),
                "??a=b&c=d",
            ));
            rows.push(expect_eq(
                URL_SP,
                "URL.searchParams with doubled ?",
                &url.search_params().serialize(),
                "%3Fa=b&c=d",
            ));
        }
        Err(err) => rows.push(row(
            URL_SP,
            "URL.searchParams with doubled ?",
            false,
            err.to_string(),
        )),
    }
    let mut url = match Url::parse("http://example.org/file?a=b&c=d") {
        Ok(url) => url,
        Err(err) => {
            rows.push(row(URL_SP, "URL constructor", false, err.to_string()));
            return rows;
        }
    };
    url.set_search("e=f&g=h");
    rows.push(expect_eq(
        URL_SP,
        "URL.search setter without ?",
        &url.search(),
        "?e=f&g=h",
    ));
    url.set_search("?e=f&g=h");
    rows.push(expect_eq(
        URL_SP,
        "URL.search setter strips one ?",
        &url.search(),
        "?e=f&g=h",
    ));
    rows.push(expect_eq(
        URL_SP,
        "URL.searchParams after search setter",
        &url.search_params().serialize(),
        "e=f&g=h",
    ));
    rows
}

fn write_report(rows: &[Row]) -> Result<(), String> {
    let Some(path) = std::env::var_os("AUX_URL_PARAMS_REPORT") else {
        return Ok(());
    };
    let pass = rows.iter().filter(|row| row.passed).count();
    let fail = rows.len().saturating_sub(pass);
    let mut report = String::new();
    writeln!(
        report,
        "{{\n  \"suite\": \"wpt/url URLSearchParams\",\n  \"crate\": \"ae-url\",\n  \"totals\": {{\"pass\": {pass}, \"fail\": {fail}, \"measured\": {}}},\n  \"rows\": {{",
        rows.len()
    )
    .map_err(|err| err.to_string())?;
    let mut sources: Vec<&'static str> = rows.iter().map(|row| row.source).collect();
    sources.sort_unstable();
    sources.dedup();
    for (index, source) in sources.iter().enumerate() {
        let source_pass = rows
            .iter()
            .filter(|row| row.source == *source && row.passed)
            .count();
        let source_fail = rows
            .iter()
            .filter(|row| row.source == *source && !row.passed)
            .count();
        writeln!(
            report,
            "    \"{source}\": {{\"pass\": {source_pass}, \"fail\": {source_fail}, \"measured\": {}}}{}",
            source_pass + source_fail,
            if index + 1 < sources.len() { "," } else { "" }
        )
        .map_err(|err| err.to_string())?;
    }
    report.push_str("  }\n}\n");
    fs::write(&path, report).map_err(|err| format!("write {}: {err}", path.display()))
}

#[test]
fn wpt_url_search_params_rows_are_measured_and_green() -> Result<(), String> {
    let mut rows = constructor_rows();
    rows.extend(append_and_accessor_rows());
    rows.extend(sort_and_url_rows());
    write_report(&rows)?;
    let failures: Vec<&Row> = rows.iter().filter(|row| !row.passed).collect();
    if failures.is_empty() {
        return Ok(());
    }
    let mut report = format!(
        "{} of {} URLSearchParams rows failed\n",
        failures.len(),
        rows.len()
    );
    for failure in failures.iter().take(40) {
        writeln!(
            report,
            "{}: {}: {}",
            failure.source, failure.label, failure.detail
        )
        .map_err(|err| err.to_string())?;
    }
    Err(report)
}
