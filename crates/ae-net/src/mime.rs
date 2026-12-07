//! WHATWG MIME type parsing and serialization.
//!
//! Spec: MIME Sniffing Standard, "parse a MIME type" and "serialize a MIME type".

use ae_encoding::encoding_for_label;

use crate::headers::is_tchar;

/// A parsed MIME type record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MimeType {
    /// Type, ASCII-lowercased.
    pub type_name: String,
    /// Subtype, ASCII-lowercased.
    pub subtype: String,
    /// Parameters in insertion order. Names are ASCII-lowercased. Values are not.
    pub parameters: Vec<(String, String)>,
}

impl MimeType {
    /// Parses `input` per the MIME Sniffing Standard.
    ///
    /// Returns `None` when the type or subtype is missing or is not an HTTP token.
    #[must_use]
    pub fn parse(input: &str) -> Option<Self> {
        let trimmed = trim_http_whitespace(input);
        if trimmed.is_empty() {
            return None;
        }
        let mut cursor = Cursor::new(trimmed);
        let type_name = cursor.collect_while(|ch| ch != '/');
        if type_name.is_empty() || !is_http_token(&type_name) || cursor.eof() {
            return None;
        }
        cursor.bump();
        let mut subtype = cursor.collect_while(|ch| ch != ';');
        subtype = trim_http_whitespace_end(&subtype);
        if subtype.is_empty() || !is_http_token(&subtype) {
            return None;
        }
        let mut parameters = Vec::new();
        while !cursor.eof() {
            cursor.bump();
            cursor.skip_http_whitespace();
            let parameter_name = cursor
                .collect_while(|ch| ch != ';' && ch != '=')
                .to_ascii_lowercase();
            if cursor.eof() {
                break;
            }
            if cursor.next() == Some(';') {
                continue;
            }
            cursor.bump();
            let parameter_value = if cursor.next() == Some('"') {
                cursor.collect_quoted_string()
            } else {
                let raw = cursor.collect_while(|ch| ch != ';');
                let value = trim_http_whitespace_end(&raw);
                if value.is_empty() {
                    continue;
                }
                value
            };
            if parameter_name.is_empty()
                || !is_http_token(&parameter_name)
                || parameter_value_has_controls(&parameter_value)
                || parameters.iter().any(|(name, _)| name == &parameter_name)
            {
                continue;
            }
            parameters.push((parameter_name, parameter_value));
        }
        Some(Self {
            type_name: type_name.to_ascii_lowercase(),
            subtype: subtype.to_ascii_lowercase(),
            parameters,
        })
    }

    /// Returns `type/subtype` with no parameters.
    #[must_use]
    pub fn essence(&self) -> String {
        format!("{}/{}", self.type_name, self.subtype)
    }

    /// Serializes the record, quoting parameter values that are not HTTP tokens.
    #[must_use]
    pub fn serialize(&self) -> String {
        let mut out = self.essence();
        for (name, value) in &self.parameters {
            out.push(';');
            out.push_str(name);
            out.push('=');
            if value.is_empty() || !is_http_token(value) {
                out.push('"');
                for ch in value.chars() {
                    if ch == '"' || ch == '\\' {
                        out.push('\\');
                    }
                    out.push(ch);
                }
                out.push('"');
            } else {
                out.push_str(value);
            }
        }
        out
    }

    /// Resolves the `charset` parameter through the Encoding Standard.
    ///
    /// The returned name is the canonical encoding name, such as `GBK`.
    #[must_use]
    pub fn charset_encoding_name(&self) -> Option<&'static str> {
        let value = self
            .parameters
            .iter()
            .find(|(name, _)| name == "charset")
            .map(|(_, value)| value.as_str())?;
        encoding_for_label(value).map(ae_encoding::Encoding::name)
    }
}

fn is_http_token(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii() && is_tchar(byte))
}

fn is_http_whitespace(ch: char) -> bool {
    matches!(ch, '\t' | '\n' | '\r' | ' ')
}

fn parameter_value_has_controls(value: &str) -> bool {
    value.chars().any(|ch| {
        let code = u32::from(ch);
        code == 0x7F || code > 0xFF || (code < 0x20 && ch != '\t')
    })
}

fn trim_http_whitespace(input: &str) -> &str {
    input.trim_matches(is_http_whitespace)
}

fn trim_http_whitespace_end(input: &str) -> String {
    input.trim_end_matches(is_http_whitespace).to_owned()
}

struct Cursor<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(input: &'a str) -> Self {
        Self { input, pos: 0 }
    }

    fn eof(&self) -> bool {
        self.pos >= self.input.len()
    }

    fn next(&self) -> Option<char> {
        self.input[self.pos..].chars().next()
    }

    fn bump(&mut self) {
        if let Some(ch) = self.next() {
            self.pos += ch.len_utf8();
        }
    }

    fn collect_while(&mut self, pred: impl Fn(char) -> bool) -> String {
        let start = self.pos;
        while self.next().is_some_and(&pred) {
            self.bump();
        }
        self.input[start..self.pos].to_owned()
    }

    fn skip_http_whitespace(&mut self) {
        while self.next().is_some_and(is_http_whitespace) {
            self.bump();
        }
    }

    fn collect_quoted_string(&mut self) -> String {
        self.bump();
        let mut value = String::new();
        loop {
            value.push_str(&self.collect_while(|ch| ch != '"' && ch != '\\'));
            let Some(mark) = self.next() else {
                break;
            };
            self.bump();
            if mark == '\\' {
                if let Some(escaped) = self.next() {
                    value.push(escaped);
                    self.bump();
                } else {
                    value.push('\\');
                    break;
                }
            } else {
                break;
            }
        }
        value
    }
}
