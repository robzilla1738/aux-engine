//! Spec-exact CSS Syntax Level 3 tokenizer and input stream preprocessor.
//!
//! Spec: W3C CSS Syntax Module Level 3 §3.3 (Input Stream Preprocessing) & §4 (Tokenization).

use std::fmt::Write as _;

/// A CSS Syntax Level 3 token.
///
/// Spec: W3C CSS Syntax Module Level 3 §4.2.
#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    /// `<ident-token>`
    Ident(String),
    /// `<function-token>` (value does not include the trailing `(`)
    Function(String),
    /// `<at-keyword-token>` (value does not include the leading `@`)
    AtKeyword(String),
    /// `<hash-token>` (`is_id` corresponds to the `"id"` type flag vs `"unrestricted"`)
    Hash {
        /// Hash value without the leading `#`.
        value: String,
        /// `true` if the token has the `"id"` type flag (valid ID selector).
        is_id: bool,
    },
    /// `<string-token>`
    String(String),
    /// `<bad-string-token>`
    BadString,
    /// `<url-token>`
    Url(String),
    /// `<bad-url-token>`
    BadUrl,
    /// `<delim-token>`
    Delim(char),
    /// `<number-token>`
    Number {
        /// Numeric value.
        value: f64,
        /// Exact integer value if the token has the `"integer"` type flag.
        int_value: Option<i64>,
        /// `true` if the source representation began with `+` or `-`.
        has_sign: bool,
    },
    /// `<percentage-token>`
    Percentage {
        /// Numeric percentage value (e.g. `50.0` for `50%`).
        value: f64,
        /// `true` if the source representation began with `+` or `-`.
        has_sign: bool,
    },
    /// `<dimension-token>`
    Dimension {
        /// Numeric value.
        value: f64,
        /// Exact integer value if the numeric part has the `"integer"` type flag.
        int_value: Option<i64>,
        /// `true` if the source representation began with `+` or `-`.
        has_sign: bool,
        /// Dimension unit identifier.
        unit: String,
    },
    /// `<whitespace-token>`
    Whitespace,
    /// `<!--` (`<CDO-token>`)
    Cdo,
    /// `-->` (`<CDC-token>`)
    Cdc,
    /// `:` (`<colon-token>`)
    Colon,
    /// `;` (`<semicolon-token>`)
    Semicolon,
    /// `,` (`<comma-token>`)
    Comma,
    /// `[` (`<[-token>`)
    OpenSquare,
    /// `]` (`<]-token>`)
    CloseSquare,
    /// `(` (`<(-token>`)
    OpenParen,
    /// `)` (`<)-token>`)
    CloseParen,
    /// `{` (`<{-token>`)
    OpenCurly,
    /// `}` (`<}-token>`)
    CloseCurly,
    /// `<EOF-token>`
    Eof,
}

/// A token paired with its byte span inside the preprocessed input stream.
#[derive(Debug, Clone, PartialEq)]
pub struct SpannedToken {
    /// The token.
    pub token: Token,
    /// Byte offset where this token began in the preprocessed string.
    pub start: usize,
    /// Exclusive byte offset where this token ended in the preprocessed string.
    pub end: usize,
}

/// Preprocesses a raw CSS input stream before tokenization.
///
/// Spec: W3C CSS Syntax Module Level 3 §3.3:
/// - Replaces `\r\n`, `\r`, and `\f` with `\n`.
/// - Replaces U+0000 NULL with U+FFFD REPLACEMENT CHARACTER.
#[must_use]
pub fn preprocess_input(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\u{000C}' => out.push('\n'),
            '\0' => out.push('\u{FFFD}'),
            other => out.push(other),
        }
    }
    out
}

/// Tokenizes a CSS input string into a sequence of tokens ending with [`Token::Eof`].
///
/// Spec: W3C CSS Syntax Module Level 3 §4.
#[must_use]
pub fn tokenize(input: &str) -> Vec<Token> {
    let preprocessed = preprocess_input(input);
    let mut tokenizer = Tokenizer::from_preprocessed(&preprocessed);
    let mut tokens = Vec::new();
    loop {
        let tok = tokenizer.next_token();
        let is_eof = matches!(tok, Token::Eof);
        tokens.push(tok);
        if is_eof {
            break;
        }
    }
    tokens
}

/// Tokenizes a CSS input string into spanned tokens ending with [`Token::Eof`].
///
/// Spec: W3C CSS Syntax Module Level 3 §4.
#[must_use]
pub fn tokenize_spanned(input: &str) -> Vec<SpannedToken> {
    let preprocessed = preprocess_input(input);
    let mut tokenizer = Tokenizer::from_preprocessed(&preprocessed);
    let mut tokens = Vec::new();
    loop {
        let spanned = tokenizer.next_spanned_token();
        let is_eof = matches!(spanned.token, Token::Eof);
        tokens.push(spanned);
        if is_eof {
            break;
        }
    }
    tokens
}

/// Streaming CSS Syntax Level 3 tokenizer operating on preprocessed UTF-8 text.
///
/// Spec: W3C CSS Syntax Module Level 3 §4.3.
#[derive(Debug)]
pub struct Tokenizer<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> Tokenizer<'a> {
    /// Creates a tokenizer over an already preprocessed CSS string.
    ///
    /// Call [`preprocess_input`] first if the input may contain `\r`, `\f`, or `\0`.
    #[must_use]
    pub const fn from_preprocessed(input: &'a str) -> Self {
        Self { input, pos: 0 }
    }

    /// Consumes and returns the next token along with its byte span.
    ///
    /// Spec: W3C CSS Syntax Module Level 3 §4.3.1.
    pub fn next_spanned_token(&mut self) -> SpannedToken {
        self.consume_comments();
        let start = self.pos;
        let token = self.consume_token_inner();
        let end = self.pos;
        SpannedToken { token, start, end }
    }

    /// Consumes and returns the next token.
    ///
    /// Spec: W3C CSS Syntax Module Level 3 §4.3.1.
    pub fn next_token(&mut self) -> Token {
        self.consume_comments();
        self.consume_token_inner()
    }

    fn peek(&self) -> Option<char> {
        self.input[self.pos..].chars().next()
    }

    fn peek_nth(&self, n: usize) -> Option<char> {
        self.input[self.pos..].chars().nth(n)
    }

    fn consume_char(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    /// Spec: W3C CSS Syntax Module Level 3 §4.3.2 (Consume comments).
    fn consume_comments(&mut self) {
        while self.input[self.pos..].starts_with("/*") {
            self.pos += 2;
            if let Some(end_rel) = self.input[self.pos..].find("*/") {
                self.pos += end_rel + 2;
            } else {
                self.pos = self.input.len();
                break;
            }
        }
    }

    /// Spec: W3C CSS Syntax Module Level 3 §4.3.1 (Consume a token).
    fn consume_token_inner(&mut self) -> Token {
        let Some(ch) = self.consume_char() else {
            return Token::Eof;
        };

        if is_whitespace(ch) {
            while self.peek().is_some_and(is_whitespace) {
                self.consume_char();
            }
            return Token::Whitespace;
        }

        match ch {
            '"' | '\'' => self.consume_string_token(ch),
            '#' => self.consume_hash_or_delim(),
            '(' => Token::OpenParen,
            ')' => Token::CloseParen,
            '+' => self.consume_plus(),
            ',' => Token::Comma,
            '-' => self.consume_minus(),
            '.' => self.consume_dot(),
            ':' => Token::Colon,
            ';' => Token::Semicolon,
            '<' => self.consume_less_than(),
            '@' => self.consume_at(),
            '[' => Token::OpenSquare,
            '\\' => self.consume_backslash(),
            ']' => Token::CloseSquare,
            '{' => Token::OpenCurly,
            '}' => Token::CloseCurly,
            c if c.is_ascii_digit() => {
                self.pos -= c.len_utf8();
                self.consume_numeric_token()
            }
            c if is_ident_start(c) => {
                self.pos -= c.len_utf8();
                self.consume_ident_like_token()
            }
            other => Token::Delim(other),
        }
    }

    fn consume_hash_or_delim(&mut self) -> Token {
        let c0 = self.peek();
        let c1 = self.peek_nth(1);
        let c2 = self.peek_nth(2);
        let next_is_ident_or_escape = c0.is_some_and(is_ident_char) || is_valid_escape_pair(c0, c1);
        if next_is_ident_or_escape {
            let is_id = would_start_ident_sequence(c0, c1, c2);
            let value = self.consume_ident_sequence();
            Token::Hash { value, is_id }
        } else {
            Token::Delim('#')
        }
    }

    fn consume_plus(&mut self) -> Token {
        if would_start_number(Some('+'), self.peek(), self.peek_nth(1)) {
            self.pos -= 1;
            self.consume_numeric_token()
        } else {
            Token::Delim('+')
        }
    }

    fn consume_minus(&mut self) -> Token {
        let c1 = self.peek();
        let c2 = self.peek_nth(1);
        if would_start_number(Some('-'), c1, c2) {
            self.pos -= 1;
            self.consume_numeric_token()
        } else if c1 == Some('-') && c2 == Some('>') {
            self.consume_char();
            self.consume_char();
            Token::Cdc
        } else if would_start_ident_sequence(Some('-'), c1, c2) {
            self.pos -= 1;
            self.consume_ident_like_token()
        } else {
            Token::Delim('-')
        }
    }

    fn consume_dot(&mut self) -> Token {
        if would_start_number(Some('.'), self.peek(), self.peek_nth(1)) {
            self.pos -= 1;
            self.consume_numeric_token()
        } else {
            Token::Delim('.')
        }
    }

    fn consume_less_than(&mut self) -> Token {
        if self.input[self.pos..].starts_with("!--") {
            self.pos += 3;
            Token::Cdo
        } else {
            Token::Delim('<')
        }
    }

    fn consume_at(&mut self) -> Token {
        if would_start_ident_sequence(self.peek(), self.peek_nth(1), self.peek_nth(2)) {
            let name = self.consume_ident_sequence();
            Token::AtKeyword(name)
        } else {
            Token::Delim('@')
        }
    }

    fn consume_backslash(&mut self) -> Token {
        if is_valid_escape_pair(Some('\\'), self.peek()) {
            self.pos -= 1;
            self.consume_ident_like_token()
        } else {
            Token::Delim('\\')
        }
    }

    /// Spec: W3C CSS Syntax Module Level 3 §4.3.3 (Consume a numeric token).
    fn consume_numeric_token(&mut self) -> Token {
        let (value, int_value, has_sign) = self.consume_number();
        let c0 = self.peek();
        let c1 = self.peek_nth(1);
        let c2 = self.peek_nth(2);

        if would_start_ident_sequence(c0, c1, c2) {
            let unit = self.consume_ident_sequence();
            Token::Dimension {
                value,
                int_value,
                has_sign,
                unit,
            }
        } else if c0 == Some('%') {
            self.consume_char();
            Token::Percentage { value, has_sign }
        } else {
            Token::Number {
                value,
                int_value,
                has_sign,
            }
        }
    }

    /// Spec: W3C CSS Syntax Module Level 3 §4.3.12 (Consume a number).
    fn consume_number(&mut self) -> (f64, Option<i64>, bool) {
        let start = self.pos;
        let mut is_integer = true;
        let mut has_sign = false;

        if matches!(self.peek(), Some('+' | '-')) {
            has_sign = true;
            self.consume_char();
        }
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.consume_char();
        }
        if self.peek() == Some('.') && self.peek_nth(1).is_some_and(|c| c.is_ascii_digit()) {
            is_integer = false;
            self.consume_char();
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.consume_char();
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            let next1 = self.peek_nth(1);
            let next2 = self.peek_nth(2);
            let has_signed_exp =
                matches!(next1, Some('+' | '-')) && next2.is_some_and(|c| c.is_ascii_digit());
            let has_plain_exp = next1.is_some_and(|c| c.is_ascii_digit());
            if has_signed_exp || has_plain_exp {
                is_integer = false;
                self.consume_char();
                if matches!(self.peek(), Some('+' | '-')) {
                    self.consume_char();
                }
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.consume_char();
                }
            }
        }

        let repr = &self.input[start..self.pos];
        let value = repr.parse::<f64>().unwrap_or(0.0);
        let int_value = if is_integer {
            repr.parse::<i64>().ok()
        } else {
            None
        };
        (value, int_value, has_sign)
    }

    /// Spec: W3C CSS Syntax Module Level 3 §4.3.4 (Consume an ident-like token).
    fn consume_ident_like_token(&mut self) -> Token {
        let string = self.consume_ident_sequence();
        if string.eq_ignore_ascii_case("url") && self.peek() == Some('(') {
            self.consume_char();
            while self.peek().is_some_and(is_whitespace)
                && self.peek_nth(1).is_some_and(is_whitespace)
            {
                self.consume_char();
            }
            let first = self.peek();
            let second = self.peek_nth(1);
            let is_quoted_url = matches!(first, Some('"' | '\''))
                || (first.is_some_and(is_whitespace) && matches!(second, Some('"' | '\'')));
            if is_quoted_url {
                return Token::Function(string);
            }
            return self.consume_url_token();
        }
        if self.peek() == Some('(') {
            self.consume_char();
            return Token::Function(string);
        }
        Token::Ident(string)
    }

    /// Spec: W3C CSS Syntax Module Level 3 §4.3.5 (Consume a string token).
    fn consume_string_token(&mut self, ending_quote: char) -> Token {
        let mut out = String::new();
        while let Some(ch) = self.consume_char() {
            if ch == ending_quote {
                return Token::String(out);
            }
            match ch {
                '\n' => {
                    // Reconsume the newline per spec §4.3.5.
                    self.pos -= 1;
                    return Token::BadString;
                }
                '\\' => match self.peek() {
                    None => {}
                    Some('\n') => {
                        self.consume_char();
                    }
                    Some(_) => out.push(self.consume_escaped_code_point()),
                },
                other => out.push(other),
            }
        }
        Token::String(out)
    }

    /// Spec: W3C CSS Syntax Module Level 3 §4.3.6 (Consume a url token).
    fn consume_url_token(&mut self) -> Token {
        let mut value = String::new();
        while self.peek().is_some_and(is_whitespace) {
            self.consume_char();
        }
        loop {
            let Some(ch) = self.consume_char() else {
                return Token::Url(value);
            };
            if ch == ')' {
                return Token::Url(value);
            }
            if is_whitespace(ch) {
                while self.peek().is_some_and(is_whitespace) {
                    self.consume_char();
                }
                match self.peek() {
                    None => return Token::Url(value),
                    Some(')') => {
                        self.consume_char();
                        return Token::Url(value);
                    }
                    Some(_) => {
                        self.consume_bad_url_remnants();
                        return Token::BadUrl;
                    }
                }
            }
            if matches!(ch, '"' | '\'' | '(') || is_non_printable(ch) {
                self.consume_bad_url_remnants();
                return Token::BadUrl;
            }
            if ch == '\\' {
                if is_valid_escape_pair(Some('\\'), self.peek()) {
                    value.push(self.consume_escaped_code_point());
                } else {
                    self.consume_bad_url_remnants();
                    return Token::BadUrl;
                }
            } else {
                value.push(ch);
            }
        }
    }

    /// Spec: W3C CSS Syntax Module Level 3 §4.3.14 (Consume the remnants of a bad url).
    fn consume_bad_url_remnants(&mut self) {
        while let Some(ch) = self.consume_char() {
            if ch == ')' {
                break;
            }
            if ch == '\\' && is_valid_escape_pair(Some('\\'), self.peek()) {
                let _ = self.consume_escaped_code_point();
            }
        }
    }

    /// Spec: W3C CSS Syntax Module Level 3 §4.3.7 (Consume an escaped code point).
    fn consume_escaped_code_point(&mut self) -> char {
        let Some(first) = self.consume_char() else {
            return '\u{FFFD}';
        };
        if let Some(first_digit) = first.to_digit(16) {
            let mut value = first_digit;
            let mut count = 1;
            while count < 6 {
                let Some(next) = self.peek().and_then(|c| c.to_digit(16)) else {
                    break;
                };
                self.consume_char();
                value = (value << 4) | next;
                count += 1;
            }
            if self.peek().is_some_and(is_whitespace) {
                self.consume_char();
            }
            if value == 0 || (0xD800..=0xDFFF).contains(&value) || value > 0x10_FFFF {
                '\u{FFFD}'
            } else {
                char::from_u32(value).unwrap_or('\u{FFFD}')
            }
        } else {
            first
        }
    }

    /// Spec: W3C CSS Syntax Module Level 3 §4.3.11 (Consume an ident sequence).
    fn consume_ident_sequence(&mut self) -> String {
        let mut result = String::new();
        loop {
            match self.peek() {
                Some(ch) if is_ident_char(ch) => {
                    self.consume_char();
                    result.push(ch);
                }
                Some('\\') if is_valid_escape_pair(Some('\\'), self.peek_nth(1)) => {
                    self.consume_char();
                    result.push(self.consume_escaped_code_point());
                }
                _ => break,
            }
        }
        result
    }
}

/// Spec: W3C CSS Syntax Module Level 3 §4.2 (whitespace after preprocessing).
#[must_use]
pub const fn is_whitespace(ch: char) -> bool {
    matches!(ch, '\n' | '\t' | ' ')
}

/// Spec: W3C CSS Syntax Module Level 3 §4.2 (non-ASCII ident code point).
///
/// The definition is an explicit list of inclusive ranges, not "every code point at or above
/// U+0080": C1 controls, separators such as U+00A0, U+2000–U+200B, U+3000, and noncharacters such
/// as U+FFFE are *not* ident code points and must be escaped to appear in an identifier.
#[must_use]
pub const fn is_non_ascii_ident_code_point(ch: char) -> bool {
    matches!(
        ch as u32,
        0x00B7
            | 0x00C0..=0x00D6
            | 0x00D8..=0x00F6
            | 0x00F8..=0x037D
            | 0x037F..=0x1FFF
            | 0x200C
            | 0x200D
            | 0x203F
            | 0x2040
            | 0x2070..=0x218F
            | 0x2C00..=0x2FEF
            | 0x3001..=0xD7FF
            | 0xF900..=0xFDCF
            | 0xFDF0..=0xFFFD
            | 0x1_0000..=0x10_FFFF
    )
}

/// Spec: W3C CSS Syntax Module Level 3 §4.2 (ident-start code point).
#[must_use]
pub const fn is_ident_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_' || is_non_ascii_ident_code_point(ch)
}

/// Spec: W3C CSS Syntax Module Level 3 §4.2 (ident code point).
#[must_use]
pub const fn is_ident_char(ch: char) -> bool {
    is_ident_start(ch) || ch.is_ascii_digit() || ch == '-'
}

/// Spec: W3C CSS Syntax Module Level 3 §4.2 (non-printable code point).
const fn is_non_printable(ch: char) -> bool {
    let cp = ch as u32;
    matches!(cp, 0x00..=0x08 | 0x0B | 0x0E..=0x1F | 0x7F)
}

/// Spec: W3C CSS Syntax Module Level 3 §4.3.8 (Check if two code points are a valid escape).
const fn is_valid_escape_pair(c0: Option<char>, c1: Option<char>) -> bool {
    matches!(c0, Some('\\')) && !matches!(c1, Some('\n'))
}

/// Spec: W3C CSS Syntax Module Level 3 §4.3.9 (Check if three code points would start an ident sequence).
const fn would_start_ident_sequence(c0: Option<char>, c1: Option<char>, c2: Option<char>) -> bool {
    match c0 {
        Some('-') => {
            matches!(c1, Some(c) if is_ident_start(c) || c == '-') || is_valid_escape_pair(c1, c2)
        }
        Some(c) if is_ident_start(c) => true,
        Some('\\') => is_valid_escape_pair(c0, c1),
        _ => false,
    }
}

/// Spec: W3C CSS Syntax Module Level 3 §4.3.10 (Check if three code points would start a number).
const fn would_start_number(c0: Option<char>, c1: Option<char>, c2: Option<char>) -> bool {
    match c0 {
        Some('+' | '-') => {
            matches!(c1, Some(c) if c.is_ascii_digit())
                || (matches!(c1, Some('.')) && matches!(c2, Some(c) if c.is_ascii_digit()))
        }
        Some('.') => matches!(c1, Some(c) if c.is_ascii_digit()),
        Some(c) if c.is_ascii_digit() => true,
        _ => false,
    }
}

/// Serializes a slice of CSS tokens back into CSS source text.
///
/// Consecutive tokens that would re-tokenize as a different sequence are separated by an empty
/// comment, as required by the table in §9. Used when substituting `var()` custom properties or
/// serializing preserved declarations.
///
/// Spec: W3C CSS Syntax Module Level 3 §9 (Serialization).
#[must_use]
pub fn serialize_tokens(tokens: &[Token]) -> String {
    let mut out = String::new();
    let mut previous: Option<&Token> = None;
    for tok in tokens {
        if previous.is_some_and(|prev| needs_comment_between(prev, tok)) {
            out.push_str("/**/");
        }
        if write_token(&mut out, tok) {
            previous = Some(tok);
        }
    }
    out
}

/// Column of the §9 serialization table matched by `tok`, if any.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenColumn {
    Ident,
    Function,
    Url,
    BadUrl,
    Dash,
    Number,
    Percentage,
    Dimension,
    Cdc,
    OpenParen,
    Star,
    Percent,
}

const fn column_of(tok: &Token) -> Option<TokenColumn> {
    Some(match tok {
        Token::Ident(_) => TokenColumn::Ident,
        Token::Function(_) => TokenColumn::Function,
        Token::Url(_) => TokenColumn::Url,
        Token::BadUrl => TokenColumn::BadUrl,
        Token::Delim('-') => TokenColumn::Dash,
        Token::Number { .. } => TokenColumn::Number,
        Token::Percentage { .. } => TokenColumn::Percentage,
        Token::Dimension { .. } => TokenColumn::Dimension,
        Token::Cdc => TokenColumn::Cdc,
        Token::OpenParen => TokenColumn::OpenParen,
        Token::Delim('*') => TokenColumn::Star,
        Token::Delim('%') => TokenColumn::Percent,
        _ => return None,
    })
}

/// Returns whether the §9 table requires an empty comment between `first` and `second`.
const fn needs_comment_between(first: &Token, second: &Token) -> bool {
    let Some(column) = column_of(second) else {
        return false;
    };
    match first {
        Token::Ident(_) => !matches!(column, TokenColumn::Star | TokenColumn::Percent),
        Token::AtKeyword(_)
        | Token::Hash { .. }
        | Token::Dimension { .. }
        | Token::Delim('#' | '-') => !matches!(
            column,
            TokenColumn::OpenParen | TokenColumn::Star | TokenColumn::Percent
        ),
        Token::Number { .. } => !matches!(
            column,
            TokenColumn::Dash | TokenColumn::OpenParen | TokenColumn::Star
        ),
        Token::Delim('@') => matches!(
            column,
            TokenColumn::Ident
                | TokenColumn::Function
                | TokenColumn::Url
                | TokenColumn::BadUrl
                | TokenColumn::Dash
                | TokenColumn::Cdc
        ),
        Token::Delim('.' | '+') => matches!(
            column,
            TokenColumn::Number | TokenColumn::Percentage | TokenColumn::Dimension
        ),
        Token::Delim('/') => matches!(column, TokenColumn::Star),
        _ => false,
    }
}

/// Appends the serialization of one token, reporting whether it produced any text.
fn write_token(out: &mut String, tok: &Token) -> bool {
    match tok {
        Token::Ident(s) => out.push_str(s),
        Token::Function(name) => {
            out.push_str(name);
            out.push('(');
        }
        Token::AtKeyword(name) => {
            out.push('@');
            out.push_str(name);
        }
        Token::Hash { value, .. } => {
            out.push('#');
            out.push_str(value);
        }
        Token::String(s) => {
            out.push('"');
            for ch in s.chars() {
                match ch {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\a "),
                    other => out.push(other),
                }
            }
            out.push('"');
        }
        Token::Url(u) => {
            out.push_str("url(");
            // Escape code points that would otherwise end or invalidate the unquoted url token.
            for ch in u.chars() {
                if matches!(ch, ')' | '"' | '\'' | '(' | '\\' | '\n' | '\t' | ' ')
                    || is_non_printable(ch)
                {
                    let _ = write!(out, "\\{:x} ", ch as u32);
                } else {
                    out.push(ch);
                }
            }
            out.push(')');
        }
        Token::Delim('\\') => out.push_str("\\\n"),
        Token::Delim(c) => out.push(*c),
        Token::Number {
            value, int_value, ..
        } => {
            if let Some(iv) = int_value {
                let _ = write!(out, "{iv}");
            } else {
                let _ = write!(out, "{value}");
            }
        }
        Token::Percentage { value, .. } => {
            let _ = write!(out, "{value}%");
        }
        Token::Dimension {
            value,
            int_value,
            unit,
            ..
        } => {
            if let Some(iv) = int_value {
                let _ = write!(out, "{iv}{unit}");
            } else {
                let _ = write!(out, "{value}{unit}");
            }
        }
        Token::Whitespace => out.push(' '),
        Token::Cdo => out.push_str("<!--"),
        Token::Cdc => out.push_str("-->"),
        Token::Colon => out.push(':'),
        Token::Semicolon => out.push(';'),
        Token::Comma => out.push(','),
        Token::OpenSquare => out.push('['),
        Token::CloseSquare => out.push(']'),
        Token::OpenParen => out.push('('),
        Token::CloseParen => out.push(')'),
        Token::OpenCurly => out.push('{'),
        Token::CloseCurly => out.push('}'),
        Token::BadString | Token::BadUrl | Token::Eof => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preprocesses_line_endings_and_null() {
        let out = preprocess_input("a\r\nb\rc\x0Cd\0e");
        assert_eq!(out, "a\nb\nc\nd\u{FFFD}e");
    }

    #[test]
    fn tokenizes_basic_css_tokens() {
        let toks = tokenize("div#main.card[data-x=\"hi\"] { width: calc(100% - 16px); }");
        assert!(matches!(toks.first(), Some(Token::Ident(s)) if s == "div"));
        assert!(matches!(toks.get(1), Some(Token::Hash { value, is_id: true }) if value == "main"));
        assert!(matches!(toks.get(2), Some(Token::Delim('.'))));
        assert!(matches!(toks.get(3), Some(Token::Ident(s)) if s == "card"));
        assert!(matches!(toks.last(), Some(Token::Eof)));
    }

    #[test]
    fn tokenizes_hex_escapes_surrogates_and_zero() {
        // \41  -> 'A' (single trailing space consumed, so `\41 b` is one ident "Ab").
        // Two spaces separate adjacent escaped idents because one space is consumed by the escape.
        let toks = tokenize(r"\41 b  \0  \d800  \110000  \1f600");
        assert_eq!(toks[0], Token::Ident("Ab".to_owned()));
        assert_eq!(toks[2], Token::Ident("\u{FFFD}".to_owned()));
        assert_eq!(toks[4], Token::Ident("\u{FFFD}".to_owned()));
        assert_eq!(toks[6], Token::Ident("\u{FFFD}".to_owned()));
        assert_eq!(toks[8], Token::Ident("\u{1F600}".to_owned()));
    }

    #[test]
    fn tokenizes_hash_flags_numbers_urls_and_bad_tokens() {
        let toks = tokenize("#123 #abc 42 -3.5e2 50% 12px url(https://a.test/x.png) url(bad url)");
        assert_eq!(
            toks[0],
            Token::Hash {
                value: "123".to_owned(),
                is_id: false
            }
        );
        assert_eq!(
            toks[2],
            Token::Hash {
                value: "abc".to_owned(),
                is_id: true
            }
        );
        assert_eq!(
            toks[4],
            Token::Number {
                value: 42.0,
                int_value: Some(42),
                has_sign: false
            }
        );
        assert_eq!(
            toks[6],
            Token::Number {
                value: -350.0,
                int_value: None,
                has_sign: true
            }
        );
        assert_eq!(
            toks[8],
            Token::Percentage {
                value: 50.0,
                has_sign: false
            }
        );
        assert_eq!(
            toks[10],
            Token::Dimension {
                value: 12.0,
                int_value: Some(12),
                has_sign: false,
                unit: "px".to_owned()
            }
        );
        assert_eq!(toks[12], Token::Url("https://a.test/x.png".to_owned()));
        assert_eq!(toks[14], Token::BadUrl);
    }

    #[test]
    fn tokenizes_bad_string_and_escaped_newline() {
        let toks = tokenize("\"ok\\\nstill\" \"broken\nnext");
        assert_eq!(toks[0], Token::String("okstill".to_owned()));
        assert_eq!(toks[2], Token::BadString);
        assert_eq!(toks[3], Token::Whitespace);
        assert_eq!(toks[4], Token::Ident("next".to_owned()));
    }

    #[test]
    fn strips_comments_including_unclosed_at_eof() {
        let toks = tokenize("/* c1 */ a /* unclosed");
        assert_eq!(toks[0], Token::Whitespace);
        assert_eq!(toks[1], Token::Ident("a".to_owned()));
        assert_eq!(toks[2], Token::Whitespace);
        assert_eq!(toks[3], Token::Eof);
    }

    #[test]
    fn tokenizes_cdo_cdc_and_quoted_url_function() {
        let toks = tokenize("<!-- --> url(\"foo.png\")");
        assert_eq!(toks[0], Token::Cdo);
        assert_eq!(toks[2], Token::Cdc);
        assert_eq!(toks[4], Token::Function("url".to_owned()));
        assert_eq!(toks[5], Token::String("foo.png".to_owned()));
        assert_eq!(toks[6], Token::CloseParen);
    }

    #[test]
    fn non_ascii_ident_code_points_are_an_explicit_range_list() {
        // §4.2 lists the non-ASCII ident code points; the range boundaries are inclusive.
        for ch in [
            '\u{B7}',
            '\u{C0}',
            '\u{D6}',
            '\u{D8}',
            '\u{F6}',
            '\u{F8}',
            '\u{37D}',
            '\u{37F}',
            '\u{1FFF}',
            '\u{200C}',
            '\u{200D}',
            '\u{203F}',
            '\u{2040}',
            '\u{2070}',
            '\u{218F}',
            '\u{2C00}',
            '\u{2FEF}',
            '\u{3001}',
            '\u{D7FF}',
            '\u{F900}',
            '\u{FDCF}',
            '\u{FDF0}',
            '\u{FFFD}',
            '\u{10000}',
            '\u{10FFFF}',
        ] {
            assert!(is_non_ascii_ident_code_point(ch), "U+{:04X}", ch as u32);
            assert!(is_ident_start(ch), "U+{:04X}", ch as u32);
        }
        for ch in [
            '\u{80}', '\u{A0}', '\u{B6}', '\u{D7}', '\u{F7}', '\u{37E}', '\u{2000}', '\u{200B}',
            '\u{2028}', '\u{2190}', '\u{2BFF}', '\u{2FF0}', '\u{3000}', '\u{F8FF}', '\u{FDD0}',
            '\u{FFFE}',
        ] {
            assert!(
                !is_non_ascii_ident_code_point(ch),
                "U+{:04X} must not be an ident code point",
                ch as u32
            );
        }
        // Ident-start also covers ASCII letters and `_`; ident code points add digits and `-`.
        assert!(is_ident_start('_'));
        assert!(!is_ident_start('0'));
        assert!(is_ident_char('0'));
        assert!(is_ident_char('-'));
    }

    #[test]
    fn serialization_inserts_comments_between_tokens_that_would_merge() {
        fn join(first: &str, second: &str) -> String {
            let mut tokens = tokenize(first);
            tokens.pop();
            let mut tail = tokenize(second);
            tail.pop();
            tokens.extend(tail);
            serialize_tokens(&tokens)
        }
        assert_eq!(join("foo", "bar"), "foo/**/bar");
        assert_eq!(join("foo", "bar()"), "foo/**/bar()");
        assert_eq!(join("foo", "123"), "foo/**/123");
        assert_eq!(join("foo", "-->"), "foo/**/-->");
        assert_eq!(join("#", "123"), "#/**/123");
        assert_eq!(join("-", "-"), "-/**/-");
        assert_eq!(join("123", "%"), "123/**/%");
        assert_eq!(join(".", "123"), "./**/123");
        // The comment goes after the `/`, so the pair survives re-tokenization.
        assert_eq!(join("/", "*"), "//**/*");
        // Pairs with a blank cell in the §9 table stay adjacent.
        assert_eq!(join("foo", "*"), "foo*");
        assert_eq!(join("foo", "%"), "foo%");
        assert_eq!(join("@", "123"), "@123");
        // §9: a backslash delim must be followed by a newline.
        assert_eq!(serialize_tokens(&[Token::Delim('\\')]), "\\\n");
    }
}
