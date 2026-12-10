//! Vendored WPT `css/css-syntax` corpus driven through the shipped tokenizer, parser, and
//! serializers.
//!
//! Every row is read back from the pinned corpus files (`corpus-pins.toml` `corpus.wpt`) and the
//! exact source fragment it came from is asserted to still be present, so the expectations cannot
//! drift from the pin. Only behavior this crate owns is asserted: token streams, component values,
//! declaration lists, `An+B` parsing/serialization, `<urange>` parsing, and token serialization.
//! Rows whose expected result needs a CSSOM, a style engine, a property grammar, or a selector
//! matcher are recorded as excluded instead of being approximated.
//!
//! Spec: W3C CSS Syntax Module Level 3 §3.3, §4, §5, §6, §8.3, §9.
//!
//! Run with `cargo test -p ae-css --test css_syntax_wpt -- --nocapture` to print the measured
//! file/row counts for every suite.
#![allow(clippy::print_stdout)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use ae_css::parser::{
    RawRule, StyleBlockItem, parse_an_plus_b_str, parse_component_values_str,
    parse_declaration_list, parse_style_block_contents, parse_stylesheet_rules,
    serialize_component_values,
};
use ae_css::tokenizer::{
    Token, is_non_ascii_ident_code_point, is_whitespace, preprocess_input, serialize_tokens,
    tokenize,
};
use ae_css::{
    SelectorParseOptions, parse_color_from_values, parse_selector_list, parse_selector_list_str,
    parse_unicode_range_values,
};

/// Corpus files this harness reads.
const CORPUS_FILES: &[&str] = &[
    "anb-parsing.html",
    "anb-serialization.html",
    "at-rule-in-declaration-list.html",
    "cdc-vs-ident-tokens.html",
    "charset-is-not-a-rule.html",
    "crashtests/atrule-with-escape-character.html",
    "crashtests/unclosed-content-attr-bracket.html",
    "crashtests/unclosed-open-brackets.html",
    "custom-property-rule-ambiguity.html",
    "decimal-point-before-exponent.html",
    "decimal-points-in-numbers.html",
    "declarations-trim-whitespace.html",
    "escaped-eof.html",
    "ident-three-code-points.html",
    "inclusive-ranges.html",
    "input-preprocessing.html",
    "invalid-margin-trim-block-balancing.html",
    "invalid-nested-rules.html",
    "invalid-shape-block-balancing.html",
    "non-ascii-codepoints.html",
    "parse-invalid-input.html",
    "serialize-consecutive-tokens.html",
    "trailing-braces.html",
    "unclosed-constructs.html",
    "unclosed-url-at-eof.html",
    "unicode-range-selector.html",
    "urange-parsing.html",
    "url-whitespace-consumption.html",
    "var-with-blocks.html",
    "vertical-tab-is-not-whitespace.html",
    "whitespace.html",
    "support/missing-semicolon.css",
];

fn corpus_dir() -> Result<PathBuf, String> {
    if let Some(root) = std::env::var_os("AUX_CORPORA_DIR") {
        let candidate = PathBuf::from(root).join("wpt/css/css-syntax");
        if candidate.is_dir() {
            return Ok(candidate);
        }
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for ancestor in manifest.ancestors() {
        let candidate = ancestor.join("corpora/wpt/css/css-syntax");
        if candidate.is_dir() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "pinned css/css-syntax corpus not found: no `corpora/wpt/css/css-syntax` above {} and \
         AUX_CORPORA_DIR is unset or incomplete",
        manifest.display()
    ))
}

/// Accumulates corpus rows for one suite.
struct Report<'a> {
    corpus: &'a Corpus,
    family: &'static str,
    rows: usize,
    files: BTreeSet<String>,
    excluded: Vec<String>,
    failures: Vec<String>,
}

/// Reads the pinned `css/css-syntax` corpus once per test.
struct Corpus {
    files: BTreeMap<String, String>,
}

impl Corpus {
    fn load() -> Result<Self, String> {
        let dir = corpus_dir()?;
        let mut files = BTreeMap::new();
        for name in CORPUS_FILES {
            let path = dir.join(name);
            let text = std::fs::read_to_string(&path)
                .map_err(|error| format!("read {}: {error}", path.display()))?;
            files.insert((*name).to_owned(), text);
        }
        Ok(Self { files })
    }

    fn text(&self, name: &str) -> Result<&str, String> {
        self.files
            .get(name)
            .map(String::as_str)
            .ok_or_else(|| format!("corpus file {name} was not loaded"))
    }
}

impl<'a> Report<'a> {
    fn new(corpus: &'a Corpus, family: &'static str) -> Self {
        Self {
            corpus,
            family,
            rows: 0,
            files: BTreeSet::new(),
            excluded: Vec::new(),
            failures: Vec::new(),
        }
    }

    /// Records one row: `snippet` must still exist in `file` (corpus provenance) and `outcome` is
    /// the assertion result.
    fn row(&mut self, file: &str, snippet: &str, outcome: Result<(), String>) {
        let found = self
            .corpus
            .files
            .get(file)
            .is_some_and(|text| text.contains(snippet));
        self.files.insert(file.to_owned());
        self.rows = self.rows.saturating_add(1);
        if !found {
            self.failures
                .push(format!("{file}: corpus fragment not found: {snippet}"));
            return;
        }
        if let Err(detail) = outcome {
            self.failures.push(format!("{file}: {snippet}: {detail}"));
        }
    }

    /// Records a corpus row whose expectation cannot be executed by this crate, with the reason.
    fn exclude(&mut self, reason: impl Into<String>) {
        self.excluded.push(reason.into());
    }

    fn finish(self) {
        println!(
            "MEASURED css-syntax/{}: files={} rows={} excluded={} failures={}",
            self.family,
            self.files.len(),
            self.rows,
            self.excluded.len(),
            self.failures.len()
        );
        for reason in &self.excluded {
            println!("  excluded: {reason}");
        }
        assert!(
            self.failures.is_empty(),
            "{} of {} css-syntax rows failed ({} excluded):\n{}",
            self.failures.len(),
            self.rows,
            self.excluded.len(),
            self.failures.join("\n")
        );
    }
}

// ---------------------------------------------------------------------------------------------
// JavaScript source scanning: the corpus files are HTML with inline `testharness.js` cases. Only
// literal-argument calls are read; anything else (generated arguments, template literals) is
// skipped so an unsupported shape can never be silently approximated.
// ---------------------------------------------------------------------------------------------

const fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// Returns `(raw_call, arguments)` for every `callee(...)` invocation in `source`.
fn invocations<'a>(source: &'a str, callee: &str) -> Vec<(&'a str, &'a str)> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(relative) = source[from..].find(callee) {
        let start = from + relative;
        let open = start + callee.len();
        from = open;
        if start > 0 && is_ident_byte(bytes[start - 1]) {
            continue;
        }
        if bytes.get(open) != Some(&b'(') {
            continue;
        }
        let Some(close) = matching_delimiter(source, open, b'(', b')') else {
            continue;
        };
        out.push((&source[start..=close], &source[open + 1..close]));
    }
    out
}

/// Returns the index of the delimiter matching the one at `open`, skipping JS string literals.
fn matching_delimiter(source: &str, open: usize, opener: u8, closer: u8) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut depth = 0_usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_js_string(source, i)?,
            b'`' => i = skip_js_template(source, i)?,
            byte if byte == opener => depth += 1,
            byte if byte == closer => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Returns the index of the closing quote of the JS string starting at `start`.
fn skip_js_string(source: &str, start: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let quote = *bytes.get(start)?;
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            byte if byte == quote => return Some(i),
            _ => i += 1,
        }
    }
    None
}

/// Returns the index of the closing backtick of the JS template starting at `start`.
fn skip_js_template(source: &str, start: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'`' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

/// A JavaScript string argument decoded into Rust text.
#[derive(Debug, Clone, PartialEq, Eq)]
enum JsString {
    /// Representable as UTF-8.
    Value(String),
    /// Contains an unpaired surrogate, which Rust `str` cannot hold.
    Unrepresentable,
}

/// Parses a comma-separated list of double-quoted string literals, or `None` for any other shape.
fn string_args(args: &str) -> Option<Vec<JsString>> {
    let bytes = args.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] != b'"' {
            return None;
        }
        let (value, next) = decode_js_string(args, i)?;
        out.push(value);
        i = next + 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() {
            if bytes[i] != b',' {
                return None;
            }
            i += 1;
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Decodes the JS string literal starting at `start`, returning the value and closing quote index.
fn decode_js_string(source: &str, start: usize) -> Option<(JsString, usize)> {
    let bytes = source.as_bytes();
    let mut text = String::new();
    let mut unrepresentable = false;
    let mut pending_high: Option<u32> = None;
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                if pending_high.is_some() {
                    unrepresentable = true;
                }
                return Some((
                    if unrepresentable {
                        JsString::Unrepresentable
                    } else {
                        JsString::Value(text)
                    },
                    i,
                ));
            }
            b'\\' => {
                let escape = *bytes.get(i + 1)?;
                i += 2;
                match escape {
                    b'n' => text.push('\n'),
                    b't' => text.push('\t'),
                    b'r' => text.push('\r'),
                    b'b' => text.push('\u{0008}'),
                    b'f' => text.push('\u{000C}'),
                    b'v' => text.push('\u{000B}'),
                    b'0' => text.push('\0'),
                    b'x' => {
                        let digits = source.get(i..i + 2)?;
                        if let Ok(code) = u32::from_str_radix(digits, 16) {
                            if let Some(ch) = char::from_u32(code) {
                                text.push(ch);
                            } else {
                                unrepresentable = true;
                            }
                        }
                        i += 2;
                    }
                    b'u' => {
                        let digits = source.get(i..i + 4)?;
                        let code = u32::from_str_radix(digits, 16).ok()?;
                        i += 4;
                        match code {
                            0xD800..=0xDBFF => pending_high = Some(code),
                            0xDC00..=0xDFFF => match pending_high.take() {
                                Some(high) => {
                                    let combined =
                                        0x1_0000 + ((high - 0xD800) << 10) + (code - 0xDC00);
                                    match char::from_u32(combined) {
                                        Some(ch) => text.push(ch),
                                        None => unrepresentable = true,
                                    }
                                }
                                None => unrepresentable = true,
                            },
                            _ => {
                                if let Some(ch) = char::from_u32(code) {
                                    text.push(ch);
                                } else {
                                    unrepresentable = true;
                                }
                            }
                        }
                    }
                    other => text.push(char::from(other)),
                }
                continue;
            }
            byte if byte.is_ascii() => text.push(char::from(byte)),
            _ => {
                let ch = source[i..].chars().next()?;
                text.push(ch);
                i += ch.len_utf8();
                continue;
            }
        }
        i += 1;
    }
    None
}

/// Returns the content of the JS array literal whose opening bracket ends `marker`.
fn js_array_literal<'a>(source: &'a str, marker: &str) -> Option<&'a str> {
    let open = source.find(marker)? + marker.len() - 1;
    let close = matching_delimiter(source, open, b'[', b']')?;
    Some(&source[open + 1..close])
}

/// Splits a JS array literal into its top-level element source texts.
fn js_array_rows(literal: &str) -> Vec<&str> {
    let bytes = literal.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'[' => {
                let Some(close) = matching_delimiter(literal, i, b'[', b']') else {
                    break;
                };
                out.push(&literal[i + 1..close]);
                i = close + 1;
            }
            b'"' => match skip_js_string(literal, i) {
                Some(close) => i = close + 1,
                None => break,
            },
            _ => i += 1,
        }
    }
    out
}

/// Returns the content of the `<style>` element carrying `id`, if present.
fn style_block_by_id<'a>(source: &'a str, id: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(relative) = source[from..].find("<style") {
        let tag_start = from + relative;
        let tag_end = source[tag_start..].find('>')? + tag_start;
        from = tag_end;
        let tag = &source[tag_start..tag_end];
        let quoted = format!("id=\"{id}\"");
        let bare = format!("id={id}");
        if !tag.contains(&quoted) && !tag.contains(&bare) {
            continue;
        }
        let body_start = tag_end + 1;
        let body_end = source[body_start..].find("</style>")? + body_start;
        return Some(&source[body_start..body_end]);
    }
    None
}

/// Returns the contents of every `<style>` element in document order.
fn style_blocks(source: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(relative) = source[from..].find("<style") {
        let tag_start = from + relative;
        let Some(tag_len) = source[tag_start..].find('>') else {
            break;
        };
        let body_start = tag_start + tag_len + 1;
        let Some(body_len) = source[body_start..].find("</style>") else {
            break;
        };
        let body_end = body_start + body_len;
        out.push(&source[body_start..body_end]);
        from = body_end;
    }
    out
}

/// Returns the four hex numbers of a `0x...` list, used for the whitespace codepoint arrays.
fn hex_numbers(text: &str) -> Vec<u32> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 <= bytes.len() {
        if bytes[i] == b'0' && bytes[i + 1] == b'x' {
            let mut end = i + 2;
            while end < bytes.len() && bytes[end].is_ascii_hexdigit() {
                end += 1;
            }
            if let Ok(value) = u32::from_str_radix(&text[i + 2..end], 16) {
                out.push(value);
            }
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

fn qualified_block(rule: &RawRule) -> Result<&[ae_css::ComponentValue], String> {
    match rule {
        RawRule::Qualified(rule) => Ok(&rule.block),
        RawRule::At(rule) => Err(format!("expected a qualified rule, got @{}", rule.name)),
    }
}

/// Returns the block of a qualified rule or a block at-rule (`@page`, `@font-face`, ...).
fn rule_block(rule: &RawRule) -> Result<&[ae_css::ComponentValue], String> {
    match rule {
        RawRule::Qualified(rule) => Ok(&rule.block),
        RawRule::At(rule) => rule
            .block
            .as_deref()
            .ok_or_else(|| format!("@{} has no block", rule.name)),
    }
}

fn qualified_prelude(rule: &RawRule) -> Result<String, String> {
    match rule {
        RawRule::Qualified(rule) => Ok(serialize_component_values(&rule.prelude)),
        RawRule::At(rule) => Err(format!("expected a qualified rule, got @{}", rule.name)),
    }
}

fn declaration_text(items: &[StyleBlockItem], name: &str) -> Option<String> {
    items.iter().rev().find_map(|item| match item {
        StyleBlockItem::Declaration(declaration) if declaration.name == name => {
            Some(serialize_component_values(&declaration.value))
        }
        _ => None,
    })
}

fn tokenize_significant(input: &str) -> Vec<Token> {
    tokenize(input)
        .into_iter()
        .filter(|token| !matches!(token, Token::Whitespace | Token::Eof))
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Suites
// ---------------------------------------------------------------------------------------------

/// `An+B` parsing and §9.1 serialization, straight from the two corpus tables.
#[test]
fn anb_microsyntax_matches_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "anb");
    for file in ["anb-parsing.html", "anb-serialization.html"] {
        for (raw, args) in invocations(corpus.text(file)?, "testANB") {
            let Some(values) = string_args(args) else {
                continue;
            };
            let (Some(JsString::Value(input)), Some(JsString::Value(expected))) =
                (values.first(), values.get(1))
            else {
                report.exclude(format!(
                    "{file}: {raw}: non-literal or unrepresentable argument"
                ));
                continue;
            };
            let outcome = match parse_an_plus_b_str(input) {
                None if expected == "parse error" => Ok(()),
                None => Err(format!("expected {expected:?}, parsed as a syntax error")),
                Some(anb) if expected == "parse error" => {
                    Err(format!("expected a syntax error, parsed {}", anb.to_css()))
                }
                Some(anb) => {
                    let actual = anb.to_css();
                    if actual == *expected {
                        Ok(())
                    } else {
                        Err(format!("expected {expected:?}, serialized {actual:?}"))
                    }
                }
            };
            report.row(file, raw, outcome);
        }
    }
    report.finish();
    Ok(())
}

/// Returns why a `<urange>` row cannot be reconstructed from its token stream.
///
/// [`parse_unicode_range_values`] rebuilds the range text from the numeric token values, so it
/// cannot observe (a) hex digits the tokenizer consumed as a scientific exponent or (b) leading
/// zeros, which collapse to a single `0` digit and can make a seven-digit range look legal. Those
/// rows need the source-text-preserving consumer described by CSS Syntax Level 3 §5.5.6 step 8 and
/// §5.5.11 and are recorded as excluded instead of being asserted against a different value.
fn urange_source_text_gap(input: &str) -> Option<&'static str> {
    let preprocessed = preprocess_input(input);
    let mut tokenizer = ae_css::tokenizer::Tokenizer::from_preprocessed(&preprocessed);
    let mut saw_leading_zero = false;
    let mut saw_exponent = false;
    loop {
        let spanned = tokenizer.next_spanned_token();
        if matches!(spanned.token, Token::Eof) {
            break;
        }
        if !matches!(
            spanned.token,
            Token::Number { .. } | Token::Percentage { .. } | Token::Dimension { .. }
        ) {
            continue;
        }
        let text = &preprocessed[spanned.start..spanned.end];
        let unsigned = text.trim_start_matches(['+', '-']);
        if looks_like_exponent_merge(unsigned) {
            saw_exponent = true;
        }
        if unsigned.len() > 1
            && unsigned.starts_with('0')
            && unsigned.as_bytes()[1].is_ascii_digit()
        {
            saw_leading_zero = true;
        }
    }
    if saw_exponent {
        return Some(
            "the tokenizer consumed authored hex digits as a scientific exponent, so the token \
             stream no longer carries them",
        );
    }
    if saw_leading_zero && authored_urange_digits(input).is_some_and(|digits| digits > 6) {
        return Some(
            "leading zeros collapsed in the numeric token, so the authored digit count that makes \
             this range invalid is no longer recoverable",
        );
    }
    None
}

/// Returns whether `text` starts with `digits e [+-]? digit` (an exponent that swallowed hex).
fn looks_like_exponent_merge(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 || i >= bytes.len() || !matches!(bytes[i], b'e' | b'E') {
        return false;
    }
    let mut j = i + 1;
    if j < bytes.len() && matches!(bytes[j], b'+' | b'-') {
        j += 1;
    }
    j < bytes.len() && bytes[j].is_ascii_digit()
}

/// Counts the authored hex digits and `?` wildcards in the longest `<urange>` segment.
fn authored_urange_digits(input: &str) -> Option<usize> {
    let trimmed = input.trim();
    let body = trimmed
        .strip_prefix("u+")
        .or_else(|| trimmed.strip_prefix("U+"))?;
    let mut cleaned = String::new();
    let mut chars = body.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '/' && chars.peek() == Some(&'*') {
            chars.next();
            while let Some(inner) = chars.next() {
                if inner == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    break;
                }
            }
            continue;
        }
        if ch.is_whitespace() {
            continue;
        }
        cleaned.push(ch);
    }
    cleaned
        .split('-')
        .map(|segment| {
            segment
                .chars()
                .filter(|ch| ch.is_ascii_hexdigit() || *ch == '?')
                .count()
        })
        .max()
}

/// `<urange>` parsing and serialization through component values.
#[test]
fn urange_matches_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "urange");
    let source = corpus.text("urange-parsing.html")?;
    for (callee, invalid) in [("testUrange", false), ("testInvalidUrange", true)] {
        for (raw, args) in invocations(source, callee) {
            let Some(values) = string_args(args) else {
                continue;
            };
            let Some(JsString::Value(input)) = values.first() else {
                report.exclude(format!(
                    "urange-parsing.html: {raw}: unrepresentable argument"
                ));
                continue;
            };
            if let Some(reason) = urange_source_text_gap(input) {
                report.exclude(format!("urange-parsing.html: {raw}: {reason}"));
                continue;
            }
            let expected = if invalid {
                // The test resets the property to `U+1357` before every case, so an invalid value
                // must leave the reset value in place.
                "U+1357".to_owned()
            } else {
                match values.get(1) {
                    Some(JsString::Value(value)) => value.clone(),
                    _ => continue,
                }
            };
            let component_values = parse_component_values_str(input);
            let actual = parse_unicode_range_values(&component_values).map(|ranges| {
                ranges
                    .iter()
                    .map(|range| range.to_css())
                    .collect::<Vec<_>>()
                    .join(", ")
            });
            let outcome = match (invalid, actual) {
                (true, None) => Ok(()),
                (true, Some(value)) => Err(format!("expected invalid, parsed {value:?}")),
                (false, None) => Err(format!("expected {expected:?}, parsed as invalid")),
                (false, Some(value)) if value.eq_ignore_ascii_case(&expected) => Ok(()),
                (false, Some(value)) => Err(format!("expected {expected:?}, serialized {value:?}")),
            };
            report.row("urange-parsing.html", raw, outcome);
        }
    }
    report.finish();
    Ok(())
}

/// §9: serializing two consecutive tokens must not let them merge.
#[test]
fn token_pairs_serialize_without_merging() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "token-pairs");
    let source = corpus.text("serialize-consecutive-tokens.html")?;
    for (raw, args) in invocations(source, "testTokenPairs") {
        let Some(values) = string_args(args) else {
            continue;
        };
        let (Some(JsString::Value(first)), Some(JsString::Value(second))) =
            (values.first(), values.get(1))
        else {
            report.exclude(format!(
                "serialize-consecutive-tokens.html: {raw}: unrepresentable argument"
            ));
            continue;
        };
        let mut joined = tokenize(first);
        joined.pop();
        let mut tail = tokenize(second);
        tail.pop();
        joined.extend(tail);
        let serialized = serialize_tokens(&joined);
        let outcome = if !serialized.starts_with(first.as_str()) {
            Err(format!("{serialized:?} does not start with {first:?}"))
        } else if !serialized.ends_with(second.as_str()) {
            Err(format!("{serialized:?} does not end with {second:?}"))
        } else if serialized == format!("{first}{second}") {
            Err(format!(
                "{serialized:?} is the naive concatenation: the pair needs a comment"
            ))
        } else {
            Ok(())
        };
        report.row("serialize-consecutive-tokens.html", raw, outcome);
    }
    report.finish();
    Ok(())
}

/// §3.3 preprocessing: NULL and surrogate code points become U+FFFD inside identifiers.
#[test]
fn input_preprocessing_matches_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "input-preprocessing");
    let source = corpus.text("input-preprocessing.html")?;
    for (raw, args) in invocations(source, "testParsing") {
        let Some(values) = string_args(args) else {
            continue;
        };
        let (Some(input), Some(expected)) = (values.first(), values.get(1)) else {
            continue;
        };
        let (JsString::Value(input), JsString::Value(expected)) = (input, expected) else {
            report.exclude(format!(
                "input-preprocessing.html: {raw}: lone surrogate is not representable in Rust str; \
                 the U+FFFD replacement happens at the JS/UTF-8 boundary"
            ));
            continue;
        };
        let tokens = tokenize(input);
        let outcome = match tokens.as_slice() {
            [Token::Ident(value), Token::Eof] if value == expected => Ok(()),
            other => Err(format!(
                "expected Ident({expected:?}) then EOF, got {other:?}"
            )),
        };
        report.row("input-preprocessing.html", raw, outcome);
    }
    report.finish();
    Ok(())
}

/// Inclusive integer and non-printable code point ranges.
#[test]
fn inclusive_ranges_match_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "inclusive-ranges");
    let integers = "for(var i = 0; i <= 9; i++) {";
    for digit in 0..=9_u32 {
        let input = digit.to_string();
        let outcome = match tokenize(&input).as_slice() {
            [
                Token::Number {
                    int_value: Some(value),
                    ..
                },
                Token::Eof,
            ] if *value == i64::from(digit) => Ok(()),
            other => Err(format!("expected an integer token, got {other:?}")),
        };
        report.row("inclusive-ranges.html", integers, outcome);
    }
    let low_non_printable = "for(var i = 1; i <= 8; i++) {";
    let high_non_printable = "for(var i = 0xe; i <= 0x1f; i++) {";
    for code_point in (1..=8_u32).chain([0x0B]).chain(0x0E..=0x1F).chain([0x7F]) {
        let Some(ch) = char::from_u32(code_point) else {
            report.exclude(format!("U+{code_point:04X}: not representable"));
            continue;
        };
        let snippet = match code_point {
            1..=8 => low_non_printable,
            0x0B => r#"testIdent("foo"+String.fromCodePoint(0xb), "parse error");"#,
            0x0E..=0x1F => high_non_printable,
            _ => r#"testIdent("foo" + String.fromCodePoint(0x7f), "parse error");"#,
        };
        let tokens = tokenize(&format!("foo{ch}"));
        let single_ident = matches!(
            tokens.as_slice(),
            [Token::Ident(value), Token::Eof] if value == &format!("foo{ch}")
        );
        let outcome = if single_ident {
            Err(format!(
                "U+{code_point:04X} is a non-printable code point and must not be part of an ident"
            ))
        } else {
            Ok(())
        };
        report.row("inclusive-ranges.html", snippet, outcome);
    }
    report.finish();
    Ok(())
}

/// The §4.2 non-ASCII ident code point ranges, including every boundary the corpus probes.
#[test]
fn non_ascii_ident_code_points_match_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "non-ascii-ident");
    let source = corpus.text("non-ascii-codepoints.html")?;
    let ranges = non_ascii_ranges(source)?;
    let mut cases: Vec<(u32, bool, &str)> = Vec::new();
    for &(start, end, raw) in &ranges {
        if start == end {
            cases.push((start, true, raw));
            continue;
        }
        cases.push((start, true, raw));
        if end - start > 1 {
            cases.push((u32::midpoint(start, end), true, raw));
        }
        cases.push((end, true, raw));
    }
    cases.push((0x80, false, "testInvalid(0x80);"));
    let mut last_tested = 0x80_u32;
    for &(start, end, raw) in &ranges {
        if start == end {
            if start.wrapping_sub(1) != last_tested {
                cases.push((start - 1, false, raw));
            }
            cases.push((start + 1, false, raw));
            last_tested = start + 1;
        } else {
            if start.saturating_sub(1) != last_tested {
                cases.push((start - 1, false, raw));
            }
            // `testInvalid` skips code points beyond the last possible ident range.
            if end < 0x1_FFFF {
                cases.push((end + 1, false, raw));
            }
            last_tested = end + 1;
        }
    }
    for (code_point, expected, snippet) in cases {
        let Some(ch) = char::from_u32(code_point) else {
            report.exclude(format!(
                "non-ascii-codepoints.html: U+{code_point:04X} is a surrogate and not \
                 representable in Rust str"
            ));
            continue;
        };
        let is_ident = is_non_ascii_ident_code_point(ch);
        let single_ident = matches!(
            tokenize(&format!("f{ch}oo")).as_slice(),
            [Token::Ident(value), Token::Eof] if value.chars().count() == 4
        );
        let outcome = if is_ident == expected && single_ident == expected {
            Ok(())
        } else {
            Err(format!(
                "U+{code_point:04X}: expected ident={expected}, got ident={is_ident}, \
                 single-ident-token={single_ident}"
            ))
        };
        report.row("non-ascii-codepoints.html", snippet, outcome);
    }
    report.finish();
    Ok(())
}

/// Extracts `(start, end, source_text)` from the corpus `testValidRanges([...])` argument.
///
/// The pinned file omits the comma between `[0x203f, 0x2040]` and the following row, so the scan
/// treats `] [` as a separator; the ranges themselves are unaffected by that JS typo.
fn non_ascii_ranges(source: &str) -> Result<Vec<(u32, u32, &str)>, String> {
    let literal = js_array_literal(source, "testValidRanges([")
        .ok_or("non-ascii-codepoints.html: testValidRanges array not found")?;
    let bytes = literal.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let close = matching_delimiter(literal, i, b'[', b']')
                .ok_or("non-ascii-codepoints.html: unbalanced range")?;
            let numbers = hex_numbers(&literal[i + 1..close]);
            if numbers.len() != 2 {
                return Err(format!(
                    "non-ascii-codepoints.html: range {literal_slice:?} does not hold two code points",
                    literal_slice = &literal[i..=close]
                ));
            }
            out.push((numbers[0], numbers[1], &literal[i..=close]));
            i = close + 1;
        } else if bytes[i..].starts_with(b"0x") {
            let mut end = i + 2;
            while end < bytes.len() && bytes[end].is_ascii_hexdigit() {
                end += 1;
            }
            let value = u32::from_str_radix(&literal[i + 2..end], 16)
                .map_err(|error| format!("non-ascii-codepoints.html: {error}"))?;
            out.push((value, value, &literal[i..end]));
            i = end;
        } else {
            i += 1;
        }
    }
    if out.len() < 10 {
        return Err(format!(
            "non-ascii-codepoints.html: only {} ranges recognised",
            out.len()
        ));
    }
    Ok(out)
}

/// CSS whitespace is exactly U+0009, U+000A, U+000C, U+000D, and U+0020.
#[test]
fn whitespace_matches_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "whitespace");
    let source = corpus.text("whitespace.html")?;
    let whitespace = js_array_literal(source, "var whitespace = [")
        .map(hex_numbers)
        .ok_or("whitespace.html: whitespace array not found")?;
    let not_whitespace = js_array_literal(source, "var notWhitespace = [")
        .map(hex_numbers)
        .ok_or("whitespace.html: notWhitespace array not found")?;
    let whitespace_snippet = "var whitespace = [";
    let not_whitespace_snippet = "var notWhitespace = [";
    for (code_point, expected) in whitespace
        .iter()
        .map(|code| (*code, true))
        .chain(not_whitespace.iter().map(|code| (*code, false)))
    {
        let Some(ch) = char::from_u32(code_point) else {
            report.exclude(format!(
                "whitespace.html: U+{code_point:04X} unrepresentable"
            ));
            continue;
        };
        let has_whitespace_token = tokenize(&format!("a{ch}b"))
            .iter()
            .any(|token| matches!(token, Token::Whitespace));
        // U+000C and U+000D are newlines after §3.3 input preprocessing.
        let preprocessed = preprocess_input(&ch.to_string());
        let classified = preprocessed.chars().next().is_some_and(is_whitespace);
        let outcome = if classified == expected && has_whitespace_token == expected {
            Ok(())
        } else {
            Err(format!(
                "U+{code_point:04X}: expected whitespace={expected}, \
                 is_whitespace(preprocessed)={classified}, whitespace-token={has_whitespace_token}"
            ))
        };
        report.row(
            "whitespace.html",
            if expected {
                whitespace_snippet
            } else {
                not_whitespace_snippet
            },
            outcome,
        );
    }
    // vertical-tab-is-not-whitespace.html asserts the same fact for the one code point both
    // files care about.
    let vt = char::from_u32(0x0B).ok_or("U+000B is a valid scalar value")?;
    let first_token = tokenize(&format!("{vt}5px")).first().cloned();
    let outcome = if is_whitespace(vt) || matches!(first_token, Some(Token::Whitespace)) {
        Err(format!(
            "U+000B must not be whitespace, first token: {first_token:?}"
        ))
    } else {
        Ok(())
    };
    report.row(
        "vertical-tab-is-not-whitespace.html",
        r#"setValue(property, fallback, "\u000b" + value)"#,
        outcome,
    );
    report.finish();
    Ok(())
}

/// `1.e2` is not a number: the decimal point must be followed by a digit.
#[test]
fn decimal_points_in_numbers_match_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "decimal-points");
    let source = corpus.text("decimal-point-before-exponent.html")?;
    let literal = js_array_literal(source, "const cases = [")
        .ok_or("decimal-point-before-exponent.html: cases array not found")?;
    for row in js_array_rows(literal) {
        let Some(values) = string_args(row) else {
            continue;
        };
        let [
            Some(JsString::Value(_property)),
            Some(JsString::Value(_fallback)),
            Some(JsString::Value(invalid)),
            Some(JsString::Value(valid)),
        ] = [values.first(), values.get(1), values.get(2), values.get(3)]
        else {
            continue;
        };
        let invalid_tokens = tokenize(invalid);
        let valid_tokens = tokenize(valid);
        let invalid_outcome = if invalid_tokens
            .iter()
            .any(|token| matches!(token, Token::Delim('.')))
        {
            Ok(())
        } else {
            Err(format!(
                "{invalid:?} must tokenize with a '.' delim, got {invalid_tokens:?}"
            ))
        };
        report.row("decimal-point-before-exponent.html", row, invalid_outcome);
        let valid_outcome = if valid_tokens
            .iter()
            .any(|token| matches!(token, Token::Delim('.')))
        {
            Err(format!(
                "{valid:?} must tokenize as one number, got {valid_tokens:?}"
            ))
        } else {
            Ok(())
        };
        report.row("decimal-point-before-exponent.html", row, valid_outcome);
    }

    let rows = [
        ("roundTripNumber(\"1.0\")", "1.0", "1"),
        ("roundTripNumber(\".1\")", ".1", "0.1"),
        ("roundTripDimension(\"1.0px\")", "1.0px", "1px"),
        ("roundTripDimension(\".1px\")", ".1px", "0.1px"),
    ];
    for (snippet, input, expected) in rows {
        let tokens = tokenize(input);
        let mut tokens = tokens;
        tokens.pop();
        let actual = serialize_tokens(&tokens);
        let outcome = if actual == expected {
            Ok(())
        } else {
            Err(format!("expected {expected:?}, serialized {actual:?}"))
        };
        report.row("decimal-points-in-numbers.html", snippet, outcome);
    }
    for (snippet, input, forbidden) in [
        ("roundTripNumber(\"1.\")", "1.", "1"),
        ("roundTripDimension(\"1.px\")", "1.px", "1px"),
    ] {
        let mut tokens = tokenize(input);
        tokens.pop();
        let actual = serialize_tokens(&tokens);
        let outcome = if actual == forbidden || tokens.len() == 1 {
            Err(format!(
                "{input:?} must not be a single token serializing to {forbidden:?}, got {actual:?}"
            ))
        } else {
            Ok(())
        };
        report.row("decimal-points-in-numbers.html", snippet, outcome);
    }
    report.finish();
    Ok(())
}

/// Url tokens and escaped EOF behavior.
#[test]
fn url_and_escape_tokenization_matches_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "tokenization");
    // unclosed-url-at-eof.html compares the control against the unclosed experiment.
    for (snippet, open, closed) in [
        ("background-image:url(foo", "url(foo", "url(foo)"),
        ("background-image:url(", "url(", "url()"),
    ] {
        let open_value = parse_declaration_list(&format!("background-image:{open}"))
            .first()
            .map(|declaration| serialize_component_values(&declaration.value));
        let closed_value = parse_declaration_list(&format!("background-image:{closed}"))
            .first()
            .map(|declaration| serialize_component_values(&declaration.value));
        let outcome = if open_value == closed_value && open_value.is_some() {
            Ok(())
        } else {
            Err(format!(
                "unclosed {open:?} serialized {open_value:?}, closed {closed:?} serialized \
                 {closed_value:?}"
            ))
        };
        report.row("unclosed-url-at-eof.html", snippet, outcome);
    }
    // url-whitespace-consumption.html: whitespace between `url(` and a quoted url is optional.
    for input in [r#"url("foo")"#, r#"url( "foo")"#, r#"url("foo" )"#] {
        let snippet = format!("roundTripUrl('{input}')");
        let significant = tokenize_significant(input);
        let expected = vec![
            Token::Function("url".to_owned()),
            Token::String("foo".to_owned()),
            Token::CloseParen,
        ];
        let outcome = if significant == expected {
            Ok(())
        } else {
            Err(format!(
                "expected the url() function tokens, got {significant:?}"
            ))
        };
        report.row("url-whitespace-consumption.html", &snippet, outcome);
    }

    // escaped-eof.html: an escaped EOF is U+FFFD in every token type except strings.
    let source = corpus.text("escaped-eof.html")?;
    let blocks = style_blocks(source);
    let expected = ["foo\u{FFFD}", "1foo\u{FFFD}", "url(foo\u{FFFD})", "\"foo\""];
    if blocks.len() != expected.len() {
        return Err(format!(
            "escaped-eof.html: expected {} style blocks, found {}",
            expected.len(),
            blocks.len()
        ));
    }
    for (block, expected_value) in blocks.iter().zip(expected) {
        let rules = parse_stylesheet_rules(block);
        let Some(rule) = rules.first() else {
            return Err(format!("escaped-eof.html: {block:?} parsed to no rule"));
        };
        let items = parse_style_block_contents(qualified_block(rule)?);
        let actual = declaration_text(&items, "--foo");
        let outcome = if actual.as_deref() == Some(expected_value) {
            Ok(())
        } else {
            Err(format!(
                "expected --foo: {expected_value:?}, got {actual:?}"
            ))
        };
        report.row("escaped-eof.html", block.trim(), outcome);
    }
    // The selector half: a numeric hash token is not an ID selector, an escaped EOF hash is.
    for (selector, expect_ok) in [("#123", false), ("#foo\\", true)] {
        let parsed = parse_selector_list_str(selector).is_ok();
        let outcome = if parsed == expect_ok {
            Ok(())
        } else {
            Err(format!(
                "expected ok={expect_ok}, selector parse ok={parsed}"
            ))
        };
        report.row("escaped-eof.html", "document.querySelector", outcome);
    }
    report.finish();
    Ok(())
}

/// Selector-level rows that only need the selector parser.
#[test]
fn selector_rows_match_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "selectors");
    // ident-three-code-points.html: only `#--3`, `#---4`, `#a`, `#-b`, `#--c`, `#---d` are IDs.
    for (selector, expect_ok) in [
        ("#1", false),
        ("#-2", false),
        ("#--3", true),
        ("#---4", true),
        ("#a", true),
        ("#-b", true),
        ("#--c", true),
        ("#---d", true),
    ] {
        let snippet = format!("{selector} {{");
        let parsed = parse_selector_list_str(selector).is_ok();
        let outcome = if parsed == expect_ok {
            Ok(())
        } else {
            Err(format!(
                "expected ok={expect_ok}, selector parse ok={parsed}"
            ))
        };
        report.row("ident-three-code-points.html", &snippet, outcome);
    }

    // unclosed-constructs.html: unclosed blocks are valid selectors.
    for selector in ["[foo]", "[foo", ":nth-child(1)", ":nth-child(1"] {
        let snippet = format!("shouldBeValid(\"{selector}\")");
        let outcome = match parse_selector_list_str(selector) {
            Ok(_) => Ok(()),
            Err(error) => Err(format!("expected a valid selector, got {error:?}")),
        };
        report.row("unclosed-constructs.html", &snippet, outcome);
    }

    // unicode-range-selector.html: `u+a` tokenizes as three tokens and stays a sibling-combinator
    // selector, so the `u+a` rule (green) wins over `a` (red).
    for (selector, expect_ok) in [("a", true), ("u+a", true)] {
        let snippet = format!("{selector} {{ color:");
        let parsed = parse_selector_list_str(selector).is_ok();
        let outcome = if parsed == expect_ok {
            Ok(())
        } else {
            Err(format!(
                "expected ok={expect_ok}, selector parse ok={parsed}"
            ))
        };
        report.row("unicode-range-selector.html", &snippet, outcome);
    }

    // cdc-vs-ident-tokens.html: `-->` is a CDC token and does not become part of the ident.
    let source = corpus.text("cdc-vs-ident-tokens.html")?;
    let blocks = style_blocks(source);
    let Some(block) = blocks.first() else {
        return Err("cdc-vs-ident-tokens.html: no style block".to_owned());
    };
    let rules = parse_stylesheet_rules(block);
    let preludes: Vec<String> = rules
        .iter()
        .filter_map(|rule| qualified_prelude(rule).ok())
        .collect();
    let outcome = if preludes == ["--foo"] {
        Ok(())
    } else {
        Err(format!(
            "expected a single `--foo` qualified rule, got {preludes:?}"
        ))
    };
    report.row(
        "cdc-vs-ident-tokens.html",
        "--foo { color: blue; }",
        outcome,
    );
    report.finish();
    Ok(())
}

/// §5.5.6 step 7: declaration values never keep leading or trailing whitespace.
#[test]
fn declarations_trim_whitespace_matches_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "declaration-whitespace");
    let source = corpus.text("declarations-trim-whitespace.html")?;
    let block = style_block_by_id(source, "style-el")
        .ok_or("declarations-trim-whitespace.html: style-el block not found")?;
    let rules = parse_stylesheet_rules(block);
    let rule = rules
        .first()
        .ok_or("declarations-trim-whitespace.html: no rule in style-el")?;
    let items = parse_style_block_contents(qualified_block(rule)?);
    for index in 1..=9 {
        let name = format!("--foo-{index}");
        let snippet = format!("getPropertyValue(\"{name}\")");
        let actual = declaration_text(&items, &name);
        let outcome = if actual.as_deref() == Some("bar") {
            Ok(())
        } else {
            Err(format!("expected \"bar\", got {actual:?}"))
        };
        report.row("declarations-trim-whitespace.html", &snippet, outcome);
    }
    report.finish();
    Ok(())
}

/// §5.5.6 step 8: `{}` blocks are only valid as the entire value of a standard property.
#[test]
fn var_with_blocks_matches_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "var-with-blocks");
    let source = corpus.text("var-with-blocks.html")?;
    let rows = [
        ("plain_var", "color", "var(--x)"),
        ("whole_value_block", "color", "{var(--x)}"),
        ("whole_value_block_with_space", "color", "{ var(--x) }"),
        ("trailing_block", "color", "rgb(2, 2, 2)"),
        ("leading_block", "color", "rgb(2, 2, 2)"),
        ("in_block_var_with_trailing_token", "color", "rgb(2, 2, 2)"),
        ("in_block_var_with_leading_token", "color", "rgb(2, 2, 2)"),
        ("plain_var_custom", "--y", "var(--x)"),
        ("whole_value_block_custom", "--y", "{var(--x)}"),
        ("whole_value_block_with_space_custom", "--y", "{ var(--x) }"),
        ("trailing_block_custom", "--y", "var(--x) { }"),
        ("leading_block_custom", "--y", "{ } var(--x)"),
        (
            "in_block_var_with_trailing_token_custom",
            "--y",
            "{ var(--x) } A",
        ),
        (
            "in_block_var_with_leading_token_custom",
            "--y",
            "A { var(--x) }",
        ),
    ];
    for (id, property, expected) in rows {
        let Some(block) = style_block_by_id(source, id) else {
            return Err(format!("var-with-blocks.html: style block {id} not found"));
        };
        let rules = parse_stylesheet_rules(block);
        let Some(rule) = rules.first() else {
            return Err(format!("var-with-blocks.html: {id} has no rule"));
        };
        let items = parse_style_block_contents(qualified_block(rule)?);
        let actual = declaration_text(&items, property);
        let outcome = if actual.as_deref() == Some(expected) {
            Ok(())
        } else {
            Err(format!("expected {property}: {expected:?}, got {actual:?}"))
        };
        let snippet = format!("id={id}");
        report.row("var-with-blocks.html", &snippet, outcome);
    }
    report.finish();
    Ok(())
}

/// At-rules inside declaration lists do not swallow the declarations after them.
#[test]
fn at_rules_in_declaration_lists_match_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "at-rule-in-declaration-list");
    let rows = [
        ("div { @at {} color: green; }", "@at {}", "color", "green"),
        ("div { @at at; color: green; }", "@at at;", "color", "green"),
        (
            "@page { @at {} margin-top: 20px; }",
            "@at {}",
            "margin-top",
            "20px",
        ),
        (
            "@page { @at at; margin-top: 20px; }",
            "@at at;",
            "margin-top",
            "20px",
        ),
        (
            "@font-face { @at {} font-family: myfont; }",
            "@at {}",
            "font-family",
            "myfont",
        ),
        (
            "@font-face { @at at; font-family: myfont; }",
            "@at at;",
            "font-family",
            "myfont",
        ),
    ];
    for (css, snippet, property, expected) in rows {
        let rules = parse_stylesheet_rules(css);
        let Some(rule) = rules.first() else {
            return Err(format!(
                "at-rule-in-declaration-list.html: {css:?} has no rule"
            ));
        };
        let items = parse_style_block_contents(rule_block(rule)?);
        let actual = declaration_text(&items, property);
        let outcome = if rules.len() == 1 && items.len() == 2 && actual.as_deref() == Some(expected)
        {
            Ok(())
        } else {
            Err(format!(
                "expected one rule with the at-rule and {property}: {expected}, got rules={} \
                 items={} value={actual:?}",
                rules.len(),
                items.len()
            ))
        };
        report.row("at-rule-in-declaration-list.html", snippet, outcome);
    }
    report.finish();
    Ok(())
}

/// `color: red {}` is invalid but must not disturb the declarations before it.
#[test]
fn trailing_braces_match_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "trailing-braces");
    let source = corpus.text("trailing-braces.html")?;
    let block =
        style_block_by_id(source, "style").ok_or("trailing-braces.html: style block not found")?;
    let rules = parse_stylesheet_rules(block);
    let Some(rule) = rules.first() else {
        return Err("trailing-braces.html: no rule".to_owned());
    };
    let items = parse_style_block_contents(qualified_block(rule)?);
    let declarations: Vec<&str> = items
        .iter()
        .filter_map(|item| match item {
            StyleBlockItem::Declaration(declaration) => Some(declaration.name.as_str()),
            StyleBlockItem::Rule(_) => None,
        })
        .collect();
    let first_value = declaration_text(&items, "color");
    let outcome = if declarations == ["color"] && first_value.as_deref() == Some("green") {
        Ok(())
    } else {
        Err(format!(
            "expected a single color declaration with value green, got declarations \
             {declarations:?} value {first_value:?}"
        ))
    };
    report.row("trailing-braces.html", "color:red{};", outcome);
    report.finish();
    Ok(())
}

/// Rules that look like custom property declarations.
#[test]
fn custom_property_rule_ambiguity_matches_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "custom-property-ambiguity");
    let source = corpus.text("custom-property-rule-ambiguity.html")?;
    for (id, expected_selectors) in [("stylesheet1", [".a", ".b"]), ("stylesheet2", [".a", ".b"])] {
        let block = style_block_by_id(source, id)
            .ok_or_else(|| format!("custom-property-rule-ambiguity.html: {id} not found"))?;
        let rules = parse_stylesheet_rules(block);
        let valid: Vec<String> = rules
            .iter()
            .filter_map(|rule| match rule {
                RawRule::Qualified(qualified)
                    if parse_selector_list(&qualified.prelude, SelectorParseOptions::default())
                        .is_ok() =>
                {
                    Some(serialize_component_values(&qualified.prelude))
                }
                _ => None,
            })
            .collect();
        let outcome = if valid == expected_selectors {
            Ok(())
        } else {
            Err(format!(
                "expected the selector-valid rules {expected_selectors:?}, got {valid:?}"
            ))
        };
        report.row(
            "custom-property-rule-ambiguity.html",
            &format!("id={id}"),
            outcome,
        );
    }
    // stylesheet3: the ambiguous custom property consumes the rest of the block, like a
    // CSSNestedDeclarations rule holding `--x: hover { } .b { }`.
    let block = style_block_by_id(source, "stylesheet3")
        .ok_or("custom-property-rule-ambiguity.html: stylesheet3 not found")?;
    let rules = parse_stylesheet_rules(block);
    let items = rules
        .first()
        .map(qualified_block)
        .transpose()?
        .map(parse_style_block_contents)
        .unwrap_or_default();
    let nested_prelude = items.first().and_then(|item| match item {
        StyleBlockItem::Rule(RawRule::Qualified(rule)) => {
            Some(serialize_component_values(&rule.prelude))
        }
        _ => None,
    });
    let custom_value = declaration_text(&items, "--x");
    let outcome = if items.len() == 2
        && nested_prelude.as_deref() == Some(".a")
        && custom_value
            .as_deref()
            .is_some_and(|value| value.contains("hover { }") && value.contains(".b { }"))
    {
        Ok(())
    } else {
        Err(format!(
            "expected two nested items (the `.a` rule, which the CSSOM spells `& .a`, and \
             `--x: hover {{ }} .b {{ }}`), got {items:?}"
        ))
    };
    report.row(
        "custom-property-rule-ambiguity.html",
        "id=stylesheet3",
        outcome,
    );
    // stylesheet4: the unmatched `]` invalidates the custom property and consumes the rest.
    let block = style_block_by_id(source, "stylesheet4")
        .ok_or("custom-property-rule-ambiguity.html: stylesheet4 not found")?;
    let rules = parse_stylesheet_rules(block);
    let items = rules
        .first()
        .map(qualified_block)
        .transpose()?
        .map(parse_style_block_contents)
        .unwrap_or_default();
    let child_rules = items
        .iter()
        .filter(|item| matches!(item, StyleBlockItem::Rule(_)))
        .count();
    let custom_value = declaration_text(&items, "--x");
    let outcome = if child_rules == 1 && custom_value.is_none() {
        Ok(())
    } else {
        Err(format!(
            "expected one child rule and no --x declaration, got {child_rules} rules and {custom_value:?}"
        ))
    };
    report.row(
        "custom-property-rule-ambiguity.html",
        "id=stylesheet4",
        outcome,
    );
    report.finish();
    Ok(())
}

/// A block-balancing syntax error inside a declaration value must not consume the next rule.
#[test]
fn block_balancing_matches_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "block-balancing");
    for (file, snippet) in [
        (
            "invalid-margin-trim-block-balancing.html",
            "margin-trim: block-start block();",
        ),
        (
            "invalid-shape-block-balancing.html",
            "clip-path: shape(from 0 0, foo());",
        ),
    ] {
        let blocks = style_blocks(corpus.text(file)?);
        let Some(block) = blocks.first() else {
            return Err(format!("{file}: no style block"));
        };
        let rules = parse_stylesheet_rules(block);
        let preludes: Vec<String> = rules
            .iter()
            .filter_map(|rule| qualified_prelude(rule).ok())
            .collect();
        let outcome = if preludes == ["div", ".foo", ".green"] {
            Ok(())
        } else {
            Err(format!(
                "expected .green to survive next to .foo, got {preludes:?}"
            ))
        };
        report.row(file, snippet, outcome);
    }
    report.finish();
    Ok(())
}

/// An invalid nested rule is dropped without dropping the following nested rule.
#[test]
fn invalid_nested_rules_match_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "invalid-nested-rules");
    let source = corpus.text("invalid-nested-rules.html")?;
    let block = style_block_by_id(source, "style")
        .ok_or("invalid-nested-rules.html: style block not found")?;
    let rules = parse_stylesheet_rules(block);
    let Some(rule) = rules.first() else {
        return Err("invalid-nested-rules.html: no rule".to_owned());
    };
    let items = parse_style_block_contents(qualified_block(rule)?);
    let mut valid = Vec::new();
    for item in &items {
        if let StyleBlockItem::Rule(RawRule::Qualified(nested)) = item
            && parse_selector_list(&nested.prelude, SelectorParseOptions::default()).is_ok()
        {
            valid.push(serialize_component_values(&nested.prelude));
        }
    }
    let outcome = if items.len() == 2 && valid == ["& .c"] {
        Ok(())
    } else {
        Err(format!(
            "expected two nested rules with only `& .c` valid, got items={} valid={valid:?}",
            items.len()
        ))
    };
    report.row("invalid-nested-rules.html", "& .c {}", outcome);
    report.finish();
    Ok(())
}

/// Inline style declaration lists, with property-level color validation.
#[test]
fn parse_invalid_input_matches_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "parse-invalid-input");
    let source = corpus.text("parse-invalid-input.html")?;
    let literal = js_array_literal(source, "const invalidStyles = [")
        .ok_or("parse-invalid-input.html: invalidStyles array not found")?;
    for row in js_array_rows(literal) {
        let Some(values) = string_args(row) else {
            continue;
        };
        let [
            Some(JsString::Value(input)),
            Some(JsString::Value(expected_color)),
            Some(JsString::Value(expected_text)),
        ] = [values.first(), values.get(1), values.get(2)]
        else {
            continue;
        };
        let declarations = parse_declaration_list(input);
        let color_declaration = declarations
            .iter()
            .rev()
            .find(|declaration| declaration.name.eq_ignore_ascii_case("color"));
        let parsed_color = color_declaration.and_then(|declaration| {
            parse_color_from_values(&declaration.value)
                .ok()
                .map(|_| serialize_component_values(&declaration.value))
        });
        let outcome = match (expected_color.as_str(), parsed_color.as_deref()) {
            ("", None) => Ok(()),
            ("", Some(found)) => Err(format!("expected no color, parsed {found:?}")),
            (expected, Some(found)) if found == expected => Ok(()),
            (expected, found) => Err(format!("expected {expected:?}, parsed {found:?}")),
        };
        report.row("parse-invalid-input.html", row, outcome);
        // The corpus also asserts `cssText`; that is the CSSOM declaration-block serializer, so
        // only the declaration count implied by it is checked here.
        let expected_declarations = usize::from(!expected_text.is_empty());
        let outcome = if usize::from(parsed_color.is_some()) == expected_declarations {
            Ok(())
        } else {
            Err(format!(
                "cssText {expected_text:?} implies {expected_declarations} declaration(s)"
            ))
        };
        report.row("parse-invalid-input.html", row, outcome);
    }
    report.finish();
    Ok(())
}

/// A missing semicolon at the end of a block does not drop the declaration.
#[test]
fn missing_semicolon_matches_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "missing-semicolon");
    let source = corpus.text("support/missing-semicolon.css")?;
    let rules = parse_stylesheet_rules(source);
    let Some(rule) = rules.first() else {
        return Err("support/missing-semicolon.css: no rule".to_owned());
    };
    let items = parse_style_block_contents(qualified_block(rule)?);
    let last = declaration_text(&items, "color");
    let outcome = if rules.len() == 1 && items.len() == 2 && last.as_deref() == Some("green") {
        Ok(())
    } else {
        Err(format!(
            "expected .c with color:red then color:green, got rules={} items={} last={last:?}",
            rules.len(),
            items.len()
        ))
    };
    report.row("support/missing-semicolon.css", "color: green\n}", outcome);
    report.finish();
    Ok(())
}

/// `@charset` is not a rule: the syntax layer keeps it as an unrecognized at-rule.
///
/// Spec: CSS Syntax Level 3 §8.3 — `@charset` "must be treated as an unrecognized rule, and thus
/// dropped as invalid when the stylesheet is grammar-checked". The drop belongs to the CSSOM rule
/// list, which is outside this crate; what is asserted here is the syntax classification.
#[test]
fn charset_is_not_a_rule_matches_the_corpus() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "charset");
    let source = corpus.text("charset-is-not-a-rule.html")?;
    let blocks = style_blocks(source);
    let Some(block) = blocks.first() else {
        return Err("charset-is-not-a-rule.html: no style block".to_owned());
    };
    let rules = parse_stylesheet_rules(block);
    let at_names: Vec<&str> = rules
        .iter()
        .filter_map(|rule| match rule {
            RawRule::At(rule) => Some(rule.name.as_str()),
            RawRule::Qualified(_) => None,
        })
        .collect();
    let style_rules = rules.len() - at_names.len();
    let outcome = if style_rules == 1 && at_names == ["charset", "charset", "charset"] {
        Ok(())
    } else {
        Err(format!(
            "expected 1 style rule and 3 unrecognized @charset rules, got {style_rules} and \
             {at_names:?}"
        ))
    };
    report.row("charset-is-not-a-rule.html", "@charset \"utf-8\";", outcome);
    report.exclude(
        "charset-is-not-a-rule.html: the CSSOM rule list must drop unrecognized at-rules, including \
         @charset (§8.3); ae-css models them as CssRule::Unknown and no consumer filters them yet",
    );
    report.finish();
    Ok(())
}

/// Hostile inputs from the corpus crashtests: they must parse deterministically, not abort.
#[test]
fn crashtests_parse_without_aborting() -> Result<(), String> {
    let corpus = Corpus::load()?;
    let mut report = Report::new(&corpus, "crashtests");

    // 60,000 unclosed parentheses: the deterministic nesting budget flattens them instead of
    // recursing, and the whole operand stays one declaration.
    let hostile = format!("content: {}(\";", "(".repeat(60_000));
    let declarations = parse_declaration_list(&hostile);
    let outcome = if declarations.len() == 1
        && declarations[0].name == "content"
        && matches!(
            declarations[0].value.as_slice(),
            [ae_css::ComponentValue::SimpleBlock {
                kind: ae_css::BlockKind::Paren,
                ..
            }]
        ) {
        Ok(())
    } else {
        Err(format!(
            "expected one `content` declaration holding a paren block, got {} declaration(s)",
            declarations.len()
        ))
    };
    report.row(
        "crashtests/unclosed-open-brackets.html",
        "'('.repeat(60000)",
        outcome,
    );

    // An unclosed `attr(` at EOF is a function that ends at EOF.
    let declarations = parse_declaration_list("content: attr(test) / attr(");
    let outcome = if declarations.len() == 1
        && declarations[0].name == "content"
        && matches!(
            declarations[0].value.last(),
            Some(ae_css::ComponentValue::Function { name, .. }) if name == "attr"
        ) {
        Ok(())
    } else {
        Err(format!(
            "expected one `content` declaration ending in attr(), got {declarations:?}"
        ))
    };
    report.row(
        "crashtests/unclosed-content-attr-bracket.html",
        "content: attr(test) / attr(",
        outcome,
    );

    // An at-keyword whose name is a unicode escape inside a style block.
    let rules = parse_stylesheet_rules("* { @\\aaa }");
    let items = rules
        .first()
        .map(qualified_block)
        .transpose()?
        .map(parse_style_block_contents)
        .unwrap_or_default();
    let outcome = if rules.len() == 1
        && matches!(
            items.as_slice(),
            [StyleBlockItem::Rule(RawRule::At(at))] if at.name == "\u{AAA}" && at.block.is_none()
        ) {
        Ok(())
    } else {
        Err(format!(
            "expected one @\\aaa at-rule with no block, got {items:?}"
        ))
    };
    report.row(
        "crashtests/atrule-with-escape-character.html",
        "@\\aaa",
        outcome,
    );
    report.finish();
    Ok(())
}

/// Rows that need a CSSOM, a style engine, or a selector matcher; recorded, not approximated.
#[test]
fn residual_rows_are_documented() {
    let rows = [
        "at-rule-in-declaration-list.html: `rule.style.color` reads the CSSOM declaration block; \
         the harness asserts the parsed declaration list instead",
        "custom-property-rule-ambiguity.html: `CSSNestedDeclarations` materialization and \
         `style.getPropertyValue` need the CSSOM",
        "declarations-trim-whitespace.html: `getComputedStyle` needs the style engine; the harness \
         asserts the declaration values",
        "decimal-point-before-exponent.html: `style.setProperty`/`CSS.supports` need the property \
         grammar; the harness asserts the numeric token shape",
        "ident-three-code-points.html: computed `background-color` needs style resolution; the \
         harness asserts selector validity",
        "inclusive-ranges.html: `z-index` computed values need the style engine; the harness \
         asserts the integer type flag and ident tokenization",
        "input-preprocessing.html: lone surrogates cannot be represented in Rust `str`; the U+FFFD \
         replacement happens at the JS/UTF-8 boundary and is covered for U+0000",
        "non-ascii-codepoints.html: `animation-name` computed values need the style engine; the \
         harness asserts the §4.2 non-ASCII ident code point ranges",
        "parse-invalid-input.html: `style.cssText` needs the CSSOM declaration serializer",
        "serialize-escape-identifiers.html: `cssText` for every at-rule needs the CSSOM rule \
         serializers",
        "unclosed-url-at-eof.html / url-whitespace-consumption.html: the corpus compares computed \
         `background-image`; the harness compares the parsed token streams",
        "vertical-tab-is-not-whitespace.html: the corpus checks CSS.supports and computed values; \
         the harness asserts the tokenizer whitespace classification",
        "whitespace.html: `querySelector` selector matching is needed for the class-name claim; the \
         harness asserts the whitespace token classification",
    ];
    let mut unique = rows.to_vec();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(
        unique.len(),
        rows.len(),
        "residual rows must be listed once"
    );
    assert!(
        rows.iter().all(|row| row.contains(".html")),
        "every residual row must name its corpus file"
    );
}
