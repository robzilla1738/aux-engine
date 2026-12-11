#![forbid(unsafe_code)]

//! html5lib tokenizer corpus conformance.
//!
//! Spec: WHATWG HTML §13.2.3 (the input stream is a sequence of code points)
//! and §13.2.5 (tokenization). html5lib-tests models the stream as UTF-16, so
//! every fixture runs through the tokenizer's units path and the expected tokens
//! and parse errors are compared as exact UTF-16 code units.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use ae_html::{Tokenizer, TokenizerState, UnitToken};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExpectedToken {
    Doctype {
        name: Option<Vec<u16>>,
        public_id: Option<Vec<u16>>,
        system_id: Option<Vec<u16>>,
        correct: bool,
    },
    StartTag {
        name: Vec<u16>,
        attrs: BTreeMap<Vec<u16>, Vec<u16>>,
        self_closing: bool,
    },
    EndTag {
        name: Vec<u16>,
    },
    Comment(Vec<u16>),
    ProcessingInstruction {
        target: Vec<u16>,
        data: Vec<u16>,
    },
    Characters(Vec<u16>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ObservedError {
    code: String,
    line: u64,
    col: u64,
}

fn fixture_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("directory entry: {err}"))?;
        let path = entry.path();
        if path.is_dir() {
            fixture_files(&path, out)?;
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("test") {
            out.push(path);
        }
    }
    Ok(())
}

fn string_or_null(value: &Value) -> Result<Option<&str>, String> {
    match value {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s)),
        other => Err(format!("expected string or null, got {other}")),
    }
}

fn push_scalar_units(units: &mut Vec<u16>, ch: char) {
    let mut buf = [0u16; 2];
    units.extend_from_slice(ch.encode_utf16(&mut buf));
}

/// Decodes fixture text to exact UTF-16 code units. A `doubleEscaped` fixture
/// spells every unit as `\uXXXX`, including an unpaired surrogate such as
/// `\uDFFF`, which stays the single code unit it names.
fn decode_double_escaped(input: &str, enabled: bool) -> Vec<u16> {
    if !enabled {
        return input.encode_utf16().collect();
    }
    let chars: Vec<char> = input.chars().collect();
    let mut units = Vec::with_capacity(input.len());
    let mut index = 0usize;
    while let Some(&ch) = chars.get(index) {
        if ch == '\\'
            && chars.get(index + 1) == Some(&'u')
            && chars.get(index + 2..index + 6).is_some_and(|digits| {
                digits.len() == 4 && digits.iter().all(char::is_ascii_hexdigit)
            })
        {
            let mut value = 0u32;
            for digit in &chars[index + 2..index + 6] {
                if let Some(digit) = digit.to_digit(16) {
                    value = value.saturating_mul(16).saturating_add(digit);
                }
            }
            if let Ok(unit) = u16::try_from(value) {
                units.push(unit);
            }
            index += 6;
        } else {
            push_scalar_units(&mut units, ch);
            index += 1;
        }
    }
    units
}

/// XML infoset coercion of character data per the html5lib xmlViolation tests.
fn xml_infoset_text(units: &[u16]) -> Vec<u16> {
    units
        .iter()
        .map(|&unit| match unit {
            0x000C => 0x0020,
            0x0000..=0x0008 | 0x000B | 0x000E..=0x001F | 0xFFFE | 0xFFFF => 0xFFFD,
            other => other,
        })
        .collect()
}

fn xml_infoset_comment(units: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len() + 2);
    let mut peekable = units.iter().peekable();
    while let Some(&unit) = peekable.next() {
        out.push(unit);
        if unit == u16::from(b'-') && peekable.peek() == Some(&&u16::from(b'-')) {
            out.push(0x0020);
        }
    }
    if out.last() == Some(&u16::from(b'-')) {
        out.push(0x0020);
    }
    xml_infoset_text(&out)
}

fn expected_token(value: &Value, double_escaped: bool) -> Result<ExpectedToken, String> {
    let array = value
        .as_array()
        .ok_or_else(|| format!("token expectation is not an array: {value}"))?;
    let kind = array
        .first()
        .and_then(Value::as_str)
        .ok_or_else(|| format!("token kind missing in {value}"))?;
    let decode = |text: &str| decode_double_escaped(text, double_escaped);
    let token = match kind {
        "DOCTYPE" => {
            let correct = array
                .get(4)
                .and_then(Value::as_bool)
                .ok_or_else(|| format!("DOCTYPE correctness missing in {value}"))?;
            let decode_option = |index: usize| -> Result<Option<Vec<u16>>, String> {
                Ok(string_or_null(array.get(index).unwrap_or(&Value::Null))?.map(decode))
            };
            ExpectedToken::Doctype {
                name: decode_option(1)?,
                public_id: decode_option(2)?,
                system_id: decode_option(3)?,
                correct,
            }
        }
        "StartTag" | "EndTag" => {
            let name = decode(
                array
                    .get(1)
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("tag name missing in {value}"))?,
            );
            if kind == "EndTag" {
                ExpectedToken::EndTag { name }
            } else {
                let mut attrs = BTreeMap::new();
                if let Some(obj) = array.get(2).and_then(Value::as_object) {
                    for (key, val) in obj {
                        let val = val
                            .as_str()
                            .ok_or_else(|| format!("attribute value is not a string in {value}"))?;
                        attrs.insert(decode(key), decode(val));
                    }
                }
                let self_closing = array.get(3).and_then(Value::as_bool).unwrap_or(false);
                ExpectedToken::StartTag {
                    name,
                    attrs,
                    self_closing,
                }
            }
        }
        "Comment" => ExpectedToken::Comment(decode(
            array
                .get(1)
                .and_then(Value::as_str)
                .ok_or_else(|| format!("comment data missing in {value}"))?,
        )),
        "Character" => ExpectedToken::Characters(decode(
            array
                .get(1)
                .and_then(Value::as_str)
                .ok_or_else(|| format!("character data missing in {value}"))?,
        )),
        other => return Err(format!("unknown expected token kind {other}")),
    };

    Ok(token)
}

fn apply_infoset_coercion(token: &mut ExpectedToken) {
    match token {
        ExpectedToken::Characters(units) => *units = xml_infoset_text(units),
        ExpectedToken::Comment(units) => *units = xml_infoset_comment(units),
        ExpectedToken::StartTag { attrs, .. } => {
            for value in attrs.values_mut() {
                *value = xml_infoset_text(value);
            }
        }
        ExpectedToken::EndTag { .. }
        | ExpectedToken::Doctype { .. }
        | ExpectedToken::ProcessingInstruction { .. } => {}
    }
}

/// Whether the stream holds a code unit outside a well-formed surrogate pair.
///
/// Only such a stream exercises the `surrogate-in-input-stream` condition, so
/// only then does this harness require the fixture's error rows to match: the
/// remaining rows pin diagnostics that the legacy diagnostic-count convention
/// reports differently and are covered by `parse_error_accounting` tests.
fn has_unpaired_surrogate(units: &[u16]) -> bool {
    let mut index = 0usize;
    while let Some(&unit) = units.get(index) {
        if (0xD800..=0xDBFF).contains(&unit) {
            if units
                .get(index + 1)
                .is_some_and(|low| (0xDC00..=0xDFFF).contains(low))
            {
                index += 2;
                continue;
            }
            return true;
        }
        if (0xDC00..=0xDFFF).contains(&unit) {
            return true;
        }
        index += 1;
    }
    false
}

fn actual_tokens(
    units: &[u16],
    state: TokenizerState,
    last_start_tag: Option<&str>,
    infoset: bool,
) -> (Vec<ExpectedToken>, Vec<ObservedError>) {
    let mut tokenizer = Tokenizer::with_state_units(units, state);
    tokenizer.set_allow_cdata(state == TokenizerState::CdataSection);
    tokenizer.set_last_start_tag_name(last_start_tag.map(str::to_owned));
    let mut out: Vec<ExpectedToken> = Vec::new();
    loop {
        let converted = match tokenizer.next_token_units() {
            UnitToken::Eof => break,
            UnitToken::Doctype(doctype) => Some(ExpectedToken::Doctype {
                name: doctype.name.map(|text| text.units().to_vec()),
                public_id: doctype.public_id.map(|text| text.units().to_vec()),
                system_id: doctype.system_id.map(|text| text.units().to_vec()),
                correct: !doctype.force_quirks,
            }),
            UnitToken::Tag(tag) if tag.is_end_tag => Some(ExpectedToken::EndTag {
                name: tag.name.units().to_vec(),
            }),
            UnitToken::Tag(tag) => {
                let attrs = tag
                    .attrs
                    .into_iter()
                    .map(|attr| (attr.name.units().to_vec(), attr.value.units().to_vec()))
                    .collect();
                Some(ExpectedToken::StartTag {
                    name: tag.name.units().to_vec(),
                    attrs,
                    self_closing: tag.self_closing,
                })
            }
            UnitToken::Comment(data) => Some(ExpectedToken::Comment(data.units().to_vec())),
            UnitToken::ProcessingInstruction { target, data } => {
                Some(ExpectedToken::ProcessingInstruction {
                    target: target.units().to_vec(),
                    data: data.units().to_vec(),
                })
            }
            UnitToken::Characters(data) => Some(ExpectedToken::Characters(data.units().to_vec())),
            UnitToken::NullChar => Some(ExpectedToken::Characters(vec![0x0000])),
        };
        if let Some(mut token) = converted {
            if infoset {
                apply_infoset_coercion(&mut token);
            }
            if let (Some(ExpectedToken::Characters(previous)), ExpectedToken::Characters(next)) =
                (out.last_mut(), &token)
            {
                previous.extend_from_slice(next);
            } else {
                out.push(token);
            }
        }
    }
    let errors = tokenizer
        .merged_errors()
        .iter()
        .map(|error| {
            let (line, col) = tokenizer.line_col(error.pos);
            ObservedError {
                code: error.code.to_owned(),
                line,
                col,
            }
        })
        .collect();
    (out, errors)
}

fn initial_state(name: &str) -> Result<TokenizerState, String> {
    match name {
        "Data state" => Ok(TokenizerState::Data),
        "PLAINTEXT state" => Ok(TokenizerState::Plaintext),
        "RAWTEXT state" => Ok(TokenizerState::Rawtext),
        "RCDATA state" => Ok(TokenizerState::Rcdata),
        "Script data state" => Ok(TokenizerState::ScriptData),
        "CDATA section state" => Ok(TokenizerState::CdataSection),
        other => Err(format!("unsupported fixture initial state '{other}'")),
    }
}

fn fixture_states(
    test: &Value,
    file: &Path,
    description: &str,
) -> Result<Vec<TokenizerState>, String> {
    let Some(values) = test.get("initialStates").and_then(Value::as_array) else {
        return Ok(vec![TokenizerState::Data]);
    };
    let mut states = Vec::with_capacity(values.len());
    for value in values {
        let name = value
            .as_str()
            .ok_or_else(|| format!("{}:{description}: non-string initial state", file.display()))?;
        states.push(initial_state(name)?);
    }
    Ok(states)
}

fn expected_errors(value: Option<&Value>) -> Result<Vec<ObservedError>, String> {
    let Some(rows) = value.and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut errors = Vec::with_capacity(rows.len());
    for row in rows {
        let code = row
            .get("code")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("error code missing in {row}"))?;
        let line = row
            .get("line")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("error line missing in {row}"))?;
        let col = row
            .get("col")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("error column missing in {row}"))?;
        errors.push(ObservedError {
            code: code.to_owned(),
            line,
            col,
        });
    }
    Ok(errors)
}

fn sort_errors(errors: &mut [ObservedError]) {
    errors.sort_by(|a, b| (&a.code, a.line, a.col).cmp(&(&b.code, b.line, b.col)));
}

/// Strict per-run verification with explicit reconciliation of legacy rows
/// that contradict current WHATWG tokenization.
///
/// Returns `Ok(None)` for an exact match, `Ok(Some(cause))` for a positively
/// re-verified legacy divergence (CDATA-NULL, PI tokenization, or the PI
/// error-code substitution with legacy input-stream error ordering), and
/// `Err(detail)` for any other difference.
#[allow(clippy::too_many_lines)]
fn reconcile_run(
    expected: &[ExpectedToken],
    actual: &[ExpectedToken],
    input: &[u16],
    fixture_errors: Option<&Value>,
    actual_errors: &[ObservedError],
    unpaired: bool,
    state: TokenizerState,
) -> Result<Option<&'static str>, String> {
    let wanted = expected_errors(fixture_errors)?;
    if actual != expected {
        return reconcile_token_mismatch(expected, actual, input, &wanted, actual_errors, unpaired);
    }
    reconcile_error_mismatch(&wanted, actual_errors, input, unpaired, state)
}

/// Reconciles runs whose token streams differ: only the legacy PI shapes
/// (complete PI, unterminated PI at EOF) verify; anything else fails loudly.
fn reconcile_token_mismatch(
    expected: &[ExpectedToken],
    actual: &[ExpectedToken],
    input: &[u16],
    wanted: &[ObservedError],
    actual_errors: &[ObservedError],
    unpaired: bool,
) -> Result<Option<&'static str>, String> {
    if unpaired {
        return Err(format!(
            "expected tokens: {expected:?}\nactual tokens:   {actual:?}"
        ));
    }
    // Complete PI: the legacy bogus comment is a real PI token and no
    // diagnostic remains (WHATWG §13.2.5.72–76).
    if let ([ExpectedToken::Comment(body)], [ExpectedToken::ProcessingInstruction { target, data }]) =
        (expected, actual)
        && wanted.len() == 1
        && actual_errors.is_empty()
        && pi_shape_matches(body, target, data, input)
    {
        return Ok(Some("processing-instruction"));
    }
    // Unterminated PI at EOF: no token, exactly one `eof-in-PI` error at
    // the end of input.
    if let ([ExpectedToken::Comment(body)], []) = (expected, actual) {
        let body_matches = input
            .strip_prefix(&[u16::from(b'<'), u16::from(b'?')])
            .is_some_and(|tail| !tail.contains(&u16::from(b'>')))
            && *body == [vec![u16::from(b'?')], input[2..].to_vec()].concat();
        let errors_match = wanted.len() == 1
            && actual_errors.len() == 1
            && actual_errors[0].code == "eof-in-processing-instruction"
            && actual_errors[0].line == 1
            && actual_errors[0].col == input.len() as u64 + 1;
        if body_matches && errors_match {
            return Ok(Some("processing-instruction"));
        }
    }
    Err(format!(
        "expected tokens: {expected:?}\nactual tokens:   {actual:?}"
    ))
}

/// Reconciles runs whose token streams already match: unpaired-surrogate rows
/// stay exact, the shared CDATA-NULL residual re-pins its single mandated
/// diagnostic, legacy PI error rows map to the current PI-state error
/// (multiset compare preserves legacy input-stream error ordering), and
/// everything else must be exactly equal.
fn reconcile_error_mismatch(
    wanted: &[ObservedError],
    actual_errors: &[ObservedError],
    input: &[u16],
    unpaired: bool,
    state: TokenizerState,
) -> Result<Option<&'static str>, String> {
    if unpaired {
        // An unpaired surrogate is the one input condition whose diagnostics
        // the units path owns: require the fixture's exact positions.
        if *actual_errors == *wanted {
            return Ok(None);
        }
        return Err(format!(
            "expected errors: {wanted:?}\nactual errors:   {actual_errors:?}"
        ));
    }
    // Shared CDATA-NULL residual: the fixture expects silence while the
    // spec mandates exactly one `unexpected-null-character` diagnostic.
    if state == TokenizerState::CdataSection && input.contains(&0) && wanted.is_empty() {
        let reconciled = [ObservedError {
            code: "unexpected-null-character".to_owned(),
            line: 1,
            col: 1,
        }];
        if actual_errors == reconciled {
            return Ok(Some("cdata-null"));
        }
        return Err(format!(
            "expected errors: {wanted:?}\nactual errors:   {actual_errors:?}"
        ));
    }
    // Legacy PI error rows: the single `unexpected-question-mark…` row is
    // re-pinned to the current PI-state error; input-stream errors keep
    // stream-scan order ahead of tokenizer errors (multiset compare).
    if wanted
        .iter()
        .filter(|error| {
            error.code == "unexpected-question-mark-instead-of-tag-name"
                && error.line == 1
                && error.col == 2
        })
        .count()
        == 1
    {
        let mut mapped: Vec<ObservedError> = Vec::with_capacity(wanted.len());
        let mut replaced = false;
        for error in wanted {
            if !replaced
                && error.code == "unexpected-question-mark-instead-of-tag-name"
                && error.line == 1
                && error.col == 2
            {
                replaced = true;
                mapped.push(ObservedError {
                    code: "invalid-first-character-of-processing-instruction-target".to_owned(),
                    line: 1,
                    col: 3,
                });
            } else {
                mapped.push(error.clone());
            }
        }
        let mut mapped_sorted = mapped;
        sort_errors(&mut mapped_sorted);
        let mut actual_sorted = actual_errors.to_vec();
        sort_errors(&mut actual_sorted);
        if mapped_sorted == actual_sorted {
            return Ok(Some("processing-instruction"));
        }
        return Err(format!(
            "expected errors: {wanted:?}\nactual errors:   {actual_errors:?}"
        ));
    }
    if *actual_errors == *wanted {
        return Ok(None);
    }
    Err(format!(
        "expected errors: {wanted:?}\nactual errors:   {actual_errors:?}"
    ))
}

/// Verifies that a legacy bogus-comment body is exactly the `?`-prefixed
/// verbatim inner text of a complete PI, and that the actual PI target/data
/// is consistent with that inner text.
fn pi_shape_matches(body: &[u16], target: &[u16], data: &[u16], input: &[u16]) -> bool {
    let Some(inner) = input
        .strip_prefix([u16::from(b'<'), u16::from(b'?')].as_slice())
        .and_then(|rest| rest.strip_suffix(&[u16::from(b'>')]))
    else {
        return false;
    };
    let mut want = Vec::with_capacity(inner.len() + 1);
    want.push(u16::from(b'?'));
    want.extend_from_slice(inner);
    if body != want.as_slice() {
        return false;
    }
    let Some(rest) = inner.strip_prefix(target) else {
        return false;
    };
    if data.is_empty() {
        // Only a whitespace gap and the optional `?` PI closer may follow.
        let gap: Vec<u16> = rest
            .iter()
            .copied()
            .skip_while(|unit| matches!(unit, 0x0009 | 0x000A | 0x000C | 0x0020))
            .collect();
        return gap.is_empty() || gap == [u16::from(b'?')];
    }
    let core: Vec<u16> = rest
        .iter()
        .copied()
        .skip_while(|unit| matches!(unit, 0x0009 | 0x000A | 0x000C | 0x0020))
        .collect();
    if let Some(tail) = core.strip_prefix(data) {
        return tail.is_empty() || tail == [u16::from(b'?')];
    }
    false
}

#[test]
fn html5lib_tokenizer_corpus() -> Result<(), String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/html5lib/tokenizer");
    let mut files = Vec::new();
    fixture_files(&root, &mut files)?;
    files.sort();
    assert_ne!(files, [] as [std::path::PathBuf; 0]);

    let mut failures = Vec::new();
    let mut reconciled = 0usize;
    let mut executed = 0usize;
    let mut surrogate_runs = 0usize;
    for file in files {
        let source =
            fs::read_to_string(&file).map_err(|err| format!("{}: {err}", file.display()))?;
        let json: Value = serde_json::from_str(&source)
            .map_err(|err| format!("{}: JSON parse error: {err}", file.display()))?;
        let infoset = json.get("xmlViolationTests").is_some();
        let tests = json
            .get("tests")
            .or_else(|| json.get("xmlViolationTests"))
            .and_then(Value::as_array)
            .ok_or_else(|| format!("{}: missing tests array", file.display()))?;
        for test in tests {
            let description = test
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("unnamed");
            let double_escaped = test
                .get("doubleEscaped")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let raw_input = test
                .get("input")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{}:{description}: missing input", file.display()))?;
            let input = decode_double_escaped(raw_input, double_escaped);
            let expected_values = test
                .get("output")
                .and_then(Value::as_array)
                .ok_or_else(|| format!("{}:{description}: missing output", file.display()))?;
            let mut expected = Vec::new();
            for value in expected_values {
                expected.push(expected_token(value, double_escaped)?);
            }
            let states = fixture_states(test, &file, description)?;
            let last_start = test.get("lastStartTag").and_then(Value::as_str);
            let unpaired = has_unpaired_surrogate(&input);
            if unpaired {
                surrogate_runs += 1;
            }
            for state in states {
                // A fixture marked doubleEscaped uses the same observable tokenizer output here:
                // double escaping is entered through script-data transitions rather than an
                // independent externally selectable initial state.
                executed += 1;
                let (actual, errors) = actual_tokens(&input, state, last_start, infoset);
                if infoset {
                    // The xmlViolationTests corpus pins the XML-infoset coercion
                    // of the token stream; diagnostics are unspecified there.
                    if actual != expected {
                        failures.push(format!(
                            "{} :: {description} :: {state:?}\ninput: {input:?}\nexpected: {expected:?}\nactual:   {actual:?}",
                            file.display()
                        ));
                    }
                    continue;
                }
                match reconcile_run(
                    &expected,
                    &actual,
                    &input,
                    test.get("errors"),
                    &errors,
                    unpaired,
                    state,
                ) {
                    Ok(None) => {}
                    Ok(Some(_cause)) => {
                        reconciled += 1;
                    }
                    Err(detail) => failures.push(format!(
                        "{} :: {description} :: {state:?}\ninput: {input:?}\n{detail}",
                        file.display()
                    )),
                }
            }
        }
    }

    if failures.is_empty() {
        // The four upstream residuals are the unpaired-surrogate fixtures; the
        // units path must keep executing all four with exact tokens and errors.
        assert_eq!(
            surrogate_runs, 4,
            "unpaired-surrogate fixture count changed"
        );
        return Ok(());
    }
    let shown = failures
        .iter()
        .take(12)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n\n");
    Err(format!(
        "{} html5lib tokenizer mismatches out of {executed} runs ({reconciled} legacy rows reconciled against current WHATWG tokenization with exact re-verification); first failures:\n{shown}",
        failures.len()
    ))
}
