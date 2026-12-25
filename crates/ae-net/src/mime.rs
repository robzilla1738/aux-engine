//! WHATWG MIME type records, parsing, serialization, and minimization.
//!
//! Spec: MIME Sniffing §4 (<https://mimesniff.spec.whatwg.org/#understanding-mime-types>).

use ae_encoding::{Encoding, encoding_for_label};

use crate::headers::is_tchar;

/// A MIME type record.
///
/// Spec: MIME Sniffing §4.1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MimeType {
    /// Type, ASCII-lowercased.
    pub type_name: String,
    /// Subtype, ASCII-lowercased.
    pub subtype: String,
    /// Parameters in insertion order. Names are ASCII-lowercased; values are not.
    pub parameters: Vec<(String, String)>,
}

impl MimeType {
    /// Parses `input` into a MIME type record.
    ///
    /// Returns `None` on failure.
    ///
    /// Spec: MIME Sniffing §4.4 (`parse a MIME type`).
    #[must_use]
    pub fn parse(input: &str) -> Option<Self> {
        let trimmed = trim_http_whitespace(input);
        let mut cursor = Cursor::new(trimmed);
        let type_name = cursor.collect_while(|ch| ch != '/');
        if type_name.is_empty() || !solely_http_token_code_points(&type_name) || cursor.eof() {
            return None;
        }
        cursor.bump();
        let mut subtype = cursor.collect_while(|ch| ch != ';');
        trim_trailing_http_whitespace(&mut subtype);
        if subtype.is_empty() || !solely_http_token_code_points(&subtype) {
            return None;
        }
        let mut parameters = Vec::new();
        while !cursor.eof() {
            cursor.bump();
            cursor.skip_http_whitespace();
            let parameter_name = cursor
                .collect_while(|ch| ch != ';' && ch != '=')
                .to_ascii_lowercase();
            if cursor.peek() == Some(';') {
                continue;
            }
            if !cursor.eof() {
                cursor.bump();
            }
            if cursor.eof() {
                break;
            }
            let parameter_value = if cursor.peek() == Some('"') {
                let value = cursor.collect_quoted_string();
                // Characters between the closing quote and the next `;` are discarded.
                cursor.skip_while(|ch| ch != ';');
                value
            } else {
                let mut value = cursor.collect_while(|ch| ch != ';');
                trim_trailing_http_whitespace(&mut value);
                if value.is_empty() {
                    continue;
                }
                value
            };
            if parameter_name.is_empty()
                || !solely_http_token_code_points(&parameter_name)
                || !solely_http_quoted_string_tokens(&parameter_value)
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
    ///
    /// Spec: MIME Sniffing §4.2 (essence).
    #[must_use]
    pub fn essence(&self) -> String {
        format!("{}/{}", self.type_name, self.subtype)
    }

    /// Serializes the record.
    ///
    /// Spec: MIME Sniffing §4.5 (`serialize a MIME type`).
    #[must_use]
    pub fn serialize(&self) -> String {
        let mut out = self.essence();
        for (name, value) in &self.parameters {
            out.push(';');
            out.push_str(name);
            out.push('=');
            append_serialized_value(&mut out, value);
        }
        out
    }

    /// Minimizes a supported MIME type.
    ///
    /// Spec: MIME Sniffing §4.2 (`minimize a supported MIME type`).
    #[must_use]
    pub fn minimized(&self) -> String {
        if is_javascript_mime_type(&self.type_name, &self.subtype) {
            return "text/javascript".to_owned();
        }
        if is_json_mime_type(&self.type_name, &self.subtype) {
            return "application/json".to_owned();
        }
        if self.type_name == "image" && self.subtype == "svg+xml" {
            return "image/svg+xml".to_owned();
        }
        if is_xml_mime_type(&self.type_name, &self.subtype) {
            return "application/xml".to_owned();
        }
        if is_supported_by_user_agent(&self.type_name, &self.subtype) {
            return self.essence();
        }
        String::new()
    }

    /// Returns the MIME type groups this record belongs to, in the standard's
    /// canonical order: `image`, `audio or video`, `font`, `ZIP-based`,
    /// `archive`, `XML`, `HTML`, `scriptable`, `JavaScript`, `JSON`.
    ///
    /// Parameters are ignored: membership is defined on the type, subtype, and
    /// essence only, so `application/ogg;x=x` is still an audio-or-video type
    /// and `x/x;x=font/woff` is not a font type.
    ///
    /// Spec: MIME Sniffing §4.6 (MIME type groups).
    #[must_use]
    pub fn groups(&self) -> Vec<&'static str> {
        let mut groups = Vec::new();
        if self.type_name == "image" {
            groups.push("image");
        }
        if matches!(self.type_name.as_str(), "audio" | "video")
            || self.is_essence("application", "ogg")
        {
            groups.push("audio or video");
        }
        let font_type = self.type_name == "font"
            || matches!(
                self.essence().as_str(),
                "application/font-cff"
                    | "application/font-off"
                    | "application/font-otf"
                    | "application/font-sfnt"
                    | "application/font-ttf"
                    | "application/font-woff"
                    | "application/vnd.ms-fontobject"
                    | "application/vnd.ms-opentype"
            );
        if font_type {
            groups.push("font");
        }
        if self.subtype.ends_with("+zip") || self.is_essence("application", "zip") {
            groups.push("ZIP-based");
        }
        if matches!(
            self.essence().as_str(),
            "application/x-rar-compressed" | "application/zip" | "application/x-gzip"
        ) {
            groups.push("archive");
        }
        let xml = is_xml_mime_type(&self.type_name, &self.subtype);
        if xml {
            groups.push("XML");
        }
        let html = self.is_essence("text", "html");
        if html {
            groups.push("HTML");
        }
        if xml || html || self.is_essence("application", "pdf") {
            groups.push("scriptable");
        }
        if is_javascript_mime_type(&self.type_name, &self.subtype) {
            groups.push("JavaScript");
        }
        if is_json_mime_type(&self.type_name, &self.subtype) {
            groups.push("JSON");
        }
        groups
    }

    fn is_essence(&self, type_name: &str, subtype: &str) -> bool {
        self.type_name == type_name && self.subtype == subtype
    }

    /// Canonical encoding name from the `charset` parameter, if it labels one.
    ///
    /// Spec: Encoding §4.2 (`get an encoding`), using the `charset` parameter as the label.
    #[must_use]
    pub fn charset_encoding_name(&self) -> Option<&'static str> {
        let value = self
            .parameters
            .iter()
            .find(|(name, _)| name == "charset")
            .map(|(_, value)| value.as_str())?;
        encoding_for_label(value).map(Encoding::name)
    }
}

fn append_serialized_value(out: &mut String, value: &str) {
    if value.is_empty() || !solely_http_token_code_points(value) {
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

/// HTTP whitespace is LF, CR, TAB, and SPACE. It excludes U+000C FF.
///
/// Spec: Fetch §2.2.
fn is_http_whitespace(ch: char) -> bool {
    matches!(ch, '\t' | '\n' | '\r' | ' ')
}

fn solely_http_token_code_points(value: &str) -> bool {
    value.chars().all(|ch| u8::try_from(ch).is_ok_and(is_tchar))
}

fn is_http_quoted_string_token_code_point(ch: char) -> bool {
    matches!(ch, '\t' | '\u{0020}'..='\u{007E}' | '\u{0080}'..='\u{00FF}')
}

fn solely_http_quoted_string_tokens(value: &str) -> bool {
    value.chars().all(is_http_quoted_string_token_code_point)
}

fn trim_http_whitespace(input: &str) -> &str {
    input.trim_matches(is_http_whitespace)
}

fn trim_trailing_http_whitespace(input: &mut String) {
    let trimmed = input.trim_end_matches(is_http_whitespace).len();
    input.truncate(trimmed);
}

pub(crate) fn is_javascript_mime_type(type_name: &str, subtype: &str) -> bool {
    matches!(
        (type_name, subtype),
        (
            "application" | "text",
            "ecmascript" | "javascript" | "x-ecmascript" | "x-javascript"
        ) | (
            "text",
            "javascript1.0"
                | "javascript1.1"
                | "javascript1.2"
                | "javascript1.3"
                | "javascript1.4"
                | "javascript1.5"
                | "jscript"
                | "livescript"
        )
    )
}

fn is_json_mime_type(type_name: &str, subtype: &str) -> bool {
    subtype.ends_with("+json") || matches!((type_name, subtype), ("application" | "text", "json"))
}

fn is_xml_mime_type(type_name: &str, subtype: &str) -> bool {
    subtype.ends_with("+xml") || matches!((type_name, subtype), ("application" | "text", "xml"))
}

/// MIME Sniffing §4.2 step 5 is user-agent-defined. This engine presents HTML
/// documents and PNG images, so those two essences minimize to themselves.
fn is_supported_by_user_agent(type_name: &str, subtype: &str) -> bool {
    matches!((type_name, subtype), ("text", "html") | ("image", "png"))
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

    fn peek(&self) -> Option<char> {
        self.input[self.pos..].chars().next()
    }

    fn bump(&mut self) {
        if let Some(ch) = self.peek() {
            self.pos += ch.len_utf8();
        }
    }

    fn collect_while(&mut self, mut pred: impl FnMut(char) -> bool) -> String {
        let start = self.pos;
        while let Some(ch) = self.peek() {
            if !pred(ch) {
                break;
            }
            self.bump();
        }
        self.input[start..self.pos].to_owned()
    }

    fn skip_while(&mut self, pred: impl FnMut(char) -> bool) {
        let _ = self.collect_while(pred);
    }

    fn skip_http_whitespace(&mut self) {
        self.skip_while(is_http_whitespace);
    }

    /// Collects an HTTP quoted string with extract-value set.
    ///
    /// The caller guarantees the current code point is `"`.
    ///
    /// Spec: Fetch §2.2 (`collect an HTTP quoted string`).
    fn collect_quoted_string(&mut self) -> String {
        self.bump();
        let mut value = String::new();
        loop {
            value.push_str(&self.collect_while(|ch| ch != '"' && ch != '\\'));
            let Some(mark) = self.peek() else {
                break;
            };
            self.bump();
            if mark == '\\' {
                if let Some(escaped) = self.peek() {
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
