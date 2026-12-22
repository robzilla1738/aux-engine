#![forbid(unsafe_code)]

//! Minimal strict RFC 8259 JSON parser for verifying smoke-runner reports.

use std::collections::BTreeMap;

const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

pub fn parse(input: &str) -> Result<JsonValue, String> {
    let mut parser = Parser {
        bytes: input.as_bytes(),
        pos: 0,
    };
    parser.skip_ws();
    let value = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(format!("trailing bytes at offset {}", parser.pos));
    }
    Ok(value)
}

pub fn as_object<'a>(
    value: &'a JsonValue,
    context: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, String> {
    match value {
        JsonValue::Object(map) => Ok(map),
        _ => Err(format!("{context}: expected JSON object")),
    }
}

pub fn get_obj<'a>(
    map: &'a BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, String> {
    let value = map
        .get(key)
        .ok_or_else(|| format!("{context}: missing field '{key}'"))?;
    as_object(value, &format!("{context}.{key}"))
}

pub fn get_array<'a>(
    map: &'a BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<&'a [JsonValue], String> {
    let value = map
        .get(key)
        .ok_or_else(|| format!("{context}: missing field '{key}'"))?;
    match value {
        JsonValue::Array(items) => Ok(items),
        _ => Err(format!("{context}.{key}: expected JSON array")),
    }
}

pub fn get_u64(map: &BTreeMap<String, JsonValue>, key: &str, context: &str) -> Result<u64, String> {
    let value = map
        .get(key)
        .ok_or_else(|| format!("{context}: missing field '{key}'"))?;
    let JsonValue::Number(raw) = value else {
        return Err(format!("{context}.{key}: expected non-negative integer"));
    };
    let normalized = raw.strip_suffix(".0").unwrap_or(raw);
    normalized
        .parse::<u64>()
        .map_err(|_| format!("{context}.{key}: expected non-negative integer, got '{raw}'"))
}

pub fn escape_string(value: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if u32::from(ch) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(ch));
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), String> {
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!(
                "expected '{}' at offset {}",
                expected as char, self.pos
            ))
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, String> {
        if depth > MAX_DEPTH {
            return Err("JSON nesting depth exceeded".to_owned());
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(depth + 1),
            Some(b'[') => self.parse_array(depth + 1),
            Some(b'"') => Ok(JsonValue::String(self.parse_string()?)),
            Some(b't') => {
                self.consume_literal(b"true")?;
                Ok(JsonValue::Bool(true))
            }
            Some(b'f') => {
                self.consume_literal(b"false")?;
                Ok(JsonValue::Bool(false))
            }
            Some(b'n') => {
                self.consume_literal(b"null")?;
                Ok(JsonValue::Null)
            }
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(other) => Err(format!(
                "unexpected byte '{}' at offset {}",
                other as char, self.pos
            )),
            None => Err("unexpected end of JSON".to_owned()),
        }
    }

    fn consume_literal(&mut self, literal: &[u8]) -> Result<(), String> {
        let end = self.pos + literal.len();
        if self.bytes.get(self.pos..end) == Some(literal) {
            self.pos = end;
            Ok(())
        } else {
            Err(format!("invalid literal at offset {}", self.pos))
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.expect_byte(b'{')?;
        self.skip_ws();
        let mut map = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect_byte(b':')?;
            let value = self.parse_value(depth)?;
            map.insert(key, value);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(map));
                }
                _ => return Err(format!("expected ',' or '}}' at offset {}", self.pos)),
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.expect_byte(b'[')?;
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            let value = self.parse_value(depth)?;
            items.push(value);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(format!("expected ',' or ']' at offset {}", self.pos)),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect_byte(b'"')?;
        let mut out = String::new();
        while let Some(byte) = self.peek() {
            self.pos += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => out.push(self.parse_escape()?),
                b if b < 0x20 => {
                    return Err(format!("unescaped control byte at offset {}", self.pos - 1));
                }
                b if b < 0x80 => out.push(char::from(b)),
                _ => {
                    let start = self.pos - 1;
                    let slice = self
                        .bytes
                        .get(start..)
                        .ok_or_else(|| "invalid string slice".to_owned())?;
                    let text = std::str::from_utf8(slice)
                        .map_err(|_| format!("invalid UTF-8 at offset {start}"))?;
                    let ch = text
                        .chars()
                        .next()
                        .ok_or_else(|| "unexpected end of UTF-8 string".to_owned())?;
                    out.push(ch);
                    self.pos = start + ch.len_utf8();
                }
            }
        }
        Err("unterminated JSON string".to_owned())
    }

    fn parse_escape(&mut self) -> Result<char, String> {
        let Some(esc) = self.peek() else {
            return Err("unterminated escape sequence".to_owned());
        };
        self.pos += 1;
        match esc {
            b'"' => Ok('"'),
            b'\\' => Ok('\\'),
            b'/' => Ok('/'),
            b'b' => Ok('\u{0008}'),
            b'f' => Ok('\u{000c}'),
            b'n' => Ok('\n'),
            b'r' => Ok('\r'),
            b't' => Ok('\t'),
            b'u' => {
                let code = self.parse_hex4()?;
                if (0xD800..=0xDBFF).contains(&code) {
                    self.expect_byte(b'\\')?;
                    self.expect_byte(b'u')?;
                    let low = self.parse_hex4()?;
                    if !(0xDC00..=0xDFFF).contains(&low) {
                        return Err(format!("invalid low surrogate at offset {}", self.pos));
                    }
                    let scalar =
                        0x10000 + ((u32::from(code) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
                    char::from_u32(scalar)
                        .ok_or_else(|| "invalid surrogate scalar value".to_owned())
                } else if (0xDC00..=0xDFFF).contains(&code) {
                    Err(format!("unexpected low surrogate at offset {}", self.pos))
                } else {
                    char::from_u32(u32::from(code))
                        .ok_or_else(|| "invalid unicode escape".to_owned())
                }
            }
            _ => Err(format!("invalid escape '\\{}'", esc as char)),
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let end = self.pos + 4;
        let digits = self
            .bytes
            .get(self.pos..end)
            .ok_or_else(|| "short \\u escape".to_owned())?;
        let text = std::str::from_utf8(digits).map_err(|_| "invalid \\u escape".to_owned())?;
        self.pos = end;
        u16::from_str_radix(text, 16).map_err(|_| format!("invalid hex escape '{text}'"))
    }

    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("invalid number at offset {start}")),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let frac_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return Err(format!("missing fractional digits at offset {start}"));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err(format!("missing exponent digits at offset {start}"));
            }
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid UTF-8 in number".to_owned())?;
        Ok(JsonValue::Number(raw.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::{JsonValue, as_object, get_array, get_u64, parse};

    #[test]
    fn parses_objects_arrays_and_integers() -> Result<(), String> {
        let doc = parse(r#"{"totalRuns": 2, "matched": 2.0, "failures": [], "ok": true}"#)?;
        let obj = as_object(&doc, "doc")?;
        assert_eq!(get_u64(obj, "totalRuns", "doc")?, 2);
        assert_eq!(get_u64(obj, "matched", "doc")?, 2);
        assert_eq!(get_array(obj, "failures", "doc")?, []);
        assert_eq!(obj.get("ok"), Some(&JsonValue::Bool(true)));
        Ok(())
    }

    #[test]
    fn rejects_trailing_data_and_non_integers() -> Result<(), String> {
        assert!(parse(r#"{"a": 1} extra"#).is_err());
        let doc = parse(r#"{"a": 1.5, "b": true}"#)?;
        let obj = as_object(&doc, "doc")?;
        assert!(get_u64(obj, "a", "doc").is_err());
        assert!(get_u64(obj, "b", "doc").is_err());
        Ok(())
    }

    #[test]
    fn parses_escaped_utf8_and_surrogates() -> Result<(), String> {
        let doc = parse(r#"{"s":"a\nb\u0021\uD83D\uDE00\u00E9"}"#)?;
        let obj = as_object(&doc, "doc")?;
        assert_eq!(
            obj.get("s"),
            Some(&JsonValue::String("a\nb!😀é".to_owned()))
        );
        Ok(())
    }
}
