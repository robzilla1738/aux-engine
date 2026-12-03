//! HTML5 tokenizer comment and DOCTYPE states.
//!
//! Spec: WHATWG HTML §13.2.5.41, §13.2.5.43–§13.2.5.68.

use super::{DoctypeToken, Token, Tokenizer, TokenizerState, is_html_space};

impl Tokenizer<'_> {
    /// Spec: WHATWG HTML §13.2.5.41, §13.2.5.43–§13.2.5.52 (Comment states).
    pub(super) fn step_comment_states(&mut self) {
        match self.state {
            TokenizerState::BogusComment => self.step_bogus_comment(),
            TokenizerState::CommentStart => self.step_comment_start(),
            TokenizerState::CommentStartDash => self.step_comment_start_dash(),
            TokenizerState::Comment => self.step_comment_body(),
            TokenizerState::CommentLessThanSign => self.step_comment_lt(),
            TokenizerState::CommentLessThanSignBang => self.step_comment_lt_bang(),
            TokenizerState::CommentLessThanSignBangDash => self.step_comment_lt_bang_dash(),
            TokenizerState::CommentLessThanSignBangDashDash => {
                self.step_comment_lt_bang_dash_dash();
            }
            TokenizerState::CommentEndDash => self.step_comment_end_dash(),
            TokenizerState::CommentEnd => self.step_comment_end(),
            TokenizerState::CommentEndBang => self.step_comment_end_bang(),
            _ => {}
        }
    }

    fn step_bogus_comment(&mut self) {
        let start = self.scan_while_not(|b| matches!(b, b'>' | b'\0'));
        if self.pos > start {
            let chunk = self.slice_from(start).to_owned();
            self.current_comment.push_str(&chunk);
            return;
        }
        match self.peek_byte() {
            Some(b'>') => {
                self.pos += 1;
                self.state = TokenizerState::Data;
                self.emit_current_comment();
            }
            Some(b'\0') => {
                self.pos += 1;
                self.record_error_offender("unexpected-null-character");
                self.current_comment.push('\u{FFFD}');
            }
            None => {
                self.emit_current_comment();
                self.emit(Token::Eof);
            }
            Some(_) => {
                if let Some(ch) = self.consume_char() {
                    self.current_comment.push(ch);
                }
            }
        }
    }

    fn step_comment_start(&mut self) {
        match self.peek_byte() {
            Some(b'-') => {
                self.pos += 1;
                self.state = TokenizerState::CommentStartDash;
            }
            Some(b'>') => {
                self.pos += 1;
                self.record_error_offender("abrupt-closing-of-empty-comment");
                self.state = TokenizerState::Data;
                self.emit_current_comment();
            }
            _ => self.state = TokenizerState::Comment,
        }
    }

    fn step_comment_start_dash(&mut self) {
        match self.peek_byte() {
            Some(b'-') => {
                self.pos += 1;
                self.state = TokenizerState::CommentEnd;
            }
            Some(b'>') => {
                self.pos += 1;
                self.record_error_offender("abrupt-closing-of-empty-comment");
                self.state = TokenizerState::Data;
                self.emit_current_comment();
            }
            None => {
                self.record_error("eof-in-comment");
                self.emit_current_comment();
                self.emit(Token::Eof);
            }
            Some(_) => {
                self.current_comment.push('-');
                self.state = TokenizerState::Comment;
            }
        }
    }

    fn step_comment_body(&mut self) {
        let start = self.scan_while_not(|b| matches!(b, b'<' | b'-' | b'\0'));
        if self.pos > start {
            let chunk = self.slice_from(start).to_owned();
            self.current_comment.push_str(&chunk);
            return;
        }
        match self.peek_byte() {
            Some(b'<') => {
                self.pos += 1;
                self.current_comment.push('<');
                self.state = TokenizerState::CommentLessThanSign;
            }
            Some(b'-') => {
                self.pos += 1;
                self.state = TokenizerState::CommentEndDash;
            }
            Some(b'\0') => {
                self.pos += 1;
                self.record_error_offender("unexpected-null-character");
                self.current_comment.push('\u{FFFD}');
            }
            None => {
                self.record_error("eof-in-comment");
                self.emit_current_comment();
                self.emit(Token::Eof);
            }
            Some(_) => {
                if let Some(ch) = self.consume_char() {
                    self.current_comment.push(ch);
                }
            }
        }
    }

    fn step_comment_lt(&mut self) {
        match self.peek_byte() {
            Some(b'!') => {
                self.pos += 1;
                self.current_comment.push('!');
                self.state = TokenizerState::CommentLessThanSignBang;
            }
            Some(b'<') => {
                self.pos += 1;
                self.current_comment.push('<');
            }
            _ => self.state = TokenizerState::Comment,
        }
    }

    fn step_comment_lt_bang(&mut self) {
        if self.peek_byte() == Some(b'-') {
            self.pos += 1;
            self.state = TokenizerState::CommentLessThanSignBangDash;
        } else {
            self.state = TokenizerState::Comment;
        }
    }

    fn step_comment_lt_bang_dash(&mut self) {
        if self.peek_byte() == Some(b'-') {
            self.pos += 1;
            self.state = TokenizerState::CommentLessThanSignBangDashDash;
        } else {
            self.state = TokenizerState::CommentEndDash;
        }
    }

    fn step_comment_lt_bang_dash_dash(&mut self) {
        if !matches!(self.peek_byte(), Some(b'>') | None) {
            self.record_error("nested-comment");
        }
        self.state = TokenizerState::CommentEnd;
    }

    fn step_comment_end_dash(&mut self) {
        match self.peek_byte() {
            Some(b'-') => {
                self.pos += 1;
                self.state = TokenizerState::CommentEnd;
            }
            None => {
                self.record_error("eof-in-comment");
                self.emit_current_comment();
                self.emit(Token::Eof);
            }
            Some(_) => {
                self.current_comment.push('-');
                self.state = TokenizerState::Comment;
            }
        }
    }

    fn step_comment_end(&mut self) {
        match self.peek_byte() {
            Some(b'>') => {
                self.pos += 1;
                self.state = TokenizerState::Data;
                self.emit_current_comment();
            }
            Some(b'!') => {
                self.pos += 1;
                self.state = TokenizerState::CommentEndBang;
            }
            Some(b'-') => {
                self.pos += 1;
                self.current_comment.push('-');
            }
            None => {
                self.record_error("eof-in-comment");
                self.emit_current_comment();
                self.emit(Token::Eof);
            }
            Some(_) => {
                self.current_comment.push_str("--");
                self.state = TokenizerState::Comment;
            }
        }
    }

    fn step_comment_end_bang(&mut self) {
        match self.peek_byte() {
            Some(b'-') => {
                self.pos += 1;
                self.current_comment.push_str("--!");
                self.state = TokenizerState::CommentEndDash;
            }
            Some(b'>') => {
                self.pos += 1;
                self.record_error_offender("incorrectly-closed-comment");
                self.state = TokenizerState::Data;
                self.emit_current_comment();
            }
            None => {
                self.record_error("eof-in-comment");
                self.emit_current_comment();
                self.emit(Token::Eof);
            }
            Some(_) => {
                self.current_comment.push_str("--!");
                self.state = TokenizerState::Comment;
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.5.53–§13.2.5.68 (DOCTYPE states).
    pub(super) fn step_doctype_states(&mut self) {
        match self.state {
            TokenizerState::Doctype => self.step_doctype(),
            TokenizerState::BeforeDoctypeName => self.step_before_doctype_name(),
            TokenizerState::DoctypeName => self.step_doctype_name(),
            TokenizerState::AfterDoctypeName => self.step_after_doctype_name(),
            TokenizerState::AfterDoctypePublicKeyword => self.step_after_doctype_keyword(true),
            TokenizerState::AfterDoctypeSystemKeyword => self.step_after_doctype_keyword(false),
            TokenizerState::BeforeDoctypePublicIdentifier => {
                self.step_before_doctype_id(true, false);
            }
            TokenizerState::BetweenDoctypePublicAndSystemIdentifiers => {
                self.step_before_doctype_id(false, true);
            }
            TokenizerState::BeforeDoctypeSystemIdentifier => {
                self.step_before_doctype_id(false, false);
            }
            TokenizerState::DoctypePublicIdentifierDoubleQuoted => {
                self.step_doctype_id_quoted(true, b'"');
            }
            TokenizerState::DoctypePublicIdentifierSingleQuoted => {
                self.step_doctype_id_quoted(true, b'\'');
            }
            TokenizerState::DoctypeSystemIdentifierDoubleQuoted => {
                self.step_doctype_id_quoted(false, b'"');
            }
            TokenizerState::DoctypeSystemIdentifierSingleQuoted => {
                self.step_doctype_id_quoted(false, b'\'');
            }
            TokenizerState::AfterDoctypePublicIdentifier => self.step_after_doctype_public_id(),
            TokenizerState::AfterDoctypeSystemIdentifier => self.step_after_doctype_system_id(),
            TokenizerState::BogusDoctype => self.step_bogus_doctype(),
            _ => {}
        }
    }

    fn step_doctype(&mut self) {
        match self.peek_byte() {
            Some(b) if is_html_space(b) => {
                self.pos += 1;
                self.state = TokenizerState::BeforeDoctypeName;
            }
            Some(b'>') => self.state = TokenizerState::BeforeDoctypeName,
            None => {
                self.record_error("eof-in-doctype");
                self.current_doctype = DoctypeToken {
                    force_quirks: true,
                    ..DoctypeToken::default()
                };
                self.emit_current_doctype();
                self.emit(Token::Eof);
            }
            Some(_) => {
                self.record_error("missing-whitespace-before-doctype-name");
                self.state = TokenizerState::BeforeDoctypeName;
            }
        }
    }

    fn step_before_doctype_name(&mut self) {
        while let Some(b) = self.peek_byte()
            && is_html_space(b)
        {
            self.pos += 1;
        }
        match self.peek_byte() {
            Some(b'>') => {
                self.pos += 1;
                self.record_error_offender("missing-doctype-name");
                self.current_doctype = DoctypeToken {
                    force_quirks: true,
                    ..DoctypeToken::default()
                };
                self.state = TokenizerState::Data;
                self.emit_current_doctype();
            }
            None => {
                self.record_error("eof-in-doctype");
                self.current_doctype = DoctypeToken {
                    force_quirks: true,
                    ..DoctypeToken::default()
                };
                self.emit_current_doctype();
                self.emit(Token::Eof);
            }
            Some(b'\0') => {
                self.pos += 1;
                self.record_error_offender("unexpected-null-character");
                self.current_doctype = DoctypeToken {
                    name: Some("\u{FFFD}".to_owned()),
                    ..DoctypeToken::default()
                };
                self.state = TokenizerState::DoctypeName;
            }
            Some(b) if b.is_ascii_uppercase() => {
                self.pos += 1;
                self.current_doctype = DoctypeToken {
                    name: Some(char::from(b.to_ascii_lowercase()).to_string()),
                    ..DoctypeToken::default()
                };
                self.state = TokenizerState::DoctypeName;
            }
            Some(_) => {
                if let Some(ch) = self.consume_char() {
                    self.current_doctype = DoctypeToken {
                        name: Some(ch.to_string()),
                        ..DoctypeToken::default()
                    };
                    self.state = TokenizerState::DoctypeName;
                }
            }
        }
    }

    fn step_doctype_name(&mut self) {
        match self.peek_byte() {
            Some(b) if is_html_space(b) => {
                self.pos += 1;
                self.state = TokenizerState::AfterDoctypeName;
            }
            Some(b'>') => {
                self.pos += 1;
                self.state = TokenizerState::Data;
                self.emit_current_doctype();
            }
            Some(b) if b.is_ascii_uppercase() => {
                self.pos += 1;
                if let Some(name) = &mut self.current_doctype.name {
                    name.push(char::from(b.to_ascii_lowercase()));
                }
            }
            Some(b'\0') => {
                self.pos += 1;
                self.record_error_offender("unexpected-null-character");
                if let Some(name) = &mut self.current_doctype.name {
                    name.push('\u{FFFD}');
                }
            }
            None => {
                self.record_error("eof-in-doctype");
                self.current_doctype.force_quirks = true;
                self.emit_current_doctype();
                self.emit(Token::Eof);
            }
            Some(_) => {
                if let Some(ch) = self.consume_char()
                    && let Some(name) = &mut self.current_doctype.name
                {
                    name.push(ch);
                }
            }
        }
    }

    fn step_after_doctype_name(&mut self) {
        while let Some(b) = self.peek_byte()
            && is_html_space(b)
        {
            self.pos += 1;
        }
        match self.peek_byte() {
            Some(b'>') => {
                self.pos += 1;
                self.state = TokenizerState::Data;
                self.emit_current_doctype();
            }
            None => {
                self.record_error("eof-in-doctype");
                self.current_doctype.force_quirks = true;
                self.emit_current_doctype();
                self.emit(Token::Eof);
            }
            Some(_) => {
                if self.starts_with_ignore_ascii_case("public") {
                    self.pos += 6;
                    self.state = TokenizerState::AfterDoctypePublicKeyword;
                } else if self.starts_with_ignore_ascii_case("system") {
                    self.pos += 6;
                    self.state = TokenizerState::AfterDoctypeSystemKeyword;
                } else {
                    self.record_error("invalid-character-sequence-after-doctype-name");
                    self.current_doctype.force_quirks = true;
                    self.state = TokenizerState::BogusDoctype;
                }
            }
        }
    }

    fn step_after_doctype_keyword(&mut self, is_public: bool) {
        match self.peek_byte() {
            Some(b) if is_html_space(b) => {
                self.pos += 1;
                self.state = if is_public {
                    TokenizerState::BeforeDoctypePublicIdentifier
                } else {
                    TokenizerState::BeforeDoctypeSystemIdentifier
                };
            }
            Some(b'"') => {
                self.pos += 1;
                self.record_error_offender(if is_public {
                    "missing-whitespace-after-doctype-public-keyword"
                } else {
                    "missing-whitespace-after-doctype-system-keyword"
                });
                self.set_empty_doctype_id(is_public);
                self.state = if is_public {
                    TokenizerState::DoctypePublicIdentifierDoubleQuoted
                } else {
                    TokenizerState::DoctypeSystemIdentifierDoubleQuoted
                };
            }
            Some(b'\'') => {
                self.pos += 1;
                self.record_error_offender(if is_public {
                    "missing-whitespace-after-doctype-public-keyword"
                } else {
                    "missing-whitespace-after-doctype-system-keyword"
                });
                self.set_empty_doctype_id(is_public);
                self.state = if is_public {
                    TokenizerState::DoctypePublicIdentifierSingleQuoted
                } else {
                    TokenizerState::DoctypeSystemIdentifierSingleQuoted
                };
            }
            Some(b'>') => {
                self.pos += 1;
                self.record_error_offender(if is_public {
                    "missing-doctype-public-identifier"
                } else {
                    "missing-doctype-system-identifier"
                });
                self.current_doctype.force_quirks = true;
                self.state = TokenizerState::Data;
                self.emit_current_doctype();
            }
            None => {
                self.record_error("eof-in-doctype");
                self.current_doctype.force_quirks = true;
                self.emit_current_doctype();
                self.emit(Token::Eof);
            }
            Some(_) => {
                self.record_error(if is_public {
                    "missing-quote-before-doctype-public-identifier"
                } else {
                    "missing-quote-before-doctype-system-identifier"
                });
                self.current_doctype.force_quirks = true;
                self.state = TokenizerState::BogusDoctype;
            }
        }
    }

    fn step_before_doctype_id(&mut self, is_public: bool, is_between: bool) {
        while let Some(b) = self.peek_byte()
            && is_html_space(b)
        {
            self.pos += 1;
        }
        match self.peek_byte() {
            Some(b'"') => {
                self.pos += 1;
                self.set_empty_doctype_id(is_public);
                self.state = if is_public {
                    TokenizerState::DoctypePublicIdentifierDoubleQuoted
                } else {
                    TokenizerState::DoctypeSystemIdentifierDoubleQuoted
                };
            }
            Some(b'\'') => {
                self.pos += 1;
                self.set_empty_doctype_id(is_public);
                self.state = if is_public {
                    TokenizerState::DoctypePublicIdentifierSingleQuoted
                } else {
                    TokenizerState::DoctypeSystemIdentifierSingleQuoted
                };
            }
            Some(b'>') => {
                self.pos += 1;
                if !is_between {
                    self.record_error_offender(if is_public {
                        "missing-doctype-public-identifier"
                    } else {
                        "missing-doctype-system-identifier"
                    });
                    self.current_doctype.force_quirks = true;
                }
                self.state = TokenizerState::Data;
                self.emit_current_doctype();
            }
            None => {
                self.record_error("eof-in-doctype");
                self.current_doctype.force_quirks = true;
                self.emit_current_doctype();
                self.emit(Token::Eof);
            }
            Some(_) => {
                self.record_error(if is_public {
                    "missing-quote-before-doctype-public-identifier"
                } else {
                    "missing-quote-before-doctype-system-identifier"
                });
                self.current_doctype.force_quirks = true;
                self.state = TokenizerState::BogusDoctype;
            }
        }
    }

    fn set_empty_doctype_id(&mut self, is_public: bool) {
        if is_public {
            self.current_doctype.public_id = Some(String::new());
        } else {
            self.current_doctype.system_id = Some(String::new());
        }
    }

    fn push_doctype_id_char(&mut self, is_public: bool, ch: char) {
        let target = if is_public {
            &mut self.current_doctype.public_id
        } else {
            &mut self.current_doctype.system_id
        };
        if let Some(id) = target {
            id.push(ch);
        }
    }

    fn step_doctype_id_quoted(&mut self, is_public: bool, quote: u8) {
        let start = self.scan_while_not(|b| b == quote || b == b'>' || b == b'\0');
        if self.pos > start {
            let chunk = self.slice_from(start).to_owned();
            let target = if is_public {
                &mut self.current_doctype.public_id
            } else {
                &mut self.current_doctype.system_id
            };
            if let Some(id) = target {
                id.push_str(&chunk);
            }
            return;
        }
        match self.peek_byte() {
            Some(b) if b == quote => {
                self.pos += 1;
                self.state = if is_public {
                    TokenizerState::AfterDoctypePublicIdentifier
                } else {
                    TokenizerState::AfterDoctypeSystemIdentifier
                };
            }
            Some(b'\0') => {
                self.pos += 1;
                self.record_error_offender("unexpected-null-character");
                self.push_doctype_id_char(is_public, '\u{FFFD}');
            }
            Some(b'>') => {
                self.pos += 1;
                self.record_error_offender(if is_public {
                    "abrupt-doctype-public-identifier"
                } else {
                    "abrupt-doctype-system-identifier"
                });
                self.current_doctype.force_quirks = true;
                self.state = TokenizerState::Data;
                self.emit_current_doctype();
            }
            None => {
                self.record_error("eof-in-doctype");
                self.current_doctype.force_quirks = true;
                self.emit_current_doctype();
                self.emit(Token::Eof);
            }
            Some(_) => {
                if let Some(ch) = self.consume_char() {
                    self.push_doctype_id_char(is_public, ch);
                }
            }
        }
    }

    fn step_after_doctype_public_id(&mut self) {
        match self.peek_byte() {
            Some(b) if is_html_space(b) => {
                self.pos += 1;
                self.state = TokenizerState::BetweenDoctypePublicAndSystemIdentifiers;
            }
            Some(b'>') => {
                self.pos += 1;
                self.state = TokenizerState::Data;
                self.emit_current_doctype();
            }
            Some(b'"') => {
                self.pos += 1;
                self.record_error_offender(
                    "missing-whitespace-between-doctype-public-and-system-identifiers",
                );
                self.current_doctype.system_id = Some(String::new());
                self.state = TokenizerState::DoctypeSystemIdentifierDoubleQuoted;
            }
            Some(b'\'') => {
                self.pos += 1;
                self.record_error_offender(
                    "missing-whitespace-between-doctype-public-and-system-identifiers",
                );
                self.current_doctype.system_id = Some(String::new());
                self.state = TokenizerState::DoctypeSystemIdentifierSingleQuoted;
            }
            None => {
                self.record_error("eof-in-doctype");
                self.current_doctype.force_quirks = true;
                self.emit_current_doctype();
                self.emit(Token::Eof);
            }
            Some(_) => {
                self.record_error("missing-quote-before-doctype-system-identifier");
                self.current_doctype.force_quirks = true;
                self.state = TokenizerState::BogusDoctype;
            }
        }
    }

    fn step_after_doctype_system_id(&mut self) {
        while let Some(b) = self.peek_byte()
            && is_html_space(b)
        {
            self.pos += 1;
        }
        match self.peek_byte() {
            Some(b'>') => {
                self.pos += 1;
                self.state = TokenizerState::Data;
                self.emit_current_doctype();
            }
            None => {
                self.record_error("eof-in-doctype");
                self.current_doctype.force_quirks = true;
                self.emit_current_doctype();
                self.emit(Token::Eof);
            }
            Some(_) => {
                self.record_error("unexpected-character-after-doctype-system-identifier");
                self.state = TokenizerState::BogusDoctype;
            }
        }
    }

    fn step_bogus_doctype(&mut self) {
        let _ = self.scan_while_not(|b| matches!(b, b'>' | b'\0'));
        match self.peek_byte() {
            Some(b'>') => {
                self.pos += 1;
                self.state = TokenizerState::Data;
                self.emit_current_doctype();
            }
            Some(b'\0') => {
                self.pos += 1;
                self.record_error_offender("unexpected-null-character");
            }
            None => {
                self.emit_current_doctype();
                self.emit(Token::Eof);
            }
            Some(_) => {
                let _ = self.consume_char();
            }
        }
    }
}
