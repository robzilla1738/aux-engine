//! Small JSON reader and writer for CDP and `BiDi` messages.
//!
//! Nesting deeper than [`MAX_DEPTH`] is an error. The parser does not recurse
//! without that cap, so a hostile message cannot overflow the thread stack.

use std::fmt;

const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq)]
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
    pub(crate) fn string(value: &str) -> Self {
        Self::String(value.to_owned())
    }

    pub(crate) fn number(value: &impl ToString) -> Self {
        Self::Number(value.to_string())
    }

    pub(crate) fn object<const N: usize>(fields: [(&str, Json); N]) -> Self {
        Self::Object(
            fields
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value))
                .collect(),
        )
    }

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

    pub(crate) fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(token) => token.parse().ok(),
            _ => None,
        }
    }

    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub(crate) fn params_field(&self, key: &str) -> Option<&Json> {
        self.field("params").and_then(|params| params.field(key))
    }
}

pub(crate) fn parse(source: &str) -> Result<Json, JsonError> {
    let mut parser = Parser { source, index: 0 };
    parser.skip_ws();
    let value = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.peek().is_some() {
        return Err(parser.fail("trailing input"));
    }
    Ok(value)
}

pub(crate) fn stringify(value: &Json) -> String {
    let mut out = String::new();
    write_value(&mut out, value);
    out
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

    fn peek(&self) -> Option<char> {
        self.source[self.index..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let character = self.peek()?;
        self.index += character.len_utf8();
        Some(character)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\n' | '\r' | '\t')) {
            self.bump();
        }
    }

    fn eat(&mut self, expected: &str) -> Result<(), JsonError> {
        if self.source[self.index..].starts_with(expected) {
            self.index += expected.len();
            Ok(())
        } else {
            Err(self.fail("unexpected token"))
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<Json, JsonError> {
        if depth > MAX_DEPTH {
            return Err(self.fail("json nesting limit"));
        }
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
            Some('[') => self.parse_array(depth),
            Some('{') => self.parse_object(depth),
            Some('-' | '0'..='9') => Ok(Json::Number(self.parse_number()?)),
            _ => Err(self.fail("expected a json value")),
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<Json, JsonError> {
        self.eat("[")?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.bump();
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.parse_value(depth + 1)?);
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

    fn parse_object(&mut self, depth: usize) -> Result<Json, JsonError> {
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
            let value = self.parse_value(depth + 1)?;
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
        Ok(self.source[start..self.index].to_owned())
    }
}

fn write_value(out: &mut String, value: &Json) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Number(token) => out.push_str(token),
        Json::String(text) => write_string(out, text),
        Json::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_value(out, item);
            }
            out.push(']');
        }
        Json::Object(fields) => {
            out.push('{');
            for (index, (key, item)) in fields.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_string(out, key);
                out.push(':');
                write_value(out, item);
            }
            out.push('}');
        }
    }
}

fn push_hex_escape(out: &mut String, code: u32) {
    out.push_str("\\u");
    for shift in [12, 8, 4, 0] {
        let nibble = (code >> shift) & 0x0f;
        let index = usize::try_from(nibble).unwrap_or(0);
        out.push(char::from(b"0123456789abcdef"[index]));
    }
}

fn write_string(out: &mut String, text: &str) {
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
