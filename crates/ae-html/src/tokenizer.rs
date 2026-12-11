//! Spec-exact WHATWG HTML5 §13.2.5 streaming tokenizer with fast byte-slice run scanning.
//!
//! Spec: WHATWG HTML §13.2.3.5 (input preprocessing), §13.2.5 (tokenization).

mod doctype_comment;
mod states;

use std::borrow::Cow;
use std::collections::VecDeque;
use std::fmt;

use crate::entities::{decode_numeric_codepoint, match_named_entity};

/// Stand-in for an unpaired surrogate in the UTF-8 view of a units input.
///
/// Spec: WHATWG HTML §13.2.3 defines the input stream as a sequence of code
/// points, and html5lib-tests models it as UTF-16, so an unpaired surrogate is
/// a code point that a Rust `String` cannot hold. [`Tokenizer::with_state_units`]
/// therefore stores each unpaired surrogate as this noncharacter followed by a
/// private-use scalar naming the unit, and doubles a literal occurrence of this
/// noncharacter so the encoding stays reversible.
const SURROGATE_ESCAPE: char = '\u{FDD1}';

/// First private-use scalar that names one surrogate code unit.
///
/// `SURROGATE_DATA_BASE + (unit - 0xD800)` covers U+E000..U+E7FF, the 2048
/// private-use scalars that name the 2048 surrogate code units.
const SURROGATE_DATA_BASE: u32 = 0xE000;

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

/// Token character data as exact UTF-16 code units.
///
/// Spec: WHATWG HTML §13.2.3 (the input stream is a sequence of code points);
/// html5lib-tests models the stream as UTF-16, so token data can hold an
/// unpaired surrogate. [`UnitsText`] keeps the exact units instead of replacing
/// them with U+FFFD, which a Rust `String` would force.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UnitsText(Vec<u16>);

impl UnitsText {
    /// The exact code units of this character data.
    #[must_use]
    pub fn units(&self) -> &[u16] {
        &self.0
    }

    /// Whether every unit belongs to a well-formed UTF-16 sequence, so
    /// [`Self::to_str_lossy`] is lossless.
    #[must_use]
    pub fn is_well_formed(&self) -> bool {
        String::from_utf16(&self.0).is_ok()
    }

    /// The character data as a Rust string, with each unpaired surrogate
    /// replaced by U+FFFD.
    #[must_use]
    pub fn to_str_lossy(&self) -> String {
        String::from_utf16_lossy(&self.0)
    }
}

impl fmt::Display for UnitsText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&String::from_utf16_lossy(&self.0))
    }
}

/// One raw attribute whose name and value are exact UTF-16 code units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitAttribute {
    /// ASCII-lowercased attribute name.
    pub name: UnitsText,
    /// Decoded attribute value.
    pub value: UnitsText,
}

/// Start or end tag token whose text is exact UTF-16 code units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitTagToken {
    /// `true` for end tags (`</tag>`), `false` for start tags (`<tag>`).
    pub is_end_tag: bool,
    /// ASCII-lowercased tag name.
    pub name: UnitsText,
    /// `true` if terminated with `/>`.
    pub self_closing: bool,
    /// Deduplicated attributes in source order (first wins).
    pub attrs: Vec<UnitAttribute>,
}

/// DOCTYPE token whose identifiers are exact UTF-16 code units.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UnitDoctypeToken {
    /// Lowercased DOCTYPE name, if present.
    pub name: Option<UnitsText>,
    /// Public identifier, if present.
    pub public_id: Option<UnitsText>,
    /// System identifier, if present.
    pub system_id: Option<UnitsText>,
    /// Force-quirks flag.
    pub force_quirks: bool,
}

/// Token whose character data preserves exact UTF-16 code units.
///
/// Mirrors [`Token`]; produced by [`Tokenizer::next_token_units`] and
/// [`Tokenizer::tokenize_all_units`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnitToken {
    /// `<!DOCTYPE ...>` token.
    Doctype(UnitDoctypeToken),
    /// Start or end tag token.
    Tag(UnitTagToken),
    /// Comment token (`<!-- ... -->` or bogus comment).
    Comment(UnitsText),
    /// Processing instruction token (`<?target data>`).
    ProcessingInstruction {
        /// Instruction target.
        target: UnitsText,
        /// Instruction data.
        data: UnitsText,
    },
    /// Contiguous run of non-NUL character data.
    Characters(UnitsText),
    /// Explicit `U+0000` NUL character token emitted in Data or CDATA states.
    NullChar,
    /// End-of-file token.
    Eof,
}

/// One tokenizer parse error: a WHATWG error code and the byte position in the
/// newline-preprocessed input at which the error was detected.
///
/// Spec: WHATWG HTML §13.2.5 error conditions; positions interpret
/// §13.2.3.5 preprocessed input so downstream consumers can derive exact
/// one-based line/column coordinates. A units input (§13.2.3) is viewed through
/// the reversible UTF-8 escape encoding of [`Tokenizer::with_state_units`], and
/// `pos` is a byte position in that view; [`Tokenizer::line_col`] reports the
/// exact unit-based column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenizeError {
    /// WHATWG parse-error code (e.g. `unexpected-null-character`).
    pub code: &'static str,
    /// Byte position in the tokenizer's normalized UTF-8 view where the error
    /// was detected.
    pub pos: usize,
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
const ATTR_ACTIVE: u8 = 1;
const ATTR_DUPLICATE: u8 = 2;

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
    /// Bit 0: an attribute is being accumulated. Bit 1: the current attribute
    /// duplicates one already present on the tag.
    attr_flags: u8,
    current_comment: String,
    current_pi_target: String,
    current_pi_data: String,
    pi_target_end_pos: usize,
    current_doctype: DoctypeToken,
    temp_buf: String,
    pending_tokens: VecDeque<Token>,
    /// End byte position of each pending token, parallel to `pending_tokens`.
    /// Tree-construction parse errors report the end position of the token
    /// being processed per html5lib-tests conventions.
    pending_positions: VecDeque<usize>,
    pending_starts: VecDeque<usize>,
    last_token_end_pos: Option<usize>,
    last_token_start_pos: Option<usize>,
    pub(super) cur_markup_start: Option<usize>,
    parse_error_count: usize,
    errors: Vec<TokenizeError>,
    input_stream_errors: Vec<TokenizeError>,
    /// Whether `input` is the escaped UTF-8 view of a UTF-16 units stream.
    unit_escapes: bool,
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
        let stream_errors = scan_input_stream_errors(&normalized);
        Self::assemble(normalized, initial_state, stream_errors, false)
    }

    /// Creates a tokenizer over exact UTF-16 code units.
    ///
    /// Spec: WHATWG HTML §13.2.3. html5lib-tests models the input stream as
    /// UTF-16, so an unpaired surrogate is a code point the stream may contain.
    /// Feed the units directly so [`Self::next_token_units`] reports the exact
    /// token units and [`Self::merged_errors`] reports
    /// `surrogate-in-input-stream`.
    #[must_use]
    pub fn from_units(units: &[u16]) -> Self {
        Self::with_state_units(units, TokenizerState::Data)
    }

    /// Creates a units tokenizer starting in a specific [`TokenizerState`].
    #[must_use]
    pub fn with_state_units(units: &[u16], initial_state: TokenizerState) -> Self {
        let normalized = normalize_newline_units(units);
        let (input, stream_errors) = encode_units(&normalized);
        Self::assemble(Cow::Owned(input), initial_state, stream_errors, true)
    }

    fn assemble(
        input: Cow<'a, str>,
        initial_state: TokenizerState,
        input_stream_errors: Vec<TokenizeError>,
        unit_escapes: bool,
    ) -> Self {
        Self {
            input,
            pos: 0,
            state: initial_state,
            return_state: TokenizerState::Data,
            allow_cdata: false,
            eof_emitted: false,
            last_start_tag_name: None,
            current_tag: None,
            current_attr_name: String::new(),
            current_attr_value: String::new(),
            attr_flags: 0,
            current_comment: String::new(),
            current_pi_target: String::new(),
            current_pi_data: String::new(),
            pi_target_end_pos: 0,
            current_doctype: DoctypeToken::default(),
            temp_buf: String::new(),
            pending_tokens: VecDeque::with_capacity(8),
            pending_positions: VecDeque::with_capacity(8),
            pending_starts: VecDeque::with_capacity(8),
            last_token_end_pos: None,
            last_token_start_pos: None,
            cur_markup_start: None,
            parse_error_count: 0,
            errors: Vec::new(),
            input_stream_errors,
            unit_escapes,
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

    /// Collects all tokens until [`UnitToken::Eof`] (inclusive), keeping
    /// character data as exact UTF-16 code units.
    #[must_use]
    pub fn tokenize_all_units(mut self) -> Vec<UnitToken> {
        let mut tokens = Vec::new();
        loop {
            let tok = self.next_token_units();
            let is_eof = matches!(tok, UnitToken::Eof);
            tokens.push(tok);
            if is_eof {
                break;
            }
        }
        tokens
    }

    /// Advances the state machine and returns the next token with character data
    /// as exact UTF-16 code units.
    ///
    /// Spec: WHATWG HTML §13.2.3. Works for any input; a units input keeps its
    /// unpaired surrogates while a UTF-8 input becomes its UTF-16 encoding.
    #[must_use]
    pub fn next_token_units(&mut self) -> UnitToken {
        let token = self.next_token();
        self.to_unit_token(token)
    }

    fn to_unit_token(&self, token: Token) -> UnitToken {
        match token {
            Token::Doctype(doctype) => UnitToken::Doctype(UnitDoctypeToken {
                name: doctype.name.map(|text| self.unit_text(&text)),
                public_id: doctype.public_id.map(|text| self.unit_text(&text)),
                system_id: doctype.system_id.map(|text| self.unit_text(&text)),
                force_quirks: doctype.force_quirks,
            }),
            Token::Tag(tag) => UnitToken::Tag(UnitTagToken {
                is_end_tag: tag.is_end_tag,
                name: self.unit_text(&tag.name),
                self_closing: tag.self_closing,
                attrs: tag
                    .attrs
                    .into_iter()
                    .map(|attr| UnitAttribute {
                        name: self.unit_text(&attr.name),
                        value: self.unit_text(&attr.value),
                    })
                    .collect(),
            }),
            Token::Comment(data) => UnitToken::Comment(self.unit_text(&data)),
            Token::ProcessingInstruction { target, data } => UnitToken::ProcessingInstruction {
                target: self.unit_text(&target),
                data: self.unit_text(&data),
            },
            Token::Characters(data) => UnitToken::Characters(self.unit_text(&data)),
            Token::NullChar => UnitToken::NullChar,
            Token::Eof => UnitToken::Eof,
        }
    }

    /// Converts internal token text to exact code units.
    fn unit_text(&self, text: &str) -> UnitsText {
        if !self.unit_escapes || !text.contains(SURROGATE_ESCAPE) {
            return UnitsText(text.encode_utf16().collect());
        }
        UnitsText(decode_units(text))
    }

    /// Advances the state machine and returns the next [`Token`].
    /// End byte position of the most recently returned token, or `None`
    /// before the first token. Tree construction uses this for parse-error
    /// positions per html5lib-tests conventions.
    #[must_use]
    pub fn last_token_end_pos(&self) -> Option<usize> {
        self.last_token_end_pos
    }

    #[must_use]
    pub fn last_token_start_pos(&self) -> Option<usize> {
        self.last_token_start_pos
    }

    /// Splices `text` into the input stream at the current position.
    ///
    /// Spec: WHATWG HTML §13.2.3.5 (insertion point) and §13.2.6.4.8
    /// (`document.write` during script execution re-enters tokenization at the
    /// insertion point, just before the next unconsumed character). The
    /// inserted text passes through newline preprocessing like the original
    /// input; an escaped-units stream additionally doubles a literal escape
    /// noncharacter so the units encoding stays reversible. Recorded error
    /// positions at or before the insertion point are unaffected.
    pub fn insert_at_current_pos(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let normalized = normalize_newlines(text);
        let owned = self.input.to_mut();
        if self.unit_escapes && normalized.contains(SURROGATE_ESCAPE) {
            let doubled = normalized.replace(
                SURROGATE_ESCAPE,
                &format!("{SURROGATE_ESCAPE}{SURROGATE_ESCAPE}"),
            );
            owned.insert_str(self.pos, &doubled);
        } else {
            owned.insert_str(self.pos, &normalized);
        }
    }

    pub fn next_token(&mut self) -> Token {
        loop {
            if let Some(tok) = self.pending_tokens.pop_front() {
                self.last_token_end_pos = self.pending_positions.pop_front();
                self.last_token_start_pos = self.pending_starts.pop_front();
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

    pub(super) fn record_error(&mut self, code: &'static str) {
        self.record_error_at(code, self.pos);
    }

    /// Records a parse error for the single-byte offender consumed immediately
    /// before this call: the error position is the offender's own byte position.
    pub(super) fn record_error_offender(&mut self, code: &'static str) {
        self.record_error_at(code, self.pos.saturating_sub(1));
    }

    /// Records a parse error at an explicit byte position. html5lib fixtures
    /// report consumed offending characters at the character's own position
    /// and end-of-input errors one past the final character.
    pub(super) fn record_error_at(&mut self, code: &'static str, pos: usize) {
        self.parse_error_count += 1;
        self.errors.push(TokenizeError { code, pos });
    }

    /// All parse errors observed so far, in detection order.
    ///
    /// Spec: WHATWG HTML §13.2.5 error conditions.
    #[must_use]
    pub fn errors(&self) -> &[TokenizeError] {
        &self.errors
    }

    /// All parse errors including input-stream control/noncharacter conditions,
    /// merged in input-position order per html5lib-tests expectations.
    ///
    /// Spec: WHATWG HTML §13.2.3.1 (input stream error conditions).
    #[must_use]
    pub fn merged_errors(&self) -> Vec<TokenizeError> {
        // Input-stream conditions precede tokenizer-state errors at equal byte
        // positions: the stream scan observes the character before the state
        // machine consumes it, which is the order html5lib fixtures record.
        let mut all = self.input_stream_errors.clone();
        all.extend(self.errors.iter().cloned());
        all.sort_by_key(|error| error.pos);
        all
    }

    /// Converts a byte position in the normalized input to one-based
    /// (line, column) coordinates per html5lib-tests conventions. Columns
    /// count UTF-16 code units, not scalar values: html5lib-tests models the
    /// input stream as UTF-16, so astral-plane characters occupy two columns.
    /// On a units input an unpaired surrogate occupies one column even though
    /// its escaped UTF-8 view holds two scalars.
    #[must_use]
    pub fn line_col(&self, pos: usize) -> (u64, u64) {
        let mut line = 1u64;
        let mut col = 1u64;
        let mut escape_pending = false;
        for (byte, ch) in self.input.char_indices() {
            if byte >= pos {
                break;
            }
            if ch == '\n' {
                line += 1;
                col = 1;
                escape_pending = false;
                continue;
            }
            if self.unit_escapes && escape_pending {
                // Second scalar of a surrogate or literal-escape sequence: it
                // names part of the single unit already counted.
                escape_pending = false;
                continue;
            }
            if self.unit_escapes && ch == SURROGATE_ESCAPE {
                escape_pending = true;
            }
            col += ch.len_utf16() as u64;
        }
        (line, col)
    }

    pub(super) fn emit(&mut self, token: Token) {
        if matches!(token, Token::Eof) {
            self.eof_emitted = true;
        }
        let start = match &token {
            Token::Tag(_)
            | Token::Doctype(_)
            | Token::Comment(_)
            | Token::ProcessingInstruction { .. } => self.cur_markup_start.unwrap_or(self.pos),
            _ => self.pos,
        };
        self.pending_tokens.push_back(token);
        self.pending_positions.push_back(self.pos);
        self.pending_starts.push_back(start);
    }

    pub(super) fn emit_chars(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(Token::Characters(existing)) = self.pending_tokens.back_mut() {
            existing.push_str(text);
            if let Some(end) = self.pending_positions.back_mut() {
                *end = self.pos;
            }
        } else {
            self.pending_tokens
                .push_back(Token::Characters(text.to_owned()));
            self.pending_positions.push_back(self.pos);
            self.pending_starts.push_back(self.pos);
        }
    }

    pub(super) fn emit_char(&mut self, ch: char) {
        if ch == '\0' {
            self.pending_tokens.push_back(Token::NullChar);
            self.pending_positions.push_back(self.pos);
            self.pending_starts.push_back(self.pos);
            return;
        }
        if let Some(Token::Characters(existing)) = self.pending_tokens.back_mut() {
            existing.push(ch);
            if let Some(end) = self.pending_positions.back_mut() {
                *end = self.pos;
            }
        } else {
            let mut s = String::with_capacity(4);
            s.push(ch);
            self.pending_tokens.push_back(Token::Characters(s));
            self.pending_positions.push_back(self.pos);
            self.pending_starts.push_back(self.pos);
        }
    }

    pub(super) fn start_new_tag(&mut self, is_end_tag: bool) {
        self.attr_flags &= !ATTR_ACTIVE;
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
        self.attr_flags = (self.attr_flags & !ATTR_DUPLICATE) | ATTR_ACTIVE;
    }

    /// Spec: WHATWG HTML §13.2.5.33 — when the parser leaves the attribute
    /// name state and the completed name duplicates an attribute already on
    /// the tag, this is a duplicate-attribute parse error at the position
    /// where the name ended; the duplicate is dropped when the attribute
    /// finishes. html5lib-tests pins both the timing and the position.
    pub(super) fn check_duplicate_attr_name(&mut self) {
        if self.attr_flags & ATTR_ACTIVE == 0 || self.attr_flags & ATTR_DUPLICATE != 0 {
            return;
        }
        if let Some(tag) = &self.current_tag
            && tag
                .attrs
                .iter()
                .any(|existing| existing.name == self.current_attr_name)
        {
            self.attr_flags |= ATTR_DUPLICATE;
            self.record_error("duplicate-attribute");
        }
    }

    pub(super) fn finish_current_attr(&mut self) {
        if self.attr_flags & ATTR_ACTIVE == 0 {
            return;
        }
        self.attr_flags &= !ATTR_ACTIVE;
        let name = std::mem::take(&mut self.current_attr_name);
        let value = std::mem::take(&mut self.current_attr_value);
        let is_duplicate = self.attr_flags & ATTR_DUPLICATE != 0;
        self.attr_flags &= !ATTR_DUPLICATE;
        if let Some(tag) = &mut self.current_tag {
            if is_duplicate {
                // Already reported when the attribute name state was left.
            } else if tag.attrs.iter().any(|existing| existing.name == name) {
                self.record_error("duplicate-attribute");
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
                    // Spec: WHATWG HTML §13.2.5.8 — end tags must not carry
                    // attributes; the attributes are dropped with the token.
                    self.record_error_offender("end-tag-with-attributes");
                }
                if tag.self_closing {
                    // Spec: WHATWG HTML §13.2.5.8 — the self-closing flag on an
                    // end tag is a parse error.
                    self.record_error_offender("end-tag-with-trailing-solidus");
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
                // Spec: WHATWG HTML section 13.2.5.73 — a named reference consumed
                // without its terminating semicolon is a parse error.
                let missing_semicolon = !rest[..consumed].ends_with(';');
                self.pos += consumed;
                if missing_semicolon {
                    // html5lib reports a semicolon-less reference one position past
                    // its final consumed character.
                    self.record_error("missing-semicolon-after-character-reference");
                }
                self.push_char_ref_output(decoded);
            } else {
                // An entity-shaped sequence that terminates with a semicolon yet
                // shares no prefix with any named reference is its own parse
                // error at the semicolon position. When a prefix entity exists
                // (for example `not` inside `&noti;`) the input follows the
                // ambiguous-ampersand path without an error.
                let run_len = rest
                    .as_bytes()
                    .iter()
                    .take_while(|b| b.is_ascii_alphanumeric())
                    .count();
                let has_entity_prefix =
                    (1..=run_len).any(|len| crate::entities::is_exact_named_entity(&rest[..len]));
                if run_len > 0 && rest.as_bytes().get(run_len) == Some(&b';') && !has_entity_prefix
                {
                    self.record_error_at("unknown-named-character-reference", self.pos + run_len);
                }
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
            self.record_error("absence-of-digits-in-numeric-character-reference");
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
            self.record_error("absence-of-digits-in-numeric-character-reference");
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
            self.record_error("missing-semicolon-after-character-reference");
        }

        let decoded = decode_numeric_codepoint(code);
        // Spec: WHATWG HTML section 13.2.5.80 (numeric character reference end
        // state). Each condition is a distinct parse error; the C1 controls that
        // decode through the Windows-1252 table are still control references.
        if code == 0 {
            self.record_error("null-character-reference");
        } else if code > 0x10_FFFF {
            self.record_error("character-reference-outside-unicode-range");
        } else if (0xD800..=0xDFFF).contains(&code) {
            self.record_error("surrogate-character-reference");
        } else if is_html_noncharacter(code) {
            self.record_error("noncharacter-character-reference");
        } else if code == 0x0D
            || (code < 0x20 && !matches!(code, 0x09 | 0x0A | 0x0C | 0x0D | 0x20))
            || (0x7F..=0x9F).contains(&code)
        {
            self.record_error("control-character-reference");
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
/// Scans the newline-preprocessed input for control-character and noncharacter
/// input-stream parse errors per WHATWG HTML §13.2.3.1. NUL is excluded because
/// the data-state machinery reports it as `unexpected-null-character`; line
/// feed, tab, and form feed are ASCII whitespace, and carriage returns never
/// survive preprocessing.
///
/// A UTF-16 units input additionally reports `surrogate-in-input-stream` for
/// every unpaired surrogate; it is handled by [`encode_units`], which knows the
/// exact byte offset of each unit in the escaped UTF-8 view.
fn scan_input_stream_errors(input: &str) -> Vec<TokenizeError> {
    let mut errors = Vec::new();
    for (byte, ch) in input.char_indices() {
        let code = ch as u32;
        // Spec: WHATWG HTML §13.2.3.1 — controls are C0 controls other than ASCII
        // whitespace, plus U+007F DELETE through U+009F inclusive (C1 controls).
        if is_control_in_input_stream(code) {
            errors.push(TokenizeError {
                code: "control-character-in-input-stream",
                pos: byte,
            });
        } else if is_html_noncharacter(code) {
            errors.push(TokenizeError {
                code: "noncharacter-in-input-stream",
                pos: byte,
            });
        }
    }
    errors
}

/// Whether `code` is an input-stream control per WHATWG HTML §13.2.3.1: a C0
/// control other than ASCII whitespace (and NUL, which the tokenizer states
/// report), plus U+007F DELETE through U+009F inclusive.
const fn is_control_in_input_stream(code: u32) -> bool {
    (code < 0x20 && !matches!(code, 0x09 | 0x0A | 0x0C | 0x00)) || (code >= 0x7F && code <= 0x9F)
}

/// Escapes an exact UTF-16 unit stream into a Rust `String` and records its
/// input-stream parse errors per WHATWG HTML §13.2.3.1, positioned in the
/// escaped view.
///
/// Well-formed surrogate pairs become one astral scalar; an unpaired surrogate
/// becomes [`SURROGATE_ESCAPE`] plus a private-use scalar naming the unit, and a
/// literal [`SURROGATE_ESCAPE`] doubles so [`decode_units`] is its inverse.
fn encode_units(units: &[u16]) -> (String, Vec<TokenizeError>) {
    let mut out = String::with_capacity(units.len());
    let mut errors = Vec::new();
    let mut index = 0usize;
    while let Some(&unit) = units.get(index) {
        let start = out.len();
        if let Some(low) = units.get(index + 1).copied()
            && let Some(ch) = scalar_from_surrogate_pair(unit, low)
        {
            // Astral noncharacters (U+1FFFE, U+1FFFF, … U+10FFFE, U+10FFFF)
            // reach this branch only as surrogate pairs, so the scalar test
            // below must run here as well. Spec: WHATWG HTML §13.2.3.1.
            if is_html_noncharacter(u32::from(ch)) {
                errors.push(TokenizeError {
                    code: "noncharacter-in-input-stream",
                    pos: start,
                });
            }
            out.push(ch);
            index += 2;
            continue;
        }
        let code = u32::from(unit);
        if (0xD800..=0xDFFF).contains(&unit) {
            errors.push(TokenizeError {
                code: "surrogate-in-input-stream",
                pos: start,
            });
            out.push(SURROGATE_ESCAPE);
            let data = SURROGATE_DATA_BASE + (code - u32::from(0xD800_u16));
            if let Some(ch) = char::from_u32(data) {
                out.push(ch);
            }
        } else if let Some(ch) = char::from_u32(code) {
            if is_control_in_input_stream(code) {
                errors.push(TokenizeError {
                    code: "control-character-in-input-stream",
                    pos: start,
                });
            } else if is_html_noncharacter(code) {
                errors.push(TokenizeError {
                    code: "noncharacter-in-input-stream",
                    pos: start,
                });
            }
            if ch == SURROGATE_ESCAPE {
                out.push(SURROGATE_ESCAPE);
            }
            out.push(ch);
        }
        index += 1;
    }
    (out, errors)
}

/// The astral scalar for a well-formed surrogate pair, or `None` when `high` and
/// `low` are not a high/low pair.
fn scalar_from_surrogate_pair(high: u16, low: u16) -> Option<char> {
    if !(0xD800..=0xDBFF).contains(&high) || !(0xDC00..=0xDFFF).contains(&low) {
        return None;
    }
    let high = u32::from(high) - u32::from(0xD800_u16);
    let low = u32::from(low) - u32::from(0xDC00_u16);
    char::from_u32(0x1_0000 + (high << 10) + low)
}

/// Inverse of the escape encoding in [`encode_units`]: decodes token text back
/// to exact UTF-16 code units, restoring unpaired surrogates.
fn decode_units(text: &str) -> Vec<u16> {
    let mut units = Vec::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != SURROGATE_ESCAPE {
            push_scalar_units(&mut units, ch);
            continue;
        }
        match chars.next() {
            Some(next) if next == SURROGATE_ESCAPE => units.push(0xFDD1),
            Some(next) => {
                let data = u32::from(next);
                match data.checked_sub(SURROGATE_DATA_BASE) {
                    Some(offset) if offset < 0x800 => {
                        units.push(u16::try_from(offset).map_or(0xD800, |offset| 0xD800 + offset));
                    }
                    _ => {
                        // Not produced by the encoder; keep the introducer.
                        units.push(0xFDD1);
                        push_scalar_units(&mut units, next);
                    }
                }
            }
            None => units.push(0xFDD1),
        }
    }
    units
}

/// Appends the UTF-16 units of `ch`.
fn push_scalar_units(units: &mut Vec<u16>, ch: char) {
    let mut buf = [0u16; 2];
    units.extend_from_slice(ch.encode_utf16(&mut buf));
}

/// Normalizes `\r\n` and lone `\r` to `\n` in UTF-16 code units per WHATWG HTML
/// §13.2.3.5. Zero-copy when the stream contains no carriage return.
fn normalize_newline_units(units: &[u16]) -> Cow<'_, [u16]> {
    if !units.contains(&0x0D) {
        return Cow::Borrowed(units);
    }
    let mut out = Vec::with_capacity(units.len());
    let mut index = 0usize;
    while let Some(&unit) = units.get(index) {
        if unit == 0x0D {
            out.push(0x0A);
            index += if units.get(index + 1) == Some(&0x0A) {
                2
            } else {
                1
            };
        } else {
            out.push(unit);
            index += 1;
        }
    }
    Cow::Owned(out)
}

/// Whether `code` is a Unicode noncharacter per WHATWG HTML section 13.2.5.80:
/// U+FDD0..U+FDEF plus the U+FFFE/U+FFFF pair of every plane.
#[must_use]
pub(crate) const fn is_html_noncharacter(code: u32) -> bool {
    (code >= 0xFDD0 && code <= 0xFDEF) || ((code & 0xFFFE) == 0xFFFE && code <= 0x10_FFFF)
}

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

#[cfg(test)]
mod tests {
    use super::*;

    type Errors = Vec<(&'static str, (u64, u64))>;

    fn run(mut tokenizer: Tokenizer<'_>) -> (Vec<UnitToken>, Errors) {
        let mut tokens = Vec::new();
        loop {
            let token = tokenizer.next_token_units();
            let is_eof = matches!(token, UnitToken::Eof);
            tokens.push(token);
            if is_eof {
                break;
            }
        }
        let errors = tokenizer
            .merged_errors()
            .iter()
            .map(|error| (error.code, tokenizer.line_col(error.pos)))
            .collect();
        (tokens, errors)
    }

    fn units_of(text: &str) -> UnitsText {
        UnitsText(text.encode_utf16().collect())
    }

    #[test]
    fn units_path_keeps_unpaired_surrogates_exactly() {
        let (tokens, errors) = run(Tokenizer::from_units(&[0xDFFF]));
        assert_eq!(
            tokens,
            vec![
                UnitToken::Characters(UnitsText(vec![0xDFFF])),
                UnitToken::Eof,
            ]
        );
        assert_eq!(errors, vec![("surrogate-in-input-stream", (1, 1))]);
    }

    #[test]
    fn units_path_positions_surrogates_in_utf16_columns() {
        let (tokens, errors) = run(Tokenizer::from_units(&[u16::from(b'a'), 0xDFFF]));
        assert_eq!(
            tokens.first(),
            Some(&UnitToken::Characters(UnitsText(vec![
                u16::from(b'a'),
                0xDFFF
            ])))
        );
        assert_eq!(errors, vec![("surrogate-in-input-stream", (1, 2))]);

        let (tokens, errors) = run(Tokenizer::from_units(&[0xD800, u16::from(b'a')]));
        assert_eq!(
            tokens.first(),
            Some(&UnitToken::Characters(UnitsText(vec![
                0xD800,
                u16::from(b'a')
            ])))
        );
        assert_eq!(errors, vec![("surrogate-in-input-stream", (1, 1))]);
    }

    #[test]
    fn units_path_forms_astral_scalars_from_well_formed_pairs() {
        // U+1F600 GRINNING FACE is an ordinary astral scalar; its surrogate
        // pair must round-trip without a stream diagnostic.
        let (tokens, errors) = run(Tokenizer::from_units(&[0xD83D, 0xDE00]));
        assert_eq!(
            tokens,
            vec![
                UnitToken::Characters(UnitsText(vec![0xD83D, 0xDE00])),
                UnitToken::Eof,
            ]
        );
        assert_eq!(errors.len(), 0);
        let text = UnitsText(vec![0xD83D, 0xDE00]);
        assert!(text.is_well_formed());
        assert_eq!(text.to_str_lossy(), "\u{1F600}");
        assert!(!UnitsText(vec![0xDFFF]).is_well_formed());
        assert_eq!(UnitsText(vec![0xDFFF]).to_str_lossy(), "\u{FFFD}");
    }

    #[test]
    fn units_path_escapes_a_literal_escape_scalar_and_keeps_columns() {
        let (tokens, errors) = run(Tokenizer::from_units(&[0xFDD1, 0x0B, u16::from(b'a')]));
        assert_eq!(
            tokens.first(),
            Some(&UnitToken::Characters(UnitsText(vec![
                0xFDD1,
                0x0B,
                u16::from(b'a')
            ])))
        );
        assert_eq!(
            errors,
            vec![
                ("noncharacter-in-input-stream", (1, 1)),
                ("control-character-in-input-stream", (1, 2)),
            ]
        );
    }

    #[test]
    fn units_path_normalizes_newlines_before_scanning() {
        let (tokens, errors) = run(Tokenizer::from_units(&[0x0D, 0x0A, 0x00]));
        assert_eq!(
            tokens,
            vec![
                UnitToken::Characters(UnitsText(vec![0x0A])),
                UnitToken::NullChar,
                UnitToken::Eof,
            ]
        );
        assert_eq!(errors, vec![("unexpected-null-character", (2, 1))]);
    }

    #[test]
    fn units_path_keeps_surrogates_in_tag_and_comment_text() {
        let mut units: Vec<u16> = "<a ".encode_utf16().collect();
        units.push(0xDFFF);
        units.extend("=\"".encode_utf16());
        units.push(0xD800);
        units.extend("\">".encode_utf16());
        let (tokens, errors) = run(Tokenizer::from_units(&units));
        assert_eq!(
            tokens,
            vec![
                UnitToken::Tag(UnitTagToken {
                    is_end_tag: false,
                    name: units_of("a"),
                    self_closing: false,
                    attrs: vec![UnitAttribute {
                        name: UnitsText(vec![0xDFFF]),
                        value: UnitsText(vec![0xD800]),
                    }],
                }),
                UnitToken::Eof,
            ]
        );
        assert_eq!(
            errors,
            vec![
                ("surrogate-in-input-stream", (1, 4)),
                ("surrogate-in-input-stream", (1, 7)),
            ]
        );

        let mut comment: Vec<u16> = "<!--".encode_utf16().collect();
        comment.push(0xDFFF);
        comment.extend("-->".encode_utf16());
        let (tokens, errors) = run(Tokenizer::from_units(&comment));
        assert_eq!(
            tokens,
            vec![UnitToken::Comment(UnitsText(vec![0xDFFF])), UnitToken::Eof,]
        );
        assert_eq!(errors, vec![("surrogate-in-input-stream", (1, 5))]);
    }
}
