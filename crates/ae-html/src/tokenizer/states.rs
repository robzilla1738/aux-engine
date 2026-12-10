//! HTML5 tokenizer data, tag, attribute, RCDATA, RAWTEXT, script, and CDATA states.
//!
//! Spec: WHATWG HTML §13.2.5.1–§13.2.5.42, §13.2.5.69–§13.2.5.71.

use super::{Token, Tokenizer, TokenizerState, is_html_space};

impl Tokenizer<'_> {
    pub(super) fn step(&mut self) {
        match self.state {
            TokenizerState::Data => self.step_data(),
            TokenizerState::Rcdata => self.step_rcdata(),
            TokenizerState::Rawtext => self.step_rawtext(),
            TokenizerState::ScriptData => self.step_script_data(),
            TokenizerState::Plaintext => self.step_plaintext(),
            TokenizerState::TagOpen => self.step_tag_open(),
            TokenizerState::EndTagOpen => self.step_end_tag_open(),
            TokenizerState::TagName => self.step_tag_name(),
            TokenizerState::RcdataLessThanSign
            | TokenizerState::RawtextLessThanSign
            | TokenizerState::ScriptDataLessThanSign => self.step_raw_less_than(),
            TokenizerState::RcdataEndTagOpen
            | TokenizerState::RawtextEndTagOpen
            | TokenizerState::ScriptDataEndTagOpen
            | TokenizerState::ScriptDataEscapedEndTagOpen => self.step_raw_end_tag_open(),
            TokenizerState::RcdataEndTagName
            | TokenizerState::RawtextEndTagName
            | TokenizerState::ScriptDataEndTagName
            | TokenizerState::ScriptDataEscapedEndTagName => self.step_raw_end_tag_name(),
            TokenizerState::ScriptDataEscapeStart
            | TokenizerState::ScriptDataEscapeStartDash
            | TokenizerState::ScriptDataEscaped
            | TokenizerState::ScriptDataEscapedDash
            | TokenizerState::ScriptDataEscapedDashDash
            | TokenizerState::ScriptDataEscapedLessThanSign
            | TokenizerState::ScriptDataDoubleEscapeStart
            | TokenizerState::ScriptDataDoubleEscaped
            | TokenizerState::ScriptDataDoubleEscapedDash
            | TokenizerState::ScriptDataDoubleEscapedDashDash
            | TokenizerState::ScriptDataDoubleEscapedLessThanSign
            | TokenizerState::ScriptDataDoubleEscapeEnd => self.step_script_escaped(),
            TokenizerState::BeforeAttributeName
            | TokenizerState::AttributeName
            | TokenizerState::AfterAttributeName
            | TokenizerState::BeforeAttributeValue
            | TokenizerState::AttributeValueDoubleQuoted
            | TokenizerState::AttributeValueSingleQuoted
            | TokenizerState::AttributeValueUnquoted
            | TokenizerState::AfterAttributeValueQuoted
            | TokenizerState::SelfClosingStartTag => self.step_attribute_states(),
            TokenizerState::MarkupDeclarationOpen => self.step_markup_declaration_open(),
            TokenizerState::BogusComment
            | TokenizerState::CommentStart
            | TokenizerState::CommentStartDash
            | TokenizerState::Comment
            | TokenizerState::CommentLessThanSign
            | TokenizerState::CommentLessThanSignBang
            | TokenizerState::CommentLessThanSignBangDash
            | TokenizerState::CommentLessThanSignBangDashDash
            | TokenizerState::CommentEndDash
            | TokenizerState::CommentEnd
            | TokenizerState::CommentEndBang => self.step_comment_states(),
            TokenizerState::Doctype
            | TokenizerState::BeforeDoctypeName
            | TokenizerState::DoctypeName
            | TokenizerState::AfterDoctypeName
            | TokenizerState::AfterDoctypePublicKeyword
            | TokenizerState::BeforeDoctypePublicIdentifier
            | TokenizerState::DoctypePublicIdentifierDoubleQuoted
            | TokenizerState::DoctypePublicIdentifierSingleQuoted
            | TokenizerState::AfterDoctypePublicIdentifier
            | TokenizerState::BetweenDoctypePublicAndSystemIdentifiers
            | TokenizerState::AfterDoctypeSystemKeyword
            | TokenizerState::BeforeDoctypeSystemIdentifier
            | TokenizerState::DoctypeSystemIdentifierDoubleQuoted
            | TokenizerState::DoctypeSystemIdentifierSingleQuoted
            | TokenizerState::AfterDoctypeSystemIdentifier
            | TokenizerState::BogusDoctype => self.step_doctype_states(),
            TokenizerState::CdataSection
            | TokenizerState::CdataSectionBracket
            | TokenizerState::CdataSectionEnd => self.step_cdata_states(),
            TokenizerState::ProcessingInstructionOpen
            | TokenizerState::ProcessingInstructionTarget
            | TokenizerState::AfterProcessingInstructionTarget
            | TokenizerState::ProcessingInstructionData
            | TokenizerState::ProcessingInstructionQuestionable => {
                self.step_processing_instruction_states();
            }
            TokenizerState::CharacterReference => self.step_character_reference(),
        }
    }

    /// Spec: WHATWG HTML §13.2.5.1 (Data state).
    fn step_data(&mut self) {
        let start = self.scan_while_not(|b| matches!(b, b'<' | b'&' | b'\0'));
        if self.pos > start {
            let chunk = self.slice_from(start).to_owned();
            self.emit_chars(&chunk);
            return;
        }
        match self.peek_byte() {
            None => self.emit(Token::Eof),
            Some(b'&') => {
                self.pos += 1;
                self.return_state = TokenizerState::Data;
                self.state = TokenizerState::CharacterReference;
            }
            Some(b'<') => {
                self.pos += 1;
                self.cur_markup_start = Some(self.pos - 1);
                self.state = TokenizerState::TagOpen;
            }
            Some(b'\0') => {
                self.pos += 1;
                self.record_error_offender("unexpected-null-character");
                self.emit(Token::NullChar);
            }
            Some(_) => {
                if let Some(ch) = self.consume_char() {
                    self.emit_char(ch);
                }
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.5.2 (RCDATA state).
    fn step_rcdata(&mut self) {
        let start = self.scan_while_not(|b| matches!(b, b'<' | b'&' | b'\0'));
        if self.pos > start {
            let chunk = self.slice_from(start).to_owned();
            self.emit_chars(&chunk);
            return;
        }
        match self.peek_byte() {
            None => self.emit(Token::Eof),
            Some(b'&') => {
                self.pos += 1;
                self.return_state = TokenizerState::Rcdata;
                self.state = TokenizerState::CharacterReference;
            }
            Some(b'<') => {
                self.pos += 1;
                self.cur_markup_start = Some(self.pos - 1);
                self.state = TokenizerState::RcdataLessThanSign;
            }
            Some(b'\0') => {
                self.pos += 1;
                self.record_error_offender("unexpected-null-character");
                self.emit_char('\u{FFFD}');
            }
            Some(_) => {
                if let Some(ch) = self.consume_char() {
                    self.emit_char(ch);
                }
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.5.3 (RAWTEXT state).
    fn step_rawtext(&mut self) {
        let start = self.scan_while_not(|b| matches!(b, b'<' | b'\0'));
        if self.pos > start {
            let chunk = self.slice_from(start).to_owned();
            self.emit_chars(&chunk);
            return;
        }
        match self.peek_byte() {
            None => self.emit(Token::Eof),
            Some(b'<') => {
                self.pos += 1;
                self.cur_markup_start = Some(self.pos - 1);
                self.state = TokenizerState::RawtextLessThanSign;
            }
            Some(b'\0') => {
                self.pos += 1;
                self.record_error_offender("unexpected-null-character");
                self.emit_char('\u{FFFD}');
            }
            Some(_) => {
                if let Some(ch) = self.consume_char() {
                    self.emit_char(ch);
                }
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.5.4 (Script data state).
    fn step_script_data(&mut self) {
        let start = self.scan_while_not(|b| matches!(b, b'<' | b'\0'));
        if self.pos > start {
            let chunk = self.slice_from(start).to_owned();
            self.emit_chars(&chunk);
            return;
        }
        match self.peek_byte() {
            None => self.emit(Token::Eof),
            Some(b'<') => {
                self.pos += 1;
                self.cur_markup_start = Some(self.pos - 1);
                self.state = TokenizerState::ScriptDataLessThanSign;
            }
            Some(b'\0') => {
                self.pos += 1;
                self.record_error_offender("unexpected-null-character");
                self.emit_char('\u{FFFD}');
            }
            Some(_) => {
                if let Some(ch) = self.consume_char() {
                    self.emit_char(ch);
                }
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.5.5 (PLAINTEXT state).
    fn step_plaintext(&mut self) {
        let start = self.scan_while_not(|b| b == b'\0');
        if self.pos > start {
            let chunk = self.slice_from(start).to_owned();
            self.emit_chars(&chunk);
            return;
        }
        match self.peek_byte() {
            None => self.emit(Token::Eof),
            Some(b'\0') => {
                self.pos += 1;
                self.record_error_offender("unexpected-null-character");
                self.emit_char('\u{FFFD}');
            }
            Some(_) => {
                if let Some(ch) = self.consume_char() {
                    self.emit_char(ch);
                }
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.5.6 (Tag open state).
    fn step_tag_open(&mut self) {
        match self.peek_byte() {
            Some(b'!') => {
                self.pos += 1;
                self.state = TokenizerState::MarkupDeclarationOpen;
            }
            Some(b'/') => {
                self.pos += 1;
                self.state = TokenizerState::EndTagOpen;
            }
            Some(b) if b.is_ascii_alphabetic() => {
                self.start_new_tag(false);
                self.state = TokenizerState::TagName;
            }
            Some(b'?') => {
                self.pos += 1;
                self.temp_buf.clear();
                self.state = TokenizerState::ProcessingInstructionOpen;
            }
            None => {
                self.record_error("eof-before-tag-name");
                self.emit_char('<');
                self.emit(Token::Eof);
            }
            Some(_) => {
                self.record_error("invalid-first-character-of-tag-name");
                self.emit_char('<');
                self.state = TokenizerState::Data;
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.5.7 (End tag open state).
    fn step_end_tag_open(&mut self) {
        match self.peek_byte() {
            Some(b) if b.is_ascii_alphabetic() => {
                self.start_new_tag(true);
                self.state = TokenizerState::TagName;
            }
            Some(b'>') => {
                self.pos += 1;
                self.record_error_offender("missing-end-tag-name");
                self.state = TokenizerState::Data;
            }
            None => {
                self.record_error("eof-before-tag-name");
                self.emit_chars("</");
                self.emit(Token::Eof);
            }
            Some(_) => {
                self.record_error("invalid-first-character-of-tag-name");
                self.current_comment.clear();
                self.state = TokenizerState::BogusComment;
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.5.8 (Tag name state).
    fn step_tag_name(&mut self) {
        let start = self.scan_while_not(|b| {
            is_html_space(b) || matches!(b, b'/' | b'>' | b'\0') || b.is_ascii_uppercase()
        });
        if self.pos > start {
            let chunk = self.slice_from(start).to_owned();
            if let Some(tag) = &mut self.current_tag {
                tag.name.push_str(&chunk);
            }
            return;
        }
        match self.peek_byte() {
            Some(b) if is_html_space(b) => {
                self.pos += 1;
                self.state = TokenizerState::BeforeAttributeName;
            }
            Some(b'/') => {
                self.pos += 1;
                self.state = TokenizerState::SelfClosingStartTag;
            }
            Some(b'>') => {
                self.pos += 1;
                self.state = TokenizerState::Data;
                self.emit_current_tag();
            }
            Some(b) if b.is_ascii_uppercase() => {
                self.pos += 1;
                if let Some(tag) = &mut self.current_tag {
                    tag.name.push(char::from(b.to_ascii_lowercase()));
                }
            }
            Some(b'\0') => {
                self.pos += 1;
                self.record_error_offender("unexpected-null-character");
                if let Some(tag) = &mut self.current_tag {
                    tag.name.push('\u{FFFD}');
                }
            }
            None => {
                self.record_error("eof-in-tag");
                self.emit(Token::Eof);
            }
            Some(_) => {
                if let Some(ch) = self.consume_char()
                    && let Some(tag) = &mut self.current_tag
                {
                    tag.name.push(ch);
                }
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.5.9, §13.2.5.12, §13.2.5.15.
    fn step_raw_less_than(&mut self) {
        match (self.state, self.peek_byte()) {
            (TokenizerState::RcdataLessThanSign, Some(b'/')) => {
                self.pos += 1;
                self.temp_buf.clear();
                self.state = TokenizerState::RcdataEndTagOpen;
            }
            (TokenizerState::RcdataLessThanSign, _) => {
                self.emit_char('<');
                self.state = TokenizerState::Rcdata;
            }
            (TokenizerState::RawtextLessThanSign, Some(b'/')) => {
                self.pos += 1;
                self.temp_buf.clear();
                self.state = TokenizerState::RawtextEndTagOpen;
            }
            (TokenizerState::RawtextLessThanSign, _) => {
                self.emit_char('<');
                self.state = TokenizerState::Rawtext;
            }
            (TokenizerState::ScriptDataLessThanSign, Some(b'/')) => {
                self.pos += 1;
                self.temp_buf.clear();
                self.state = TokenizerState::ScriptDataEndTagOpen;
            }
            (TokenizerState::ScriptDataLessThanSign, Some(b'!')) => {
                self.pos += 1;
                self.emit_chars("<!");
                self.state = TokenizerState::ScriptDataEscapeStart;
            }
            _ => {
                self.emit_char('<');
                self.state = TokenizerState::ScriptData;
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.5.10, §13.2.5.13, §13.2.5.16, §13.2.5.24.
    fn step_raw_end_tag_open(&mut self) {
        let (next_name_state, fallback_state) = match self.state {
            TokenizerState::RcdataEndTagOpen => {
                (TokenizerState::RcdataEndTagName, TokenizerState::Rcdata)
            }
            TokenizerState::RawtextEndTagOpen => {
                (TokenizerState::RawtextEndTagName, TokenizerState::Rawtext)
            }
            TokenizerState::ScriptDataEndTagOpen => (
                TokenizerState::ScriptDataEndTagName,
                TokenizerState::ScriptData,
            ),
            _ => (
                TokenizerState::ScriptDataEscapedEndTagName,
                TokenizerState::ScriptDataEscaped,
            ),
        };
        if let Some(b) = self.peek_byte()
            && b.is_ascii_alphabetic()
        {
            self.start_new_tag(true);
            self.state = next_name_state;
        } else {
            self.emit_chars("</");
            self.state = fallback_state;
        }
    }

    /// Spec: WHATWG HTML §13.2.5.11, §13.2.5.14, §13.2.5.17, §13.2.5.25.
    fn step_raw_end_tag_name(&mut self) {
        let fallback_state = match self.state {
            TokenizerState::RcdataEndTagName => TokenizerState::Rcdata,
            TokenizerState::RawtextEndTagName => TokenizerState::Rawtext,
            TokenizerState::ScriptDataEndTagName => TokenizerState::ScriptData,
            _ => TokenizerState::ScriptDataEscaped,
        };
        match self.peek_byte() {
            Some(b) if is_html_space(b) && self.is_appropriate_end_tag() => {
                self.pos += 1;
                self.state = TokenizerState::BeforeAttributeName;
            }
            Some(b'/') if self.is_appropriate_end_tag() => {
                self.pos += 1;
                self.state = TokenizerState::SelfClosingStartTag;
            }
            Some(b'>') if self.is_appropriate_end_tag() => {
                self.pos += 1;
                self.state = TokenizerState::Data;
                self.emit_current_tag();
            }
            Some(b) if b.is_ascii_alphabetic() => {
                self.pos += 1;
                if let Some(tag) = &mut self.current_tag {
                    tag.name.push(char::from(b.to_ascii_lowercase()));
                }
                self.temp_buf.push(char::from(b));
            }
            _ => {
                self.current_tag = None;
                let buf = std::mem::take(&mut self.temp_buf);
                self.emit_chars("</");
                self.emit_chars(&buf);
                self.state = fallback_state;
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.5.18–§13.2.5.31 (Script data escaped / double-escaped states).
    fn step_script_escaped(&mut self) {
        match self.state {
            TokenizerState::ScriptDataEscapeStart => {
                if self.peek_byte() == Some(b'-') {
                    self.pos += 1;
                    self.emit_char('-');
                    self.state = TokenizerState::ScriptDataEscapeStartDash;
                } else {
                    self.state = TokenizerState::ScriptData;
                }
            }
            TokenizerState::ScriptDataEscapeStartDash => {
                if self.peek_byte() == Some(b'-') {
                    self.pos += 1;
                    self.emit_char('-');
                    self.state = TokenizerState::ScriptDataEscapedDashDash;
                } else {
                    self.state = TokenizerState::ScriptData;
                }
            }
            TokenizerState::ScriptDataEscaped => self.step_script_escaped_body(false),
            TokenizerState::ScriptDataDoubleEscaped => self.step_script_escaped_body(true),
            TokenizerState::ScriptDataEscapedDash => self.step_script_escaped_dash(false),
            TokenizerState::ScriptDataDoubleEscapedDash => self.step_script_escaped_dash(true),
            TokenizerState::ScriptDataEscapedDashDash => self.step_script_escaped_dash_dash(false),
            TokenizerState::ScriptDataDoubleEscapedDashDash => {
                self.step_script_escaped_dash_dash(true);
            }
            TokenizerState::ScriptDataEscapedLessThanSign => match self.peek_byte() {
                Some(b'/') => {
                    self.pos += 1;
                    self.temp_buf.clear();
                    self.state = TokenizerState::ScriptDataEscapedEndTagOpen;
                }
                Some(b) if b.is_ascii_alphabetic() => {
                    self.temp_buf.clear();
                    self.emit_char('<');
                    self.state = TokenizerState::ScriptDataDoubleEscapeStart;
                }
                _ => {
                    self.emit_char('<');
                    self.state = TokenizerState::ScriptDataEscaped;
                }
            },
            TokenizerState::ScriptDataDoubleEscapedLessThanSign => {
                if self.peek_byte() == Some(b'/') {
                    self.pos += 1;
                    self.temp_buf.clear();
                    self.emit_char('/');
                    self.state = TokenizerState::ScriptDataDoubleEscapeEnd;
                } else {
                    self.state = TokenizerState::ScriptDataDoubleEscaped;
                }
            }
            TokenizerState::ScriptDataDoubleEscapeStart => self.step_script_double_escape_boundary(
                TokenizerState::ScriptDataDoubleEscaped,
                TokenizerState::ScriptDataEscaped,
            ),
            TokenizerState::ScriptDataDoubleEscapeEnd => self.step_script_double_escape_boundary(
                TokenizerState::ScriptDataEscaped,
                TokenizerState::ScriptDataDoubleEscaped,
            ),
            _ => {}
        }
    }

    fn step_script_escaped_body(&mut self, double: bool) {
        let start = self.scan_while_not(|b| matches!(b, b'-' | b'<' | b'\0'));
        if self.pos > start {
            let chunk = self.slice_from(start).to_owned();
            self.emit_chars(&chunk);
            return;
        }
        match self.peek_byte() {
            Some(b'-') => {
                self.pos += 1;
                self.emit_char('-');
                self.state = if double {
                    TokenizerState::ScriptDataDoubleEscapedDash
                } else {
                    TokenizerState::ScriptDataEscapedDash
                };
            }
            Some(b'<') => {
                self.pos += 1;
                if double {
                    self.emit_char('<');
                    self.state = TokenizerState::ScriptDataDoubleEscapedLessThanSign;
                } else {
                    self.state = TokenizerState::ScriptDataEscapedLessThanSign;
                }
            }
            Some(b'\0') => {
                self.pos += 1;
                self.record_error_offender("unexpected-null-character");
                self.emit_char('\u{FFFD}');
            }
            None => {
                self.record_error("eof-in-script-html-comment-like-text");
                self.emit(Token::Eof);
            }
            Some(_) => {
                if let Some(ch) = self.consume_char() {
                    self.emit_char(ch);
                }
            }
        }
    }

    fn step_script_escaped_dash(&mut self, double: bool) {
        let base = if double {
            TokenizerState::ScriptDataDoubleEscaped
        } else {
            TokenizerState::ScriptDataEscaped
        };
        match self.peek_byte() {
            Some(b'-') => {
                self.pos += 1;
                self.emit_char('-');
                self.state = if double {
                    TokenizerState::ScriptDataDoubleEscapedDashDash
                } else {
                    TokenizerState::ScriptDataEscapedDashDash
                };
            }
            Some(b'<') => {
                self.pos += 1;
                if double {
                    self.emit_char('<');
                    self.state = TokenizerState::ScriptDataDoubleEscapedLessThanSign;
                } else {
                    self.state = TokenizerState::ScriptDataEscapedLessThanSign;
                }
            }
            Some(b'\0') => {
                self.pos += 1;
                self.record_error_offender("unexpected-null-character");
                self.emit_char('\u{FFFD}');
                self.state = base;
            }
            None => {
                self.record_error("eof-in-script-html-comment-like-text");
                self.emit(Token::Eof);
            }
            Some(_) => {
                if let Some(ch) = self.consume_char() {
                    self.emit_char(ch);
                }
                self.state = base;
            }
        }
    }

    fn step_script_escaped_dash_dash(&mut self, double: bool) {
        let base = if double {
            TokenizerState::ScriptDataDoubleEscaped
        } else {
            TokenizerState::ScriptDataEscaped
        };
        match self.peek_byte() {
            Some(b'-') => {
                self.pos += 1;
                self.emit_char('-');
            }
            Some(b'<') => {
                self.pos += 1;
                if double {
                    self.emit_char('<');
                    self.state = TokenizerState::ScriptDataDoubleEscapedLessThanSign;
                } else {
                    self.state = TokenizerState::ScriptDataEscapedLessThanSign;
                }
            }
            Some(b'>') => {
                self.pos += 1;
                self.emit_char('>');
                self.state = TokenizerState::ScriptData;
            }
            Some(b'\0') => {
                self.pos += 1;
                self.record_error_offender("unexpected-null-character");
                self.emit_char('\u{FFFD}');
                self.state = base;
            }
            None => {
                self.record_error("eof-in-script-html-comment-like-text");
                self.emit(Token::Eof);
            }
            Some(_) => {
                if let Some(ch) = self.consume_char() {
                    self.emit_char(ch);
                }
                self.state = base;
            }
        }
    }

    fn step_script_double_escape_boundary(
        &mut self,
        if_script: TokenizerState,
        else_state: TokenizerState,
    ) {
        match self.peek_byte() {
            Some(b) if is_html_space(b) || matches!(b, b'/' | b'>') => {
                self.pos += 1;
                self.emit_char(char::from(b));
                self.state = if self.temp_buf == "script" {
                    if_script
                } else {
                    else_state
                };
            }
            Some(b) if b.is_ascii_alphabetic() => {
                self.pos += 1;
                self.temp_buf.push(char::from(b.to_ascii_lowercase()));
                self.emit_char(char::from(b));
            }
            _ => {
                self.state = else_state;
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.5.32–§13.2.5.40 (Attribute & self-closing states).
    fn step_attribute_states(&mut self) {
        match self.state {
            TokenizerState::BeforeAttributeName => self.step_before_attr_name(),
            TokenizerState::AttributeName => self.step_attr_name(),
            TokenizerState::AfterAttributeName => self.step_after_attr_name(),
            TokenizerState::BeforeAttributeValue => self.step_before_attr_value(),
            TokenizerState::AttributeValueDoubleQuoted => self.step_attr_value_quoted(b'"'),
            TokenizerState::AttributeValueSingleQuoted => self.step_attr_value_quoted(b'\''),
            TokenizerState::AttributeValueUnquoted => self.step_attr_value_unquoted(),
            TokenizerState::AfterAttributeValueQuoted => self.step_after_attr_value_quoted(),
            TokenizerState::SelfClosingStartTag => self.step_self_closing_start_tag(),
            _ => {}
        }
    }

    fn step_before_attr_name(&mut self) {
        while let Some(b) = self.peek_byte()
            && is_html_space(b)
        {
            self.pos += 1;
        }
        match self.peek_byte() {
            Some(b'/' | b'>') | None => self.state = TokenizerState::AfterAttributeName,
            Some(b'=') => {
                self.pos += 1;
                self.record_error_offender("unexpected-equals-sign-before-attribute-name");
                self.start_new_attr();
                self.current_attr_name.push('=');
                self.state = TokenizerState::AttributeName;
            }
            Some(_) => {
                self.start_new_attr();
                self.state = TokenizerState::AttributeName;
            }
        }
    }

    fn step_attr_name(&mut self) {
        let start = self.scan_while_not(|b| {
            is_html_space(b)
                || matches!(b, b'/' | b'>' | b'=' | b'\0' | b'"' | b'\'' | b'<')
                || b.is_ascii_uppercase()
        });
        if self.pos > start {
            let chunk = self.slice_from(start).to_owned();
            self.current_attr_name.push_str(&chunk);
            return;
        }
        match self.peek_byte() {
            Some(b) if is_html_space(b) || matches!(b, b'/' | b'>') => {
                self.check_duplicate_attr_name();
                self.state = TokenizerState::AfterAttributeName;
            }
            None => self.state = TokenizerState::AfterAttributeName,
            Some(b'=') => {
                self.check_duplicate_attr_name();
                self.pos += 1;
                self.state = TokenizerState::BeforeAttributeValue;
            }
            Some(b) if b.is_ascii_uppercase() => {
                self.pos += 1;
                self.current_attr_name
                    .push(char::from(b.to_ascii_lowercase()));
            }
            Some(b'\0') => {
                self.pos += 1;
                self.record_error_offender("unexpected-null-character");
                self.current_attr_name.push('\u{FFFD}');
            }
            Some(b'"' | b'\'' | b'<') => {
                if let Some(b) = self.consume_ascii_byte() {
                    self.record_error_offender("unexpected-character-in-attribute-name");
                    self.current_attr_name.push(char::from(b));
                }
            }
            Some(_) => {
                if let Some(ch) = self.consume_char() {
                    self.current_attr_name.push(ch);
                }
            }
        }
    }

    fn step_after_attr_name(&mut self) {
        while let Some(b) = self.peek_byte()
            && is_html_space(b)
        {
            self.pos += 1;
        }
        match self.peek_byte() {
            Some(b'/') => {
                self.pos += 1;
                self.state = TokenizerState::SelfClosingStartTag;
            }
            Some(b'=') => {
                self.pos += 1;
                self.state = TokenizerState::BeforeAttributeValue;
            }
            Some(b'>') => {
                self.pos += 1;
                self.state = TokenizerState::Data;
                self.emit_current_tag();
            }
            None => {
                self.record_error("eof-in-tag");
                self.emit(Token::Eof);
            }
            Some(_) => {
                self.start_new_attr();
                self.state = TokenizerState::AttributeName;
            }
        }
    }

    fn step_before_attr_value(&mut self) {
        while let Some(b) = self.peek_byte()
            && is_html_space(b)
        {
            self.pos += 1;
        }
        match self.peek_byte() {
            Some(b'"') => {
                self.pos += 1;
                self.state = TokenizerState::AttributeValueDoubleQuoted;
            }
            Some(b'\'') => {
                self.pos += 1;
                self.state = TokenizerState::AttributeValueSingleQuoted;
            }
            Some(b'>') => {
                self.pos += 1;
                self.record_error_offender("missing-attribute-value");
                self.state = TokenizerState::Data;
                self.emit_current_tag();
            }
            _ => {
                self.state = TokenizerState::AttributeValueUnquoted;
            }
        }
    }

    fn step_attr_value_quoted(&mut self, quote: u8) {
        let start = self.scan_while_not(|b| b == quote || b == b'&' || b == b'\0');
        if self.pos > start {
            let chunk = self.slice_from(start).to_owned();
            self.current_attr_value.push_str(&chunk);
            return;
        }
        match self.peek_byte() {
            Some(b) if b == quote => {
                self.pos += 1;
                self.state = TokenizerState::AfterAttributeValueQuoted;
            }
            Some(b'&') => {
                self.pos += 1;
                self.return_state = self.state;
                self.state = TokenizerState::CharacterReference;
            }
            Some(b'\0') => {
                self.pos += 1;
                self.record_error_offender("unexpected-null-character");
                self.current_attr_value.push('\u{FFFD}');
            }
            None => {
                self.record_error("eof-in-tag");
                self.emit(Token::Eof);
            }
            Some(_) => {
                if let Some(ch) = self.consume_char() {
                    self.current_attr_value.push(ch);
                }
            }
        }
    }

    fn step_attr_value_unquoted(&mut self) {
        let start = self.scan_while_not(|b| {
            is_html_space(b) || matches!(b, b'&' | b'>' | b'\0' | b'"' | b'\'' | b'<' | b'=' | b'`')
        });
        if self.pos > start {
            let chunk = self.slice_from(start).to_owned();
            self.current_attr_value.push_str(&chunk);
            return;
        }
        match self.peek_byte() {
            Some(b) if is_html_space(b) => {
                self.pos += 1;
                self.state = TokenizerState::BeforeAttributeName;
            }
            Some(b'&') => {
                self.pos += 1;
                self.return_state = TokenizerState::AttributeValueUnquoted;
                self.state = TokenizerState::CharacterReference;
            }
            Some(b'>') => {
                self.pos += 1;
                self.state = TokenizerState::Data;
                self.emit_current_tag();
            }
            Some(b'\0') => {
                self.pos += 1;
                self.record_error_offender("unexpected-null-character");
                self.current_attr_value.push('\u{FFFD}');
            }
            Some(b'"' | b'\'' | b'<' | b'=' | b'`') => {
                if let Some(b) = self.consume_ascii_byte() {
                    self.record_error_offender("unexpected-character-in-unquoted-attribute-value");
                    self.current_attr_value.push(char::from(b));
                }
            }
            None => {
                self.record_error("eof-in-tag");
                self.emit(Token::Eof);
            }
            Some(_) => {
                if let Some(ch) = self.consume_char() {
                    self.current_attr_value.push(ch);
                }
            }
        }
    }

    fn step_after_attr_value_quoted(&mut self) {
        match self.peek_byte() {
            Some(b) if is_html_space(b) => {
                self.pos += 1;
                self.state = TokenizerState::BeforeAttributeName;
            }
            Some(b'/') => {
                self.pos += 1;
                self.state = TokenizerState::SelfClosingStartTag;
            }
            Some(b'>') => {
                self.pos += 1;
                self.state = TokenizerState::Data;
                self.emit_current_tag();
            }
            None => {
                self.record_error("eof-in-tag");
                self.emit(Token::Eof);
            }
            Some(_) => {
                self.record_error("missing-whitespace-between-attributes");
                self.state = TokenizerState::BeforeAttributeName;
            }
        }
    }

    fn step_self_closing_start_tag(&mut self) {
        match self.peek_byte() {
            Some(b'>') => {
                self.pos += 1;
                if let Some(tag) = &mut self.current_tag {
                    tag.self_closing = true;
                }
                self.state = TokenizerState::Data;
                self.emit_current_tag();
            }
            None => {
                self.record_error("eof-in-tag");
                self.emit(Token::Eof);
            }
            Some(_) => {
                self.record_error("unexpected-solidus-in-tag");
                self.state = TokenizerState::BeforeAttributeName;
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.5.42 (Markup declaration open state).
    fn step_markup_declaration_open(&mut self) {
        if self.remaining().starts_with("--") {
            self.pos += 2;
            self.current_comment.clear();
            self.state = TokenizerState::CommentStart;
        } else if self.starts_with_ignore_ascii_case("doctype") {
            self.pos += 7;
            self.state = TokenizerState::Doctype;
        } else if self.remaining().starts_with("[CDATA[") {
            self.pos += 7;
            if self.allow_cdata {
                self.state = TokenizerState::CdataSection;
            } else {
                self.record_error_offender("cdata-in-html-content");
                self.current_comment.clear();
                self.current_comment.push_str("[CDATA[");
                self.state = TokenizerState::BogusComment;
            }
        } else {
            self.record_error("incorrectly-opened-comment");
            self.current_comment.clear();
            self.state = TokenizerState::BogusComment;
        }
    }

    /// Spec: WHATWG HTML §13.2.5.69–§13.2.5.71 (CDATA section states).
    fn step_cdata_states(&mut self) {
        match self.state {
            TokenizerState::CdataSection => {
                let start = self.scan_while_not(|b| matches!(b, b']' | b'\0'));
                if self.pos > start {
                    let chunk = self.slice_from(start).to_owned();
                    self.emit_chars(&chunk);
                    return;
                }
                match self.peek_byte() {
                    Some(b']') => {
                        self.pos += 1;
                        self.state = TokenizerState::CdataSectionBracket;
                    }
                    Some(b'\0') => {
                        self.pos += 1;
                        // Spec: WHATWG HTML §13.2.6.5 (a U+0000 NULL character token in
                        // foreign content is an `unexpected-null-character` parse error).
                        // CDATA sections only occur in foreign content, and the data state
                        // is the only other producer of `Token::NullChar`, where this error
                        // is recorded. Reporting it here keeps the tokenizer's one
                        // diagnostic per NULL invariant that tree construction relies on.
                        self.record_error_offender("unexpected-null-character");
                        self.emit(Token::NullChar);
                    }
                    None => {
                        self.record_error("eof-in-cdata");
                        self.emit(Token::Eof);
                    }
                    Some(_) => {
                        if let Some(ch) = self.consume_char() {
                            self.emit_char(ch);
                        }
                    }
                }
            }
            TokenizerState::CdataSectionBracket => {
                if self.peek_byte() == Some(b']') {
                    self.pos += 1;
                    self.state = TokenizerState::CdataSectionEnd;
                } else {
                    self.emit_char(']');
                    self.state = TokenizerState::CdataSection;
                }
            }
            TokenizerState::CdataSectionEnd => match self.peek_byte() {
                Some(b']') => {
                    self.pos += 1;
                    self.emit_char(']');
                }
                Some(b'>') => {
                    self.pos += 1;
                    self.state = TokenizerState::Data;
                }
                _ => {
                    self.emit_chars("]]");
                    self.state = TokenizerState::CdataSection;
                }
            },
            _ => {}
        }
    }
    /// Spec: WHATWG HTML §13.2.5.72–§13.2.5.76 (processing-instruction states).
    fn step_processing_instruction_states(&mut self) {
        match self.state {
            TokenizerState::ProcessingInstructionOpen => match self.peek_byte() {
                Some(b) if b.is_ascii_alphabetic() || b == b'_' => {
                    self.state = TokenizerState::ProcessingInstructionTarget;
                }
                None => {
                    self.record_error("eof-in-processing-instruction");
                    self.emit(Token::Eof);
                }
                _ => {
                    // html5lib-tests models `<?` as unconditionally entering the
                    // processing-instruction machinery: a non-alpha first target
                    // character is this error, then the bogus-comment fallback.
                    self.record_error("invalid-first-character-of-processing-instruction-target");
                    self.current_comment = format!("?{}", self.temp_buf);
                    self.state = TokenizerState::BogusComment;
                }
            },
            TokenizerState::ProcessingInstructionTarget => match self.peek_byte() {
                Some(b'\t' | b'\n' | 0x0c | b' ' | b'?' | b'>') => {
                    let target = std::mem::take(&mut self.temp_buf);
                    if target.eq_ignore_ascii_case("xml")
                        || target.eq_ignore_ascii_case("xml-stylesheet")
                    {
                        self.record_error("disallowed-processing-instruction-target");
                        self.current_comment = format!("?{target}");
                        self.state = TokenizerState::BogusComment;
                    } else {
                        self.current_pi_target = target;
                        self.current_pi_data.clear();
                        self.pi_target_end_pos = self.pos;
                        self.state = TokenizerState::AfterProcessingInstructionTarget;
                    }
                }
                Some(b) if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_') => {
                    self.pos += 1;
                    self.temp_buf.push(b as char);
                }
                None => {
                    self.record_error("eof-in-processing-instruction");
                    self.emit(Token::Eof);
                }
                _ => {
                    self.record_error("invalid-processing-instruction-target");
                    self.current_comment = format!("?{}", self.temp_buf);
                    self.temp_buf.clear();
                    self.state = TokenizerState::BogusComment;
                }
            },
            TokenizerState::AfterProcessingInstructionTarget => match self.peek_byte() {
                Some(b'\t' | b'\n' | 0x0c | b' ') => {
                    self.pos += 1;
                }
                _ => self.state = TokenizerState::ProcessingInstructionData,
            },
            TokenizerState::ProcessingInstructionData => match self.peek_byte() {
                Some(b'?') => {
                    self.pos += 1;
                    self.state = TokenizerState::ProcessingInstructionQuestionable;
                }
                Some(b'>') => {
                    self.pos += 1;
                    self.state = TokenizerState::Data;
                    self.emit_current_pi();
                }
                None => {
                    self.record_error_at("eof-in-processing-instruction", self.pi_target_end_pos);
                    self.emit(Token::Eof);
                }
                Some(_) => {
                    if let Some(ch) = self.consume_char() {
                        self.current_pi_data.push(ch);
                    }
                }
            },
            TokenizerState::ProcessingInstructionQuestionable => match self.peek_byte() {
                Some(b'>') => {
                    self.pos += 1;
                    self.state = TokenizerState::Data;
                    self.emit_current_pi();
                }
                None => {
                    self.record_error_at("eof-in-processing-instruction", self.pi_target_end_pos);
                    self.emit(Token::Eof);
                }
                _ => {
                    self.current_pi_data.push('?');
                    self.state = TokenizerState::ProcessingInstructionData;
                }
            },
            _ => {}
        }
    }
}
