//! Strict pure-Rust RFC 8259 JSON parser and deterministic serializer.
//!
//! Spec: IETF RFC 8259 (The JavaScript Object Notation Data Interchange Format).

use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Write as _;

const MAX_NESTING_DEPTH: usize = 128;

/// Deterministic JSON value tree using [`BTreeMap`] for object member ordering.
///
/// Spec: IETF RFC 8259 §3.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    /// JSON `null`.
    Null,
    /// JSON `true` or `false`.
    Bool(bool),
    /// JSON finite IEEE-754 number.
    Number(f64),
    /// JSON UTF-8 string.
    String(String),
    /// Ordered JSON array.
    Array(Vec<JsonValue>),
    /// Deterministically sorted JSON object.
    Object(BTreeMap<String, JsonValue>),
}

impl JsonValue {
    /// Returns `true` when this value is [`JsonValue::Null`].
    #[must_use]
    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// Extracts a boolean value if this is [`JsonValue::Bool`].
    #[must_use]
    pub const fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(v) => Some(*v),
            _ => None,
        }
    }

    /// Extracts a number value if this is [`JsonValue::Number`].
    #[must_use]
    pub const fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(v) => Some(*v),
            _ => None,
        }
    }

    /// Extracts an exact non-negative integer if this number has no fractional part.
    #[must_use]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    pub fn as_u64(&self) -> Option<u64> {
        let value = self.as_f64()?;
        if !value.is_finite()
            || value < 0.0
            || value.fract() != 0.0
            || value > 9_007_199_254_740_991.0
        {
            return None;
        }
        Some(value as u64)
    }

    /// Extracts a string slice if this is [`JsonValue::String`].
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Extracts a slice of elements if this is [`JsonValue::Array`].
    #[must_use]
    pub fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    /// Extracts the sorted member map if this is [`JsonValue::Object`].
    #[must_use]
    pub const fn as_object(&self) -> Option<&BTreeMap<String, JsonValue>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }

    /// Looks up a member by key when this value is an object.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        self.as_object()?.get(key)
    }
}

/// Strict RFC 8259 JSON parse error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonError {
    /// Zero-based byte offset where parsing failed.
    pub offset: usize,
    /// Human-readable diagnostic description.
    pub message: String,
}

impl JsonError {
    fn new(offset: usize, message: impl Into<String>) -> Self {
        Self {
            offset,
            message: message.into(),
        }
    }
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "JSON parse error at byte {}: {}",
            self.offset, self.message
        )
    }
}

impl std::error::Error for JsonError {}

/// Parses a complete RFC 8259 JSON text into a [`JsonValue`].
///
/// Spec: IETF RFC 8259 §2–§8.
///
/// # Errors
/// Returns [`JsonError`] on any syntax violation, unescaped control character, invalid UTF-16
/// surrogate pair, non-finite number, excessive nesting depth, or trailing non-whitespace bytes.
pub fn parse_json(input: &str) -> Result<JsonValue, JsonError> {
    let mut parser = Parser {
        bytes: input.as_bytes(),
        src: input,
        pos: 0,
        depth: 0,
    };
    parser.skip_ws();
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(JsonError::new(
            parser.pos,
            "unexpected trailing content after JSON value",
        ));
    }
    Ok(value)
}

/// Serializes a [`JsonValue`] to compact deterministic RFC 8259 JSON.
///
/// Spec: IETF RFC 8259 §2–§7.
#[must_use]
pub fn to_json_string(value: &JsonValue) -> String {
    let mut out = String::new();
    write_json(value, &mut out, None, 0);
    out
}

/// Serializes a [`JsonValue`] to pretty-printed (2-space indented) deterministic JSON.
///
/// Spec: IETF RFC 8259 §2–§7.
#[must_use]
pub fn to_json_string_pretty(value: &JsonValue) -> String {
    let mut out = String::new();
    write_json(value, &mut out, Some(2), 0);
    out
}

/// Escapes a string slice into a quoted RFC 8259 JSON string literal.
#[must_use]
pub fn escape_json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    write_escaped_string(value, &mut out);
    out
}

struct Parser<'a> {
    bytes: &'a [u8],
    src: &'a str,
    pos: usize,
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        // Spec: RFC 8259 §2 (ws = *( %x20 / %x09 / %x0A / %x0D ))
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self) -> Result<JsonValue, JsonError> {
        let Some(byte) = self.peek() else {
            return Err(JsonError::new(self.pos, "unexpected end of input"));
        };
        match byte {
            b'n' => self.parse_literal(b"null", JsonValue::Null),
            b't' => self.parse_literal(b"true", JsonValue::Bool(true)),
            b'f' => self.parse_literal(b"false", JsonValue::Bool(false)),
            b'"' => self.parse_string().map(JsonValue::String),
            b'[' => self.parse_array(),
            b'{' => self.parse_object(),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(JsonError::new(
                self.pos,
                format!("unexpected byte 0x{other:02x}"),
            )),
        }
    }

    fn parse_literal(&mut self, literal: &[u8], value: JsonValue) -> Result<JsonValue, JsonError> {
        let end = self.pos.saturating_add(literal.len());
        if self.bytes.get(self.pos..end) == Some(literal) {
            self.pos = end;
            Ok(value)
        } else {
            Err(JsonError::new(self.pos, "invalid JSON literal"))
        }
    }

    fn parse_array(&mut self) -> Result<JsonValue, JsonError> {
        self.enter_container()?;
        self.pos += 1; // '['
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonValue::Array(items));
        }

        loop {
            self.skip_ws();
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => {
                    return Err(JsonError::new(
                        self.pos,
                        "expected ',' or ']' in JSON array",
                    ));
                }
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, JsonError> {
        self.enter_container()?;
        self.pos += 1; // '{'
        self.skip_ws();
        let mut map = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonValue::Object(map));
        }

        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(JsonError::new(
                    self.pos,
                    "expected string key in JSON object",
                ));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(JsonError::new(self.pos, "expected ':' after object key"));
            }
            self.pos += 1;
            self.skip_ws();
            let value = self.parse_value()?;
            map.insert(key, value);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonValue::Object(map));
                }
                _ => {
                    return Err(JsonError::new(
                        self.pos,
                        "expected ',' or '}' in JSON object",
                    ));
                }
            }
        }
    }

    fn enter_container(&mut self) -> Result<(), JsonError> {
        if self.depth >= MAX_NESTING_DEPTH {
            return Err(JsonError::new(
                self.pos,
                "JSON nesting depth exceeded maximum limit",
            ));
        }
        self.depth += 1;
        Ok(())
    }

    fn parse_string(&mut self) -> Result<String, JsonError> {
        // Spec: RFC 8259 §7
        if self.peek() != Some(b'"') {
            return Err(JsonError::new(self.pos, "expected opening '\"'"));
        }
        self.pos += 1;
        let mut out = String::new();
        let mut chunk_start = self.pos;

        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            if byte == b'"' {
                out.push_str(&self.src[chunk_start..self.pos]);
                self.pos += 1;
                return Ok(out);
            }
            if byte < 0x20 {
                return Err(JsonError::new(
                    self.pos,
                    "unescaped control character in JSON string",
                ));
            }
            if byte == b'\\' {
                out.push_str(&self.src[chunk_start..self.pos]);
                self.pos += 1;
                self.parse_escape(&mut out)?;
                chunk_start = self.pos;
                continue;
            }
            self.pos += 1;
        }

        Err(JsonError::new(self.pos, "unterminated JSON string"))
    }

    fn parse_escape(&mut self, out: &mut String) -> Result<(), JsonError> {
        let Some(esc) = self.peek() else {
            return Err(JsonError::new(self.pos, "unterminated escape sequence"));
        };
        self.pos += 1;
        match esc {
            b'"' => out.push('"'),
            b'\\' => out.push('\\'),
            b'/' => out.push('/'),
            b'b' => out.push('\u{0008}'),
            b'f' => out.push('\u{000C}'),
            b'n' => out.push('\n'),
            b'r' => out.push('\r'),
            b't' => out.push('\t'),
            b'u' => {
                let code_unit = self.parse_hex4()?;
                let ch = self.decode_utf16_unit(code_unit)?;
                out.push(ch);
            }
            _ => {
                return Err(JsonError::new(
                    self.pos.saturating_sub(1),
                    "invalid escape character in JSON string",
                ));
            }
        }
        Ok(())
    }

    fn parse_hex4(&mut self) -> Result<u16, JsonError> {
        let start = self.pos;
        let end = start.saturating_add(4);
        let Some(slice) = self.src.get(start..end) else {
            return Err(JsonError::new(start, "truncated \\uXXXX escape"));
        };
        if !slice.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(JsonError::new(start, "invalid hex digit in \\uXXXX escape"));
        }
        self.pos = end;
        u16::from_str_radix(slice, 16)
            .map_err(|_| JsonError::new(start, "invalid \\uXXXX code unit"))
    }

    fn decode_utf16_unit(&mut self, unit: u16) -> Result<char, JsonError> {
        if (0xD800..=0xDBFF).contains(&unit) {
            if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                return Err(JsonError::new(
                    self.pos,
                    "unpaired high UTF-16 surrogate in JSON string",
                ));
            }
            self.pos += 2;
            let trail = self.parse_hex4()?;
            if !(0xDC00..=0xDFFF).contains(&trail) {
                return Err(JsonError::new(
                    self.pos.saturating_sub(4),
                    "expected low UTF-16 surrogate after high surrogate",
                ));
            }
            let scalar = 0x10000 + ((u32::from(unit) - 0xD800) << 10) + (u32::from(trail) - 0xDC00);
            char::from_u32(scalar)
                .ok_or_else(|| JsonError::new(self.pos, "invalid Unicode scalar from surrogates"))
        } else if (0xDC00..=0xDFFF).contains(&unit) {
            Err(JsonError::new(
                self.pos.saturating_sub(4),
                "unpaired low UTF-16 surrogate in JSON string",
            ))
        } else {
            char::from_u32(u32::from(unit))
                .ok_or_else(|| JsonError::new(self.pos, "invalid Unicode scalar"))
        }
    }

    fn parse_number(&mut self) -> Result<JsonValue, JsonError> {
        // Spec: RFC 8259 §6 (number = [ minus ] int [ frac ] [ exp ])
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(JsonError::new(self.pos, "leading zero in JSON number"));
                }
            }
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => {
                return Err(JsonError::new(self.pos, "expected digit in JSON number"));
            }
        }

        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(JsonError::new(
                    self.pos,
                    "expected fractional digit after '.'",
                ));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }

        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(JsonError::new(self.pos, "expected exponent digit"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }

        let raw = &self.src[start..self.pos];
        let parsed = raw
            .parse::<f64>()
            .map_err(|_| JsonError::new(start, "invalid floating-point literal"))?;
        if !parsed.is_finite() {
            return Err(JsonError::new(start, "JSON number overflowed finite range"));
        }
        Ok(JsonValue::Number(parsed))
    }
}

fn write_json(value: &JsonValue, out: &mut String, indent: Option<usize>, depth: usize) {
    match value {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(true) => out.push_str("true"),
        JsonValue::Bool(false) => out.push_str("false"),
        JsonValue::Number(num) => write_json_number(*num, out),
        JsonValue::String(text) => write_escaped_string(text, out),
        JsonValue::Array(items) => write_json_array(items, out, indent, depth),
        JsonValue::Object(map) => write_json_object(map, out, indent, depth),
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
fn write_json_number(num: f64, out: &mut String) {
    if !num.is_finite() {
        out.push_str("null");
        return;
    }
    if num == 0.0 {
        out.push('0');
        return;
    }
    if num.fract() == 0.0 && (-9_007_199_254_740_991.0..=9_007_199_254_740_991.0).contains(&num) {
        let int_val = num as i64;
        let _ = write!(out, "{int_val}");
    } else {
        let _ = write!(out, "{num}");
    }
}

fn write_json_array(items: &[JsonValue], out: &mut String, indent: Option<usize>, depth: usize) {
    if items.is_empty() {
        out.push_str("[]");
        return;
    }
    out.push('[');
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        if let Some(step) = indent {
            out.push('\n');
            push_spaces(out, (depth + 1) * step);
        }
        write_json(item, out, indent, depth + 1);
    }
    if let Some(step) = indent {
        out.push('\n');
        push_spaces(out, depth * step);
    }
    out.push(']');
}

fn write_json_object(
    map: &BTreeMap<String, JsonValue>,
    out: &mut String,
    indent: Option<usize>,
    depth: usize,
) {
    if map.is_empty() {
        out.push_str("{}");
        return;
    }
    out.push('{');
    for (idx, (key, val)) in map.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        if let Some(step) = indent {
            out.push('\n');
            push_spaces(out, (depth + 1) * step);
        }
        write_escaped_string(key, out);
        if indent.is_some() {
            out.push_str(": ");
        } else {
            out.push(':');
        }
        write_json(val, out, indent, depth + 1);
    }
    if let Some(step) = indent {
        out.push('\n');
        push_spaces(out, depth * step);
    }
    out.push('}');
}

fn push_spaces(out: &mut String, count: usize) {
    for _ in 0..count {
        out.push(' ');
    }
}

fn write_escaped_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfc8259_values_and_surrogate_pairs() -> Result<(), JsonError> {
        let src = r#"{"b":[1,-2.5e2,true,false,null],"a":"hi\n\uD83D\uDE00"}"#;
        let parsed = parse_json(src)?;
        assert_eq!(parsed.get("a").and_then(JsonValue::as_str), Some("hi\n😀"));
        // BTreeMap guarantees sorted key output ("a" before "b").
        assert_eq!(
            to_json_string(&parsed),
            r#"{"a":"hi\n😀","b":[1,-250,true,false,null]}"#
        );
        Ok(())
    }

    #[test]
    fn rejects_invalid_rfc8259_inputs() {
        assert!(parse_json("").is_err());
        assert!(parse_json("[1,]").is_err());
        assert!(parse_json("{\"a\":1,}").is_err());
        assert!(parse_json("01").is_err());
        assert!(parse_json("+1").is_err());
        assert!(parse_json("1.").is_err());
        assert!(parse_json("\"\u{0001}\"").is_err());
        assert!(parse_json("\"\\uD800\"").is_err());
        assert!(parse_json("\"\\uDC00\"").is_err());
        assert!(parse_json("true false").is_err());
    }
}
