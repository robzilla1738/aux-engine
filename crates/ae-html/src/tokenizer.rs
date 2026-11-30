//! Spec-exact WHATWG HTML5 §13.2.5 streaming tokenizer with fast byte-slice run scanning.
//!
//! Spec: WHATWG HTML §13.2.3.5 (input preprocessing), §13.2.5 (tokenization).

mod doctype_comment;
mod states;

use std::borrow::Cow;
use std::collections::VecDeque;

use crate::entities::{decode_numeric_codepoint, match_named_entity};

/// Token emitted by the HTML5 tokenizer.
///
/// Spec: WHATWG HTML §13.2.5.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    /// `<!DOCTYPE ...>` token.
    Doctype(DoctypeToken),
    /// Start or end tag token.
    Tag(TagToken),
    /// Comment token (`<!-- ... -->` or bogus comment).
    Comment(String),
    /// Processing instruction token (`<?target data>`).
    ProcessingInstruction { target: String, data: String },
    /// Contiguous run of non-NUL character data.
    Characters(String),
    /// Explicit `U+0000` NUL character token emitted in Data or CDATA states.
    NullChar,
    /// End-of-file token.
    Eof,
}

/// DOCTYPE token payload.
///
/// Spec: WHATWG HTML §13.2.5.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DoctypeToken {
    /// Lowercased DOCTYPE name, if present.
    pub name: Option<String>,
    /// Public identifier, if present.
    pub public_id: Option<String>,
    /// System identifier, if present.
    pub system_id: Option<String>,
    /// Force-quirks flag.
    pub force_quirks: bool,
}

/// Raw attribute name/value pair parsed by the tokenizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawAttribute {
    /// ASCII-lowercased attribute name.
    pub name: String,
    /// Decoded attribute value.
    pub value: String,
}

/// Start or end tag token payload.
///
/// Spec: WHATWG HTML §13.2.5.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagToken {
    /// `true` for end tags (`</tag>`), `false` for start tags (`<tag>`).
    pub is_end_tag: bool,
    /// ASCII-lowercased tag name.
    pub name: String,
    /// `true` if terminated with `/>`.
    pub self_closing: bool,
    /// Deduplicated attributes in source order (first wins).
    pub attrs: Vec<RawAttribute>,
}

/// Tokenizer state machine states per WHATWG HTML §13.2.5.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenizerState {
    /// §13.2.5.1 Data state.
    Data,
    /// §13.2.5.2 RCDATA state.
    Rcdata,
    /// §13.2.5.3 RAWTEXT state.
    Rawtext,
    /// §13.2.5.4 Script data state.
    ScriptData,
    /// §13.2.5.5 PLAINTEXT state.
    Plaintext,
    /// §13.2.5.6 Tag open state.
    TagOpen,
    /// §13.2.5.7 End tag open state.
    EndTagOpen,
    /// §13.2.5.8 Tag name state.
    TagName,
    /// §13.2.5.9 RCDATA less-than sign state.
    RcdataLessThanSign,
    /// §13.2.5.10 RCDATA end tag open state.
    RcdataEndTagOpen,
    /// §13.2.5.11 RCDATA end tag name state.
    RcdataEndTagName,
    /// §13.2.5.12 RAWTEXT less-than sign state.
    RawtextLessThanSign,
    /// §13.2.5.13 RAWTEXT end tag open state.
    RawtextEndTagOpen,
    /// §13.2.5.14 RAWTEXT end tag name state.
    RawtextEndTagName,
    /// §13.2.5.15 Script data less-than sign state.
    ScriptDataLessThanSign,
    /// §13.2.5.16 Script data end tag open state.
    ScriptDataEndTagOpen,
    /// §13.2.5.17 Script data end tag name state.
    ScriptDataEndTagName,
    /// §13.2.5.18 Script data escape start state.
    ScriptDataEscapeStart,
    /// §13.2.5.19 Script data escape start dash state.
    ScriptDataEscapeStartDash,
    /// §13.2.5.20 Script data escaped state.
    ScriptDataEscaped,
    /// §13.2.5.21 Script data escaped dash state.
    ScriptDataEscapedDash,
    /// §13.2.5.22 Script data escaped dash dash state.
    ScriptDataEscapedDashDash,
    /// §13.2.5.23 Script data escaped less-than sign state.
    ScriptDataEscapedLessThanSign,
    /// §13.2.5.24 Script data escaped end tag open state.
    ScriptDataEscapedEndTagOpen,
    /// §13.2.5.25 Script data escaped end tag name state.
    ScriptDataEscapedEndTagName,
    /// §13.2.5.26 Script data double escape start state.
    ScriptDataDoubleEscapeStart,
    /// §13.2.5.27 Script data double escaped state.
    ScriptDataDoubleEscaped,
    /// §13.2.5.28 Script data double escaped dash state.
    ScriptDataDoubleEscapedDash,
    /// §13.2.5.29 Script data double escaped dash dash state.
    ScriptDataDoubleEscapedDashDash,
    /// §13.2.5.30 Script data double escaped less-than sign state.
    ScriptDataDoubleEscapedLessThanSign,
    /// §13.2.5.31 Script data double escape end state.
    ScriptDataDoubleEscapeEnd,
    /// §13.2.5.32 Before attribute name state.
    BeforeAttributeName,
    /// §13.2.5.33 Attribute name state.
    AttributeName,
    /// §13.2.5.34 After attribute name state.
    AfterAttributeName,
    /// §13.2.5.35 Before attribute value state.
    BeforeAttributeValue,
    /// §13.2.5.36 Attribute value (double-quoted) state.
    AttributeValueDoubleQuoted,
    /// §13.2.5.37 Attribute value (single-quoted) state.
    AttributeValueSingleQuoted,
    /// §13.2.5.38 Attribute value (unquoted) state.
    AttributeValueUnquoted,
    /// §13.2.5.39 After attribute value (quoted) state.
    AfterAttributeValueQuoted,
    /// §13.2.5.40 Self-closing start tag state.
    SelfClosingStartTag,
    /// §13.2.5.41 Bogus comment state.
    BogusComment,
    /// §13.2.5.42 Markup declaration open state.
    MarkupDeclarationOpen,
    /// §13.2.5.43 Comment start state.
    CommentStart,
    /// §13.2.5.44 Comment start dash state.
    CommentStartDash,
    /// §13.2.5.45 Comment state.
    Comment,
    /// §13.2.5.46 Comment less-than sign state.
    CommentLessThanSign,
    /// §13.2.5.47 Comment less-than sign bang state.
    CommentLessThanSignBang,
    /// §13.2.5.48 Comment less-than sign bang dash state.
    CommentLessThanSignBangDash,
    /// §13.2.5.49 Comment less-than sign bang dash dash state.
    CommentLessThanSignBangDashDash,
    /// §13.2.5.50 Comment end dash state.
    CommentEndDash,
    /// §13.2.5.51 Comment end state.
    CommentEnd,
    /// §13.2.5.52 Comment end bang state.
    CommentEndBang,
    /// §13.2.5.53 DOCTYPE state.
    Doctype,
    /// §13.2.5.54 Before DOCTYPE name state.
    BeforeDoctypeName,
    /// §13.2.5.55 DOCTYPE name state.
    DoctypeName,
    /// §13.2.5.56 After DOCTYPE name state.
    AfterDoctypeName,
    /// §13.2.5.57 After DOCTYPE public keyword state.
    AfterDoctypePublicKeyword,
    /// §13.2.5.58 Before DOCTYPE public identifier state.
    BeforeDoctypePublicIdentifier,
    /// §13.2.5.59 DOCTYPE public identifier (double-quoted) state.
    DoctypePublicIdentifierDoubleQuoted,
    /// §13.2.5.60 DOCTYPE public identifier (single-quoted) state.
    DoctypePublicIdentifierSingleQuoted,
    /// §13.2.5.61 After DOCTYPE public identifier state.
    AfterDoctypePublicIdentifier,
    /// §13.2.5.62 Between DOCTYPE public and system identifiers state.
    BetweenDoctypePublicAndSystemIdentifiers,
    /// §13.2.5.63 After DOCTYPE system keyword state.
    AfterDoctypeSystemKeyword,
    /// §13.2.5.64 Before DOCTYPE system identifier state.
    BeforeDoctypeSystemIdentifier,
    /// §13.2.5.65 DOCTYPE system identifier (double-quoted) state.
    DoctypeSystemIdentifierDoubleQuoted,
    /// §13.2.5.66 DOCTYPE system identifier (single-quoted) state.
    DoctypeSystemIdentifierSingleQuoted,
    /// §13.2.5.67 After DOCTYPE system identifier state.
    AfterDoctypeSystemIdentifier,
    /// §13.2.5.68 Bogus DOCTYPE state.
    BogusDoctype,
    /// §13.2.5.69 CDATA section state.
    CdataSection,
    /// §13.2.5.70 CDATA section bracket state.
    CdataSectionBracket,
    /// §13.2.5.71 CDATA section end state.
    CdataSectionEnd,
    /// §13.2.5.72 Processing instruction open state.
    ProcessingInstructionOpen,
    /// §13.2.5.73 Processing instruction target state.
    ProcessingInstructionTarget,
    /// §13.2.5.74 After processing instruction target state.
    AfterProcessingInstructionTarget,
    /// §13.2.5.75 Processing instruction data state.
    ProcessingInstructionData,
    /// §13.2.5.76 Processing instruction questionable state.
    ProcessingInstructionQuestionable,
    /// §13.2.5.77 Character reference state.
    CharacterReference,
}

/// WHATWG HTML5 streaming tokenizer.
///
/// Spec: WHATWG HTML §13.2.5.
#[derive(Debug)]
pub struct Tokenizer<'a> {
    input: Cow<'a, str>,
    pos: usize,
    state: TokenizerState,
    return_state: TokenizerState,
    allow_cdata: bool,
    eof_emitted: bool,
    last_start_tag_name: Option<String>,
    current_tag: Option<TagToken>,
    current_attr_name: String,
    current_attr_value: String,
    in_attr: bool,
    current_comment: String,
    current_pi_target: String,
    current_pi_data: String,
    current_doctype: DoctypeToken,
    temp_buf: String,
    pending_tokens: VecDeque<Token>,
    parse_error_count: usize,
}

impl<'a> Tokenizer<'a> {
    /// Creates a new tokenizer with WHATWG §13.2.3.5 newline preprocessing.
    #[must_use]
    pub fn new(input: &'a str) -> Self {
        Self::with_state(input, TokenizerState::Data)
    }

    /// Creates a new tokenizer starting in a specific [`TokenizerState`] (for fragment parsing).
    #[must_use]
    pub fn with_state(input: &'a str, initial_state: TokenizerState) -> Self {
        let normalized = normalize_newlines(input);
        Self {
            input: normalized,
            pos: 0,
            state: initial_state,
            return_state: TokenizerState::Data,
            allow_cdata: false,
            eof_emitted: false,
            last_start_tag_name: None,
            current_tag: None,
            current_attr_name: String::new(),
            current_attr_value: String::new(),
            in_attr: false,
            current_comment: String::new(),
            current_pi_target: String::new(),
            current_pi_data: String::new(),
            current_doctype: DoctypeToken::default(),
            temp_buf: String::new(),
            pending_tokens: VecDeque::with_capacity(8),
            parse_error_count: 0,
        }
    }

    /// Switches tokenizer state (used by tree builder for RCDATA/RAWTEXT/Script/Plaintext).
    pub const fn set_state(&mut self, state: TokenizerState) {
        self.state = state;
    }

    /// Returns the current tokenizer state.
    #[must_use]
    pub const fn state(&self) -> TokenizerState {
        self.state
    }

    /// Enables or disables `<![CDATA[...]]>` recognition (true when adjusted current node is foreign).
    pub const fn set_allow_cdata(&mut self, allow: bool) {
        self.allow_cdata = allow;
    }

    /// Sets the last start tag name (used by fragment parsing for appropriate end tag matching).
    pub fn set_last_start_tag_name(&mut self, name: Option<String>) {
        self.last_start_tag_name = name;
    }

    /// Total number of WHATWG parse errors observed so far.
    #[must_use]
    pub const fn parse_error_count(&self) -> usize {
        self.parse_error_count
    }

    /// Collects all tokens until [`Token::Eof`] (inclusive).
    #[must_use]
    pub fn tokenize_all(mut self) -> Vec<Token> {
        let mut tokens = Vec::new();
        loop {
            let tok = self.next_token();
            let is_eof = matches!(tok, Token::Eof);
            tokens.push(tok);
            if is_eof {
                break;
            }
        }
        tokens
    }

    /// Advances the state machine and returns the next [`Token`].
    pub fn next_token(&mut self) -> Token {
        loop {
            if let Some(tok) = self.pending_tokens.pop_front() {
                return tok;
            }
            if self.eof_emitted {
                return Token::Eof;
            }
            self.step();
        }
    }

    pub(super) fn remaining(&self) -> &str {
        self.input.get(self.pos..).unwrap_or("")
    }

    pub(super) fn peek_byte(&self) -> Option<u8> {
        self.input.as_bytes().get(self.pos).copied()
    }

    pub(super) fn peek_char(&self) -> Option<char> {
        self.remaining().chars().next()
    }

    pub(super) fn consume_char(&mut self) -> Option<char> {
        let ch = self.peek_char()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    pub(super) fn consume_ascii_byte(&mut self) -> Option<u8> {
        let b = self.peek_byte()?;
        self.pos += 1;
        Some(b)
    }

    pub(super) fn record_error(&mut self) {
        self.parse_error_count += 1;
    }

    pub(super) fn emit(&mut self, token: Token) {
        if matches!(token, Token::Eof) {
            self.eof_emitted = true;
        }
        self.pending_tokens.push_back(token);
    }

    pub(super) fn emit_chars(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(Token::Characters(existing)) = self.pending_tokens.back_mut() {
            existing.push_str(text);
        } else {
            self.pending_tokens
                .push_back(Token::Characters(text.to_owned()));
        }
    }

    pub(super) fn emit_char(&mut self, ch: char) {
        if ch == '\0' {
            self.pending_tokens.push_back(Token::NullChar);
            return;
        }
        if let Some(Token::Characters(existing)) = self.pending_tokens.back_mut() {
            existing.push(ch);
        } else {
            let mut s = String::with_capacity(4);
            s.push(ch);
            self.pending_tokens.push_back(Token::Characters(s));
        }
    }

    pub(super) fn start_new_tag(&mut self, is_end_tag: bool) {
        self.in_attr = false;
        self.current_attr_name.clear();
        self.current_attr_value.clear();
        self.current_tag = Some(TagToken {
            is_end_tag,
            name: String::new(),
            self_closing: false,
            attrs: Vec::new(),
        });
    }

    pub(super) fn start_new_attr(&mut self) {
        self.finish_current_attr();
        self.current_attr_name.clear();
        self.current_attr_value.clear();
        self.in_attr = true;
    }

    pub(super) fn finish_current_attr(&mut self) {
        if !self.in_attr {
            return;
        }
        self.in_attr = false;
        let name = std::mem::take(&mut self.current_attr_name);
        let value = std::mem::take(&mut self.current_attr_value);
        if let Some(tag) = &mut self.current_tag {
            if tag.attrs.iter().any(|existing| existing.name == name) {
                self.parse_error_count += 1;
            } else {
                tag.attrs.push(RawAttribute { name, value });
            }
        }
    }

    pub(super) fn emit_current_tag(&mut self) {
        self.finish_current_attr();
        if let Some(tag) = self.current_tag.take() {
            if tag.is_end_tag {
                if !tag.attrs.is_empty() {
                    self.parse_error_count += 1;
                }
                if tag.self_closing {
                    self.parse_error_count += 1;
                }
            } else {
                self.last_start_tag_name = Some(tag.name.clone());
            }
            self.emit(Token::Tag(tag));
        }
    }

    pub(super) fn is_appropriate_end_tag(&self) -> bool {
        matches!(
            (&self.last_start_tag_name, &self.current_tag),
            (Some(last), Some(cur)) if last == &cur.name
        )
    }

    pub(super) fn emit_current_pi(&mut self) {
        let target = std::mem::take(&mut self.current_pi_target);
        let data = std::mem::take(&mut self.current_pi_data);
        self.emit(Token::ProcessingInstruction { target, data });
    }

    pub(super) fn emit_current_comment(&mut self) {
        let data = std::mem::take(&mut self.current_comment);
        self.emit(Token::Comment(data));
    }

    pub(super) fn emit_current_doctype(&mut self) {
        let dt = std::mem::take(&mut self.current_doctype);
        self.emit(Token::Doctype(dt));
    }

    pub(super) fn consumed_in_attribute(&self) -> bool {
        matches!(
            self.return_state,
            TokenizerState::AttributeValueDoubleQuoted
                | TokenizerState::AttributeValueSingleQuoted
                | TokenizerState::AttributeValueUnquoted
        )
    }

    pub(super) fn push_char_ref_output(&mut self, text: &str) {
        if self.consumed_in_attribute() {
            self.current_attr_value.push_str(text);
        } else {
            self.emit_chars(text);
        }
    }

    pub(super) fn push_char_ref_char(&mut self, ch: char) {
        if self.consumed_in_attribute() {
            self.current_attr_value.push(ch);
        } else {
            self.emit_char(ch);
        }
    }

    /// Consumes a character reference immediately after `&` per WHATWG HTML §13.2.5.72–§13.2.5.80.
    pub(super) fn step_character_reference(&mut self) {
        let in_attr = self.consumed_in_attribute();
        let rest = self.remaining();
        let bytes = rest.as_bytes();
        let Some(&first) = bytes.first() else {
            self.push_char_ref_char('&');
            self.state = self.return_state;
            return;
        };

        if first.is_ascii_alphanumeric() {
            if let Some((consumed, decoded)) = match_named_entity(rest, in_attr) {
                self.pos += consumed;
                self.push_char_ref_output(decoded);
            } else {
                self.push_char_ref_char('&');
            }
            self.state = self.return_state;
            return;
        }

        if first == b'#' {
            self.step_numeric_character_reference();
            self.state = self.return_state;
            return;
        }

        self.push_char_ref_char('&');
        self.state = self.return_state;
    }

    fn step_numeric_character_reference(&mut self) {
        // Consume '#'
        self.pos += 1;
        let bytes = self.remaining().as_bytes();
        let Some(&next) = bytes.first() else {
            self.record_error();
            self.push_char_ref_output("&#");
            return;
        };

        let (is_hex, prefix_char) = if next == b'x' || next == b'X' {
            self.pos += 1;
            (true, Some(char::from(next)))
        } else {
            (false, None)
        };

        let digit_bytes = self.remaining().as_bytes();
        let mut count = 0usize;
        let mut code: u32 = 0;

        for &b in digit_bytes {
            let val = if is_hex {
                hex_digit_value(b)
            } else if b.is_ascii_digit() {
                Some(u32::from(b - b'0'))
            } else {
                None
            };
            let Some(digit) = val else {
                break;
            };
            count += 1;
            let base: u32 = if is_hex { 16 } else { 10 };
            code = code.saturating_mul(base).saturating_add(digit);
            if code > 0x11_0000 {
                code = 0x11_0000;
            }
        }

        if count == 0 {
            self.record_error();
            if let Some(xch) = prefix_char {
                let mut lit = String::with_capacity(3);
                lit.push_str("&#");
                lit.push(xch);
                self.push_char_ref_output(&lit);
            } else {
                self.push_char_ref_output("&#");
            }
            return;
        }

        self.pos += count;
        if self.peek_byte() == Some(b';') {
            self.pos += 1;
        } else {
            self.record_error();
        }

        let decoded = decode_numeric_codepoint(code);
        if code == 0 || code > 0x10_FFFF || (0xD800..=0xDFFF).contains(&code) {
            self.record_error();
        }
        self.push_char_ref_char(decoded);
    }

    /// Scans a contiguous slice of bytes in `self.input` until `stop` returns `true`.
    pub(super) fn scan_while_not(&mut self, stop: impl Fn(u8) -> bool) -> usize {
        let start = self.pos;
        let bytes = self.input.as_bytes();
        while self.pos < bytes.len() && !stop(bytes[self.pos]) {
            self.pos += 1;
        }
        start
    }

    pub(super) fn slice_from(&self, start: usize) -> &str {
        self.input.get(start..self.pos).unwrap_or("")
    }

    /// Checks whether `remaining()` starts with `needle` (ASCII case-insensitive).
    pub(super) fn starts_with_ignore_ascii_case(&self, needle: &str) -> bool {
        let rest = self.remaining().as_bytes();
        let nb = needle.as_bytes();
        rest.len() >= nb.len() && rest[..nb.len()].eq_ignore_ascii_case(nb)
    }
}

/// Normalizes `\r\n` and lone `\r` to `\n` per WHATWG HTML §13.2.3.5.
/// Zero-copy (`Cow::Borrowed`) when input contains no `\r`.
fn normalize_newlines(input: &str) -> Cow<'_, str> {
    if !input.as_bytes().contains(&b'\r') {
        return Cow::Borrowed(input);
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut chunk_start = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            if let Some(chunk) = input.get(chunk_start..i) {
                out.push_str(chunk);
            }
            out.push('\n');
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
            chunk_start = i;
        } else {
            i += 1;
        }
    }
    if let Some(tail) = input.get(chunk_start..) {
        out.push_str(tail);
    }
    Cow::Owned(out)
}

fn hex_digit_value(b: u8) -> Option<u32> {
    match b {
        b'0'..=b'9' => Some(u32::from(b - b'0')),
        b'a'..=b'f' => Some(u32::from(b - b'a') + 10),
        b'A'..=b'F' => Some(u32::from(b - b'A') + 10),
        _ => None,
    }
}

pub(super) const fn is_html_space(b: u8) -> bool {
    matches!(b, b'\t' | b'\n' | 0x0C | b' ')
}
