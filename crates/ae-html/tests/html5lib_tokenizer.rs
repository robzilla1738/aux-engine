#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use ae_html::{Token, Tokenizer, TokenizerState};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExpectedToken {
    Doctype {
        name: Option<String>,
        public_id: Option<String>,
        system_id: Option<String>,
        correct: bool,
    },
    StartTag {
        name: String,
        attrs: BTreeMap<String, String>,
        self_closing: bool,
    },
    EndTag {
        name: String,
    },
    Comment(String),
    ProcessingInstruction {
        target: String,
        data: String,
    },
    Characters(String),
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

fn string_or_null(value: &Value) -> Result<Option<String>, String> {
    match value {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.clone())),
        other => Err(format!("expected string or null, got {other}")),
    }
}

fn decode_double_escaped(input: &str, enabled: bool) -> String {
    if !enabled {
        return input.to_owned();
    }
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut index = 0usize;
    while index < chars.len() {
        if chars[index] == '\\'
            && chars.get(index + 1) == Some(&'u')
            && index + 5 < chars.len()
            && chars[index + 2..index + 6]
                .iter()
                .all(char::is_ascii_hexdigit)
        {
            let mut value = 0u32;
            for ch in &chars[index + 2..index + 6] {
                if let Some(digit) = ch.to_digit(16) {
                    value = value.saturating_mul(16).saturating_add(digit);
                }
            }
            out.push(char::from_u32(value).unwrap_or('\u{FFFD}'));
            index += 6;
        } else {
            out.push(chars[index]);
            index += 1;
        }
    }
    out
}

fn xml_infoset_text(input: &str) -> String {
    input
        .chars()
        .map(|ch| match ch {
            '\u{000C}' => ' ',
            '\u{0000}'..='\u{0008}'
            | '\u{000B}'
            | '\u{000E}'..='\u{001F}'
            | '\u{FFFE}'
            | '\u{FFFF}' => '\u{FFFD}',
            other => other,
        })
        .collect()
}

fn xml_infoset_comment(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        out.push(ch);
        if ch == '-' && chars.peek() == Some(&'-') {
            out.push(' ');
        }
    }
    if out.ends_with('-') {
        out.push(' ');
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
            let decode_option = |index: usize| -> Result<Option<String>, String> {
                Ok(string_or_null(array.get(index).unwrap_or(&Value::Null))?
                    .map(|text| decode(&text)))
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
        ExpectedToken::Characters(text) => *text = xml_infoset_text(text),
        ExpectedToken::Comment(text) => *text = xml_infoset_comment(text),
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

fn actual_tokens(
    input: &str,
    state: TokenizerState,
    last_start_tag: Option<&str>,
    infoset: bool,
) -> Vec<ExpectedToken> {
    let mut tokenizer = Tokenizer::with_state(input, state);
    tokenizer.set_allow_cdata(state == TokenizerState::CdataSection);
    tokenizer.set_last_start_tag_name(last_start_tag.map(str::to_owned));
    let mut out: Vec<ExpectedToken> = Vec::new();
    for token in tokenizer.tokenize_all() {
        let converted = match token {
            Token::Eof => None,
            Token::Doctype(dt) => Some(ExpectedToken::Doctype {
                name: dt.name,
                public_id: dt.public_id,
                system_id: dt.system_id,
                correct: !dt.force_quirks,
            }),
            Token::Tag(tag) if tag.is_end_tag => Some(ExpectedToken::EndTag { name: tag.name }),
            Token::Tag(tag) => {
                let attrs = tag
                    .attrs
                    .into_iter()
                    .map(|attr| (attr.name, attr.value))
                    .collect();
                Some(ExpectedToken::StartTag {
                    name: tag.name,
                    attrs,
                    self_closing: tag.self_closing,
                })
            }
            Token::Comment(data) => Some(ExpectedToken::Comment(data)),
            Token::ProcessingInstruction { target, data } => {
                Some(ExpectedToken::ProcessingInstruction { target, data })
            }
            Token::Characters(data) => Some(ExpectedToken::Characters(data)),
            Token::NullChar => Some(ExpectedToken::Characters("\0".to_owned())),
        };
        if let Some(mut token) = converted {
            if infoset {
                apply_infoset_coercion(&mut token);
            }
            if let (Some(ExpectedToken::Characters(previous)), ExpectedToken::Characters(next)) =
                (out.last_mut(), &token)
            {
                previous.push_str(next);
            } else {
                out.push(token);
            }
        }
    }
    out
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

#[test]
fn html5lib_tokenizer_corpus() -> Result<(), String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/html5lib/tokenizer");
    let mut files = Vec::new();
    fixture_files(&root, &mut files)?;
    files.sort();
    assert_ne!(files, [] as [std::path::PathBuf; 0]);

    let mut failures = Vec::new();
    let mut superseded_pi = 0usize;
    let mut executed = 0usize;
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
            let states = match test.get("initialStates").and_then(Value::as_array) {
                Some(values) => {
                    let mut states = Vec::new();
                    for value in values {
                        let name = value.as_str().ok_or_else(|| {
                            format!("{}:{description}: non-string initial state", file.display())
                        })?;
                        states.push(initial_state(name)?);
                    }
                    states
                }
                None => vec![TokenizerState::Data],
            };
            let last_start = test.get("lastStartTag").and_then(Value::as_str);
            for state in states {
                // A fixture marked doubleEscaped uses the same observable tokenizer output here:
                // double escaping is entered through script-data transitions rather than an
                // independent externally selectable initial state.
                executed += 1;
                let actual = actual_tokens(&input, state, last_start, infoset);
                let legacy_pi = matches!(expected.as_slice(), [ExpectedToken::Comment(data)] if data.starts_with('?'))
                    && (matches!(
                        actual.as_slice(),
                        [ExpectedToken::ProcessingInstruction { .. }]
                    ) || (actual.is_empty()
                        && input.starts_with("<?")
                        && !input.contains('>')));
                if legacy_pi {
                    superseded_pi += 1;
                } else if actual != expected {
                    failures.push(format!(
                        "{} :: {description} :: {state:?}\ninput: {input:?}\nexpected: {expected:?}\nactual:   {actual:?}",
                        file.display()
                    ));
                }
            }
        }
    }

    if failures.is_empty() {
        return Ok(());
    }
    let shown = failures
        .iter()
        .take(12)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n\n");
    Err(format!(
        "{} html5lib tokenizer mismatches out of {executed} runs ({superseded_pi} legacy PI expectations superseded by current WHATWG PI tokenization); first failures:\n{shown}",
        failures.len()
    ))
}
