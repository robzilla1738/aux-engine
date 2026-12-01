//! JSON reader for CDP responses and a string writer for `Runtime.evaluate`.
//!
//! There is no nesting cap. A terminating document is accepted. The parser
//! recurses on arrays and objects because each CDP response this crate builds
//! is a fixed, shallow tree; the expression result is one JSON string.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JsonError {
    offset: usize,
    message: &'static str,
}

impl fmt::Display for JsonError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "json at {}: {}", self.offset, self.message)
    }
}

impl std::error::Error for JsonError {}

impl Json {
    pub(crate) fn field(&self, key: &str) -> Option<&Json> {
        let Self::Object(fields) = self else {
            return None;
        };
        fields
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value),
            Self::Number(_) | Self::Bool(_) | Self::Null | Self::Array(_) | Self::Object(_) => None,
        }
    }
}

pub(crate) fn push_json_string(out: &mut String, text: &str) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other if other.is_control() => push_hex_escape(out, u32::from(other)),
            other => out.push(other),
        }
    }
    out.push('"');
}

pub(crate) fn parse(source: &str) -> Result<Json, JsonError> {
    let mut parser = Parser { source, index: 0 };
    parser.skip_ws();
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.peek().is_some() {
        return Err(parser.fail("trailing input"));
    }
    Ok(value)
}

fn push_hex_escape(out: &mut String, code: u32) {
    out.push_str("\\u");
    for shift in [12, 8, 4, 0] {
        let nibble = (code >> shift) & 0x0f;
        let index = usize::try_from(nibble).unwrap_or(0);
        let Some(digit) = b"0123456789abcdef".get(index).copied() else {
            out.push('0');
            continue;
        };
        out.push(char::from(digit));
    }
}

fn hex_digit(character: char) -> Option<u16> {
    let code = u32::from(character);
    let value = match code {
        0x30..=0x39 => code - 0x30,
        0x61..=0x66 => code - 0x61 + 10,
        0x41..=0x46 => code - 0x41 + 10,
        _ => return None,
    };
    u16::try_from(value).ok()
}

struct Parser<'a> {
    source: &'a str,
    index: usize,
}

impl Parser<'_> {
    fn fail(&self, message: &'static str) -> JsonError {
        JsonError {
            offset: self.index,
            message,
        }
    }

    fn rest(&self) -> &str {
        self.source.get(self.index..).unwrap_or("")
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let character = self.peek()?;
        self.index = self.index.saturating_add(character.len_utf8());
        Some(character)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\n' | '\r' | '\t')) {
            self.bump();
        }
    }

    fn eat(&mut self, expected: &str) -> Result<(), JsonError> {
        if self.rest().starts_with(expected) {
            self.index = self.index.saturating_add(expected.len());
            Ok(())
        } else {
            Err(self.fail("unexpected token"))
        }
    }

    fn parse_value(&mut self) -> Result<Json, JsonError> {
        self.skip_ws();
        match self.peek() {
            Some('n') => {
                self.eat("null")?;
                Ok(Json::Null)
            }
            Some('t') => {
                self.eat("true")?;
                Ok(Json::Bool(true))
            }
            Some('f') => {
                self.eat("false")?;
                Ok(Json::Bool(false))
            }
            Some('"') => Ok(Json::String(self.parse_string()?)),
            Some('[') => self.parse_array(),
            Some('{') => self.parse_object(),
            Some('-' | '0'..='9') => Ok(Json::Number(self.parse_number()?)),
            _ => Err(self.fail("expected a json value")),
        }
    }

    fn parse_array(&mut self) -> Result<Json, JsonError> {
        self.eat("[")?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.bump();
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some(']') => {
                    self.bump();
                    break;
                }
                _ => return Err(self.fail("expected ',' or ']'")),
            }
        }
        Ok(Json::Array(items))
    }

    fn parse_object(&mut self) -> Result<Json, JsonError> {
        self.eat("{")?;
        let mut fields = Vec::new();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.bump();
            return Ok(Json::Object(fields));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some('"') {
                return Err(self.fail("expected an object key"));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            self.eat(":")?;
            let value = self.parse_value()?;
            fields.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some('}') => {
                    self.bump();
                    break;
                }
                _ => return Err(self.fail("expected ',' or '}'")),
            }
        }
        Ok(Json::Object(fields))
    }

    fn parse_string(&mut self) -> Result<String, JsonError> {
        self.eat("\"")?;
        let mut out = String::new();
        loop {
            match self.bump() {
                Some('"') => return Ok(out),
                Some('\\') => out.push(self.parse_escape()?),
                Some(character) if character.is_control() => {
                    return Err(self.fail("raw control in string"));
                }
                Some(character) => out.push(character),
                None => return Err(self.fail("unterminated string")),
            }
        }
    }

    fn parse_escape(&mut self) -> Result<char, JsonError> {
        match self.bump() {
            Some('"') => Ok('"'),
            Some('\\') => Ok('\\'),
            Some('/') => Ok('/'),
            Some('b') => Ok('\u{0008}'),
            Some('f') => Ok('\u{000c}'),
            Some('n') => Ok('\n'),
            Some('r') => Ok('\r'),
            Some('t') => Ok('\t'),
            Some('u') => self.parse_hex_char(),
            _ => Err(self.fail("bad string escape")),
        }
    }

    fn parse_hex_char(&mut self) -> Result<char, JsonError> {
        let unit = self.read_hex4()?;
        if (0xD800..=0xDFFF).contains(&unit) {
            return Err(self.fail("lone surrogate"));
        }
        char::from_u32(u32::from(unit)).ok_or_else(|| self.fail("bad unicode escape"))
    }

    fn read_hex4(&mut self) -> Result<u16, JsonError> {
        let mut value = 0u16;
        for _ in 0..4 {
            let Some(character) = self.bump() else {
                return Err(self.fail("short unicode escape"));
            };
            let Some(digit) = hex_digit(character) else {
                return Err(self.fail("bad hex"));
            };
            value = value
                .checked_mul(16)
                .and_then(|scaled| scaled.checked_add(digit))
                .ok_or_else(|| self.fail("bad hex"))?;
        }
        Ok(value)
    }

    fn parse_number(&mut self) -> Result<String, JsonError> {
        let start = self.index;
        if self.peek() == Some('-') {
            self.bump();
        }
        match self.peek() {
            Some('0') => {
                self.bump();
            }
            Some('1'..='9') => {
                while matches!(self.peek(), Some('0'..='9')) {
                    self.bump();
                }
            }
            _ => return Err(self.fail("bad number")),
        }
        if self.peek() == Some('.') {
            self.bump();
            if !matches!(self.peek(), Some('0'..='9')) {
                return Err(self.fail("bad number"));
            }
            while matches!(self.peek(), Some('0'..='9')) {
                self.bump();
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.bump();
            if matches!(self.peek(), Some('+' | '-')) {
                self.bump();
            }
            if !matches!(self.peek(), Some('0'..='9')) {
                return Err(self.fail("bad number"));
            }
            while matches!(self.peek(), Some('0'..='9')) {
                self.bump();
            }
        }
        self.rest_from(start)
    }

    fn rest_from(&self, start: usize) -> Result<String, JsonError> {
        self.source
            .get(start..self.index)
            .map(ToOwned::to_owned)
            .ok_or_else(|| self.fail("bad number"))
    }
}

#[cfg(test)]
mod tests {
    use super::{Json, parse, push_json_string};

    #[test]
    fn string_round_trip_keeps_escapes() -> Result<(), String> {
        let mut encoded = String::new();
        push_json_string(&mut encoded, "a\"b\\c\n");
        let wrapped = format!("{{\"k\":{encoded}}}");
        let value = parse(&wrapped).map_err(|error| error.to_string())?;
        let text = value
            .field("k")
            .and_then(Json::as_str)
            .ok_or("missing string")?;
        if text != "a\"b\\c\n" {
            return Err(text.to_owned());
        }
        Ok(())
    }

    #[test]
    fn nested_array_has_no_depth_cap() -> Result<(), String> {
        let mut source = String::new();
        for _ in 0..80 {
            source.push('[');
        }
        source.push('1');
        for _ in 0..80 {
            source.push(']');
        }
        let value = parse(&source).map_err(|error| error.to_string())?;
        let mut cursor = &value;
        for _ in 0..80 {
            let Json::Array(items) = cursor else {
                return Err("expected an array".to_owned());
            };
            cursor = items.first().ok_or("empty array")?;
        }
        match cursor {
            Json::Number(token) if token == "1" => Ok(()),
            Json::Number(token) => Err(token.clone()),
            Json::Null | Json::Bool(_) | Json::String(_) | Json::Array(_) | Json::Object(_) => {
                Err("expected the nested number".to_owned())
            }
        }
    }
}
