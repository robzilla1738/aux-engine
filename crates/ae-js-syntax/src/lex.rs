//! Streaming ECMAScript lexer.
//!
//! Spec: ECMA-262 §12.1–§12.9 and Annex B.1.2 (legacy octal / non-octal decimal).

use unicode_ident::{is_xid_continue, is_xid_start};

use crate::ast::NumericLegacy;
use crate::parse::SyntaxError;

/// Stand-in for an unpaired surrogate in transcoded source text.
///
/// ECMAScript source text is a sequence of UTF-16 code units and may contain
/// unpaired surrogates (ECMA-262 §11), but a Rust `String` cannot. The
/// transcoder replaces every unpaired surrogate with this private-use
/// noncharacter and records the exact unit positionally in [`Transcoded`], so
/// the lexer recovers it in string, template, and regular expression literals
/// while a real occurrence of the character stays unambiguous.
pub(crate) const SURROGATE_SENTINEL: char = '\u{FDD0}';

/// Source text transcoded from UTF-16 `code_units` that contain unpaired
/// surrogates, plus the positional map back to the original units.
pub(crate) struct Transcoded {
    /// UTF-8 source text with each unpaired surrogate replaced by
    /// [`SURROGATE_SENTINEL`].
    pub(crate) text: String,
    /// `(byte offset of the sentinel in `text`, original code unit)`, sorted.
    sentinels: Vec<(usize, u16)>,
}

impl Transcoded {
    /// Transcodes exact UTF-16 source text; every well-formed sequence keeps
    /// its scalar form and every unpaired surrogate becomes one sentinel.
    pub(crate) fn from_units(units: &[u16]) -> Self {
        let mut text = String::with_capacity(units.len());
        let mut sentinels = Vec::new();
        let mut index = 0;
        while let Some(&unit) = units.get(index) {
            if let Some(pair) = units.get(index + 1).copied()
                && (0xD800..=0xDBFF).contains(&unit)
                && (0xDC00..=0xDFFF).contains(&pair)
            {
                let code =
                    0x1_0000 + ((u32::from(unit) - 0xD800) << 10) + (u32::from(pair) - 0xDC00);
                if let Some(ch) = char::from_u32(code) {
                    text.push(ch);
                }
                index += 2;
                continue;
            }
            match char::from_u32(u32::from(unit)) {
                Some(ch) => text.push(ch),
                None => {
                    sentinels.push((text.len(), unit));
                    text.push(SURROGATE_SENTINEL);
                }
            }
            index += 1;
        }
        Self { text, sentinels }
    }

    /// The original code unit standing at byte offset `offset`, when that
    /// offset holds a sentinel rather than a real source character.
    fn unit_at(&self, offset: usize) -> Option<u16> {
        self.sentinels
            .binary_search_by_key(&offset, |&(at, _)| at)
            .ok()
            .map(|index| self.sentinels[index].1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kw {
    Break,
    Case,
    Catch,
    Class,
    Const,
    Continue,
    Debugger,
    Default,
    Delete,
    Do,
    Else,
    Enum,
    Export,
    Extends,
    False,
    Finally,
    For,
    Function,
    If,
    Implements,
    Import,
    In,
    Instanceof,
    Interface,
    Let,
    New,
    Null,
    Package,
    Private,
    Protected,
    Public,
    Return,
    Static,
    Super,
    Switch,
    This,
    Throw,
    True,
    Try,
    Typeof,
    Var,
    Void,
    While,
    With,
    Yield,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Tok {
    Eof,
    Ident(String),
    /// An identifier spelled with a Unicode escape sequence whose resolved
    /// text is a reserved word. Valid as an `IdentifierName` (property names)
    /// but never as an `Identifier` (ECMA-262 §12.1.1: escape sequences may
    /// not spell reserved words in identifier positions).
    EscapedKw(String),
    /// `#name` — a private identifier, only valid inside class bodies
    /// (ECMA-262 §12.2).
    PrivateIdent(String),
    Kw(Kw),
    Number {
        value: f64,
        legacy: NumericLegacy,
    },
    /// `BigInt` literal body: decimal digits or a `0x`/`0o`/`0b` run, `_` removed.
    /// Spec: ECMA-262 §12.8.3 (`BigIntLiteral`).
    BigInt(String),
    String {
        value: String,
        legacy_octal_escape: bool,
        /// UTF-16 code units when `value` cannot hold them: the literal
        /// contains an unpaired surrogate. `None` means `value` is exact.
        units: Option<Vec<u16>>,
        /// The literal spelled at least one escape sequence. A directive
        /// whose StringLiteral contains an escape is not a Directive
        /// (ECMA-262 §11.8.4).
        escaped: bool,
    },
    Regex {
        /// Pattern source, lossy when `units` is present.
        pattern: String,
        /// Flags source.
        flags: String,
        /// Exact UTF-16 pattern units when the literal contains an unpaired
        /// surrogate (ECMA-262 §22.2.6.13 `[[OriginalSource]]`).
        units: Option<Vec<u16>>,
    },
    Template {
        /// `None` when the chunk contains an invalid escape sequence.
        cooked: Option<String>,
        /// Verbatim source text of the chunk, escape sequences unprocessed
        /// (ECMA-262 §12.8.6 `TV`/`TRV` distinction — tagged templates expose it).
        raw: String,
        tail: bool,
    },
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBrack,
    RBrack,
    Dot,
    Spread,
    Semi,
    Comma,
    Colon,
    /// `@` decorator introducer.
    At,
    Question,
    QDot,
    Qq,
    Arrow,
    Inc,
    Dec,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    StarStar,
    Amp,
    Pipe,
    Caret,
    Tilde,
    Bang,
    Eq,
    EqEq,
    EqEqEq,
    Ne,
    NeEq,
    Lt,
    Gt,
    Lte,
    Gte,
    Shl,
    Shr,
    UShr,
    AndAnd,
    OrOr,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    StarStarEq,
    AmpEq,
    PipeEq,
    CaretEq,
    ShlEq,
    ShrEq,
    UShrEq,
    /// `&&=`
    AndAndEq,
    /// `||=`
    OrOrEq,
    /// `??=`
    QqEq,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Token {
    pub kind: Tok,
    pub newline_before: bool,
    pub offset: usize,
    /// Byte offset just past the token's last byte. A function's
    /// `[[SourceText]]` ends at the closing brace, whose end this records.
    pub end: usize,
    /// The token's identifier text was written with a Unicode escape.
    /// Contextual keywords (`from`, `as`) reject that spelling.
    pub escaped: bool,
}

pub(crate) struct Lexer<'a> {
    src: &'a str,
    /// Set when `src` is transcoded source text: maps sentinel offsets back to
    /// the exact unpaired surrogate units they stand for.
    transcoded: Option<&'a Transcoded>,
    i: usize,
    template: bool,
    /// Whether any real token has been emitted — before the first one the
    /// file-start run of whitespace and comments still counts as the start
    /// of the source text, where annex-B `-->` comments open freely
    /// (ECMA-262 §B.1.3).
    seen_token: bool,
    /// Set by [`Self::read_ident`] when the identifier used a Unicode escape.
    ident_escaped: bool,
    /// Annex B HTML-like comments. Module code turns them off.
    pub(crate) allow_html_comments: bool,
}

impl<'a> Lexer<'a> {
    pub(crate) fn new(src: &'a str) -> Self {
        Self {
            src,
            transcoded: None,
            i: 0,
            template: false,
            seen_token: false,
            ident_escaped: false,
            allow_html_comments: true,
        }
    }

    /// A lexer over source text transcoded from exact UTF-16 units.
    pub(crate) fn from_transcoded(source: &'a Transcoded) -> Self {
        Self {
            src: &source.text,
            transcoded: Some(source),
            i: 0,
            template: false,
            seen_token: false,
            ident_escaped: false,
            allow_html_comments: true,
        }
    }

    pub(crate) fn source(&self) -> &'a str {
        self.src
    }

    /// Source text between byte offsets, mapping any transcoded sentinel back
    /// to the replacement character a lossy `String` could hold.
    pub(crate) fn source_text(&self, start: usize, end: usize) -> Option<String> {
        let slice = self.src.get(start..end)?;
        Some(if self.transcoded.is_some() {
            slice.replace(SURROGATE_SENTINEL, "\u{FFFD}")
        } else {
            slice.to_owned()
        })
    }

    /// The exact unpaired surrogate unit standing at byte offset `offset`.
    fn surrogate_at(&self, offset: usize) -> Option<u16> {
        self.transcoded.and_then(|source| source.unit_at(offset))
    }

    /// A literal template character. Template cooked and raw text are Rust
    /// strings, so a transcoded sentinel keeps the lossy replacement-character
    /// spelling a `String` source would have produced.
    fn literal_char(&self, ch: char) -> char {
        if ch == SURROGATE_SENTINEL && self.transcoded.is_some() {
            '\u{FFFD}'
        } else {
            ch
        }
    }

    /// The `TRV` of a template chunk between byte offsets.
    fn template_raw(&self, start: usize, end: usize) -> String {
        let slice = self.src.get(start..end).unwrap_or("");
        let slice = if self.transcoded.is_some() {
            slice.replace(SURROGATE_SENTINEL, "\u{FFFD}")
        } else {
            slice.to_owned()
        };
        normalize_trv(&slice)
    }

    /// Pushes the exact code units of `ch`, which starts at byte offset
    /// `offset`. A sentinel stands for the unpaired surrogate recorded there.
    fn push_exact(&self, units: &mut Vec<u16>, ch: char, offset: usize) {
        match self.surrogate_at(offset) {
            Some(unit) if ch == SURROGATE_SENTINEL => units.push(unit),
            _ => push_scalar(units, ch),
        }
    }

    pub(crate) fn error(&self, message: impl Into<String>) -> SyntaxError {
        SyntaxError::at(self.src, self.i, message)
    }

    pub(crate) fn read(&mut self, regexp: bool) -> Result<Token, SyntaxError> {
        if self.template {
            return self.read_template_chunk();
        }
        self.ident_escaped = false;
        let newline_before = self.skip_ws_and_comments()?;
        let offset = self.i;
        let Some(ch) = self.peek() else {
            return Ok(Token {
                kind: Tok::Eof,
                newline_before,
                offset,
                end: offset,
                escaped: false,
            });
        };
        let kind = match ch {
            '`' => {
                self.bump();
                self.template = true;
                self.seen_token = true;
                return self.read_template_chunk_from(newline_before, offset);
            }
            '/' if regexp => self.read_regexp()?,
            _ => self.read_token(ch)?,
        };
        if !matches!(kind, Tok::Eof) {
            self.seen_token = true;
        }
        Ok(Token {
            kind,
            newline_before,
            offset,
            end: self.i,
            escaped: self.ident_escaped,
        })
    }

    fn read_token(&mut self, ch: char) -> Result<Tok, SyntaxError> {
        match ch {
            '(' => Ok(self.simple(Tok::LParen)),
            ')' => Ok(self.simple(Tok::RParen)),
            '{' => Ok(self.simple(Tok::LBrace)),
            '}' => Ok(self.simple(Tok::RBrace)),
            '[' => Ok(self.simple(Tok::LBrack)),
            ']' => Ok(self.simple(Tok::RBrack)),
            ';' => Ok(self.simple(Tok::Semi)),
            ',' => Ok(self.simple(Tok::Comma)),
            ':' => Ok(self.simple(Tok::Colon)),
            '~' => Ok(self.simple(Tok::Tilde)),
            // `@` only opens a decorator; the parser rejects it everywhere
            // else (ECMA-262 proposal-decorators `Decorator : @ ...`).
            '@' => Ok(self.simple(Tok::At)),
            '?' => {
                self.bump();
                // `?.` forms the optional-chaining punctuator only when no
                // decimal digit follows the dot — `true ?.30 : false` is a
                // conditional with the fraction `.30`, not a chain
                // (ECMA-262 §12.3 OptionalChainingPunctuator lookahead).
                if self.peek() == Some('.') && !self.peek_at(1).is_some_and(|c| c.is_ascii_digit())
                {
                    self.bump();
                    Ok(Tok::QDot)
                } else if self.eat('?') {
                    if self.eat('=') {
                        Ok(Tok::QqEq)
                    } else {
                        Ok(Tok::Qq)
                    }
                } else {
                    Ok(Tok::Question)
                }
            }
            '.' => {
                self.bump();
                if self.peek() == Some('.') && self.peek_at(1) == Some('.') {
                    self.bump();
                    self.bump();
                    Ok(Tok::Spread)
                } else if self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.read_number_fraction(String::from("0."), NumericLegacy::None, false)
                } else {
                    Ok(Tok::Dot)
                }
            }
            '+' => Ok(self.multi('+', Tok::Plus, Tok::Inc, Tok::PlusEq)),
            '-' => Ok(self.multi('-', Tok::Minus, Tok::Dec, Tok::MinusEq)),
            '*' => {
                self.bump();
                if self.eat('*') {
                    if self.eat('=') {
                        Ok(Tok::StarStarEq)
                    } else {
                        Ok(Tok::StarStar)
                    }
                } else if self.eat('=') {
                    Ok(Tok::StarEq)
                } else {
                    Ok(Tok::Star)
                }
            }
            '/' => {
                self.bump();
                if self.eat('=') {
                    Ok(Tok::SlashEq)
                } else {
                    Ok(Tok::Slash)
                }
            }
            '%' => Ok(self.assign_or(Tok::Percent, Tok::PercentEq)),
            '&' => {
                self.bump();
                if self.eat('&') {
                    if self.eat('=') {
                        Ok(Tok::AndAndEq)
                    } else {
                        Ok(Tok::AndAnd)
                    }
                } else if self.eat('=') {
                    Ok(Tok::AmpEq)
                } else {
                    Ok(Tok::Amp)
                }
            }
            '|' => {
                self.bump();
                if self.eat('|') {
                    if self.eat('=') {
                        Ok(Tok::OrOrEq)
                    } else {
                        Ok(Tok::OrOr)
                    }
                } else if self.eat('=') {
                    Ok(Tok::PipeEq)
                } else {
                    Ok(Tok::Pipe)
                }
            }
            '^' => Ok(self.assign_or(Tok::Caret, Tok::CaretEq)),
            '!' => {
                self.bump();
                if self.eat('=') {
                    if self.eat('=') {
                        Ok(Tok::NeEq)
                    } else {
                        Ok(Tok::Ne)
                    }
                } else {
                    Ok(Tok::Bang)
                }
            }
            '=' => {
                self.bump();
                if self.eat('=') {
                    if self.eat('=') {
                        Ok(Tok::EqEqEq)
                    } else {
                        Ok(Tok::EqEq)
                    }
                } else if self.eat('>') {
                    Ok(Tok::Arrow)
                } else {
                    Ok(Tok::Eq)
                }
            }
            '<' => {
                self.bump();
                if self.eat('<') {
                    if self.eat('=') {
                        Ok(Tok::ShlEq)
                    } else {
                        Ok(Tok::Shl)
                    }
                } else if self.eat('=') {
                    Ok(Tok::Lte)
                } else {
                    Ok(Tok::Lt)
                }
            }
            '>' => {
                self.bump();
                if self.eat('>') {
                    if self.eat('>') {
                        if self.eat('=') {
                            Ok(Tok::UShrEq)
                        } else {
                            Ok(Tok::UShr)
                        }
                    } else if self.eat('=') {
                        Ok(Tok::ShrEq)
                    } else {
                        Ok(Tok::Shr)
                    }
                } else if self.eat('=') {
                    Ok(Tok::Gte)
                } else {
                    Ok(Tok::Gt)
                }
            }
            '"' | '\'' => self.read_string(ch),
            c if c.is_ascii_digit() => self.read_number(),
            c if is_ident_start(c) || c == '\\' => self.read_ident(),
            '#' => {
                self.bump();
                // PrivateIdentifier is `#` IdentifierName, so reserved words
                // are legal (`#yield`, `#await`). ECMA-262 §12.7.1.
                let (name, _) = self.read_identifier_name()?;
                Ok(Tok::PrivateIdent(name))
            }
            _ => Err(self.error(format!("unexpected character U+{:04X}", u32::from(ch)))),
        }
    }

    fn simple(&mut self, tok: Tok) -> Tok {
        self.bump();
        tok
    }

    fn assign_or(&mut self, bare: Tok, assign: Tok) -> Tok {
        self.bump();
        if self.eat('=') { assign } else { bare }
    }

    fn multi(&mut self, again: char, bare: Tok, twice: Tok, assign: Tok) -> Tok {
        self.bump();
        if self.eat(again) {
            twice
        } else if self.eat('=') {
            assign
        } else {
            bare
        }
    }

    fn read_ident(&mut self) -> Result<Tok, SyntaxError> {
        let (name, escaped) = self.read_identifier_name()?;
        self.ident_escaped = escaped;
        if escaped && keyword(&name).is_some() {
            return Ok(Tok::EscapedKw(name));
        }
        Ok(keyword(&name).map_or(Tok::Ident(name), Tok::Kw))
    }

    /// `IdentifierName`, including reserved words. The bool is set when any
    /// code point was written with a Unicode escape. Callers that need an
    /// `Identifier` still reject keywords themselves.
    fn read_identifier_name(&mut self) -> Result<(String, bool), SyntaxError> {
        let mut name = String::new();
        let mut escaped = false;
        loop {
            if self.peek() == Some('\\') {
                escaped = true;
                self.bump();
                let ch = self.read_unicode_escape_ident()?;
                let ok = if name.is_empty() {
                    is_ident_start(ch)
                } else {
                    is_ident_continue(ch)
                };
                if !ok {
                    return Err(self.error("invalid identifier escape"));
                }
                name.push(ch);
                continue;
            }
            let Some(ch) = self.peek() else { break };
            let ok = if name.is_empty() {
                is_ident_start(ch)
            } else {
                is_ident_continue(ch)
            };
            if !ok {
                break;
            }
            name.push(ch);
            self.bump();
        }
        if name.is_empty() {
            return Err(self.error("expected identifier"));
        }
        Ok((name, escaped))
    }

    fn read_unicode_escape_ident(&mut self) -> Result<char, SyntaxError> {
        if !self.eat('u') {
            return Err(self.error("invalid identifier escape"));
        }
        let cp = if self.eat('{') {
            let start = self.i;
            while self.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
                self.bump();
            }
            if !self.eat('}') {
                return Err(self.error("unterminated unicode escape"));
            }
            let digits = self.src.get(start..self.i.saturating_sub(1)).unwrap_or("");
            parse_hex_cp(digits).ok_or_else(|| self.error("invalid unicode escape"))?
        } else {
            let mut value = 0u32;
            for _ in 0..4 {
                let Some(h) = self.bump().filter(|c| c.is_ascii_hexdigit()) else {
                    return Err(self.error("invalid unicode escape"));
                };
                value = (value << 4) | hex_val(h);
            }
            value
        };
        char::from_u32(cp).ok_or_else(|| self.error("invalid unicode escape"))
    }

    fn read_number(&mut self) -> Result<Tok, SyntaxError> {
        let start = self.i;
        let result = self.read_number_inner();
        if result.is_ok() {
            // Spec: ECMA-262 §12.8.3 — a numeric separator is legal only
            // between two digits of the literal's radix section. The lexer
            // otherwise treats underscores as transparent digit noise, so
            // placement validation happens over the raw span.
            let span = self.src.get(start..self.i).unwrap_or("");
            if span.contains('_') && !numeric_separators_valid(span) {
                return Err(self.error("numeric separator is not allowed here"));
            }
        }
        result
    }

    fn read_number_inner(&mut self) -> Result<Tok, SyntaxError> {
        let start = self.i;
        if self.eat('0') {
            if let Some(mark) = self.peek() {
                if matches!(mark, 'x' | 'X' | 'b' | 'B' | 'o' | 'O') {
                    self.bump();
                    let digits = self.take_digits(radix_of(mark));
                    if digits.is_empty() {
                        return Err(self.error("missing digits in numeric literal"));
                    }
                    if self.peek() == Some('n') {
                        // Spec: ECMA-262 §12.8.3 (`HexBigIntLiteral` and kin).
                        let radix = radix_value(mark);
                        for ch in digits.chars() {
                            if f64::from(hex_val(ch)) >= radix {
                                return Err(
                                    self.error("digit does not fit the numeric literal radix")
                                );
                            }
                        }
                        self.bump();
                        self.reject_ident_suffix()?;
                        return Ok(Tok::BigInt(format!("0{mark}{digits}")));
                    }
                    self.reject_ident_suffix()?;
                    let value = int_from_digits(&digits, radix_value(mark))?;
                    return Ok(Tok::Number {
                        value,
                        legacy: NumericLegacy::None,
                    });
                }
            }
            let rest_start = self.i;
            let mut saw_89 = false;
            let mut saw_digit = false;
            while let Some(c) = self.peek() {
                if c == '_' {
                    self.bump();
                    continue;
                }
                if c.is_ascii_digit() {
                    saw_digit = true;
                    if c == '8' || c == '9' {
                        saw_89 = true;
                    }
                    self.bump();
                } else {
                    break;
                }
            }
            if saw_digit
                && !self
                    .peek()
                    .is_some_and(|c| c == '.' || c == 'e' || c == 'E')
            {
                // Spec: ECMA-262 §12.8.3 has no legacy-octal `BigInt` production.
                if self.peek() == Some('n') {
                    return Err(
                        self.error("BigInt suffix is not allowed on a legacy octal literal")
                    );
                }
                self.reject_ident_suffix()?;
                let text = self.src.get(rest_start..self.i).unwrap_or("");
                let digits: String = text.chars().filter(|c| *c != '_').collect();
                if saw_89 {
                    let value = parse_decimal(&digits)?;
                    return Ok(Tok::Number {
                        value,
                        legacy: NumericLegacy::NonOctalDecimal,
                    });
                }
                let value = int_from_digits(&digits, 8.0)?;
                return Ok(Tok::Number {
                    value,
                    legacy: NumericLegacy::Octal,
                });
            }
            if !saw_digit {
                let _ = start;
            }
        }
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() || c == '_' {
                self.bump();
            } else {
                break;
            }
        }
        let mut legacy = NumericLegacy::None;
        let mut text: String = self
            .src
            .get(start..self.i)
            .unwrap_or("")
            .chars()
            .filter(|c| *c != '_')
            .collect();
        if text.starts_with('0') && text.len() > 1 && !text.contains(['.', 'e', 'E']) {
            // already handled above when there is no fraction; a fraction makes it decimal.
            legacy = NumericLegacy::None;
        }
        let mut saw_fraction_or_exponent = false;
        // ECMA-262 §12.8.3 — maximal munch: the fraction dot always belongs
        // to the literal, so `255..toString` lexes `255.` then `.` member
        // access; fraction digits after the dot are optional per the grammar.
        if self.peek() == Some('.') {
            saw_fraction_or_exponent = true;
            self.bump();
            text.push('.');
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() || c == '_' {
                    if c != '_' {
                        text.push(c);
                    }
                    self.bump();
                } else {
                    break;
                }
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            saw_fraction_or_exponent = true;
            text.push(self.bump().unwrap_or('e'));
            if matches!(self.peek(), Some('+' | '-')) {
                text.push(self.bump().unwrap_or('+'));
            }
            let mut any = false;
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() || c == '_' {
                    if c != '_' {
                        text.push(c);
                    }
                    any = true;
                    self.bump();
                } else {
                    break;
                }
            }
            if !any {
                return Err(self.error("missing exponent"));
            }
        }
        if self.peek() == Some('n') {
            // Spec: ECMA-262 §12.8.3 (`DecimalBigIntLiteral` is integer-only).
            if saw_fraction_or_exponent {
                return Err(self.error("BigInt literal must be an integer"));
            }
            self.bump();
            self.reject_ident_suffix()?;
            return Ok(Tok::BigInt(text));
        }
        self.reject_ident_suffix()?;
        let value = parse_decimal(&text)?;
        Ok(Tok::Number { value, legacy })
    }

    fn read_number_fraction(
        &mut self,
        mut text: String,
        legacy: NumericLegacy,
        _dummy: bool,
    ) -> Result<Tok, SyntaxError> {
        // The leading dot is already consumed, so the literal starts one
        // byte back; the raw span still has to pass separator validation.
        let start = self.i.saturating_sub(1);
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() || c == '_' {
                if c != '_' {
                    text.push(c);
                }
                self.bump();
            } else {
                break;
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            text.push(self.bump().unwrap_or('e'));
            if matches!(self.peek(), Some('+' | '-')) {
                text.push(self.bump().unwrap_or('+'));
            }
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() || c == '_' {
                    if c != '_' {
                        text.push(c);
                    }
                    self.bump();
                } else {
                    break;
                }
            }
        }
        if self.peek() == Some('n') {
            return Err(self.error("BigInt literal must be an integer"));
        }
        self.reject_ident_suffix()?;
        let span = self.src.get(start..self.i).unwrap_or("");
        if span.contains('_') && !numeric_separators_valid(span) {
            return Err(self.error("numeric separator is not allowed here"));
        }
        Ok(Tok::Number {
            value: parse_decimal(&text)?,
            legacy,
        })
    }

    fn reject_ident_suffix(&mut self) -> Result<(), SyntaxError> {
        if self.peek().is_some_and(is_ident_start) {
            return Err(self.error("identifier cannot follow a numeric literal"));
        }
        Ok(())
    }

    fn take_digits(&mut self, hex: bool) -> String {
        let mut out = String::new();
        while let Some(c) = self.peek() {
            if c == '_' {
                self.bump();
                continue;
            }
            let ok = if hex {
                c.is_ascii_hexdigit()
            } else {
                c.is_ascii_digit()
            };
            if !ok {
                break;
            }
            out.push(c);
            self.bump();
        }
        out
    }

    fn read_string(&mut self, quote: char) -> Result<Tok, SyntaxError> {
        self.bump();
        let (value, legacy, units, escaped) = self.scan_quoted(quote, false)?;
        Ok(Tok::String {
            value,
            legacy_octal_escape: legacy,
            units,
            escaped,
        })
    }

    fn scan_quoted(&mut self, quote: char, template: bool) -> Result<ScannedString, SyntaxError> {
        let mut units = Vec::new();
        let mut legacy = false;
        let mut escaped = false;
        loop {
            let ch_start = self.i;
            let Some(ch) = self.bump() else {
                return Err(self.error(if template {
                    "unterminated template"
                } else {
                    "unterminated string"
                }));
            };
            if !template && ch == quote {
                break;
            }
            if ch == '\\' {
                escaped = true;
                let esc_start = self.i;
                let Some(esc) = self.bump() else {
                    return Err(self.error("unterminated escape"));
                };
                match esc {
                    'n' => push_scalar(&mut units, '\n'),
                    'r' => push_scalar(&mut units, '\r'),
                    't' => push_scalar(&mut units, '\t'),
                    'b' => push_scalar(&mut units, '\u{0008}'),
                    'f' => push_scalar(&mut units, '\u{000c}'),
                    'v' => push_scalar(&mut units, '\u{000b}'),
                    '0' if !self.peek().is_some_and(|c| c.is_ascii_digit()) => {
                        push_scalar(&mut units, '\0');
                    }
                    'x' => push_scalar(&mut units, self.hex_char(2)?),
                    'u' => units.extend(self.string_unicode_units()?),
                    '\n' => {}
                    '\r' => {
                        self.eat('\n');
                    }
                    '\u{2028}' | '\u{2029}' => {}
                    c if c.is_ascii_digit() => {
                        if template {
                            // Legacy octal escapes exist only in non-strict
                            // string literals — the template grammar excludes
                            // them in every mode, tagged or not (ECMA-262
                            // §12.9.6 with Annex B.1.2 scoping).
                            return Err(self.error("octal escape in template literal"));
                        }
                        legacy = true;
                        if c == '8' || c == '9' {
                            // `NonOctalDecimalEscapeSequence :: 8 | 9` is the
                            // digit itself, and consumes no further digits
                            // (ECMA-262 §B.1.2).
                            push_scalar(&mut units, c);
                        } else {
                            push_scalar(&mut units, self.octal_escape(c)?);
                        }
                    }
                    other => self.push_exact(&mut units, other, esc_start),
                }
            } else if matches!(ch, '\n' | '\r') && !template {
                // Since the JSON superset change, U+2028 and U+2029 may
                // appear literally inside string literals; only CR and LF
                // remain terminators there (ECMA-262 §12.9.4).
                return Err(self.error("unterminated string"));
            } else {
                self.push_exact(&mut units, ch, ch_start);
            }
        }
        let (text, legacy_octal_escape, units) = finish_string_units(units, legacy);
        Ok((text, legacy_octal_escape, units, escaped))
    }

    /// One `\u` escape inside a string: a braced form is a Unicode scalar,
    /// and `\uXXXX` is a single UTF-16 code unit, including a lone surrogate
    /// (ECMA-262 §11.8.4).
    fn string_unicode_units(&mut self) -> Result<Vec<u16>, SyntaxError> {
        if self.eat('{') {
            let start = self.i;
            while self.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
                self.bump();
            }
            if !self.eat('}') {
                return Err(self.error("unterminated unicode escape"));
            }
            let digits = self.src.get(start..self.i.saturating_sub(1)).unwrap_or("");
            let cp = parse_hex_cp(digits).ok_or_else(|| self.error("invalid unicode escape"))?;
            let ch = char::from_u32(cp).ok_or_else(|| self.error("invalid unicode escape"))?;
            let mut buf = [0u16; 2];
            return Ok(ch.encode_utf16(&mut buf).to_vec());
        }
        let mut value = 0u32;
        for _ in 0..4 {
            let Some(h) = self.bump().filter(|c| c.is_ascii_hexdigit()) else {
                return Err(self.error("invalid hex escape"));
            };
            value = (value << 4) | hex_val(h);
        }
        // Four hex digits fit in a code unit.
        Ok(vec![value as u16])
    }

    fn hex_char(&mut self, n: usize) -> Result<char, SyntaxError> {
        let mut value = 0u32;
        for _ in 0..n {
            let Some(h) = self.bump().filter(|c| c.is_ascii_hexdigit()) else {
                return Err(self.error("invalid hex escape"));
            };
            value = (value << 4) | hex_val(h);
        }
        char::from_u32(value).ok_or_else(|| self.error("invalid hex escape"))
    }

    fn octal_escape(&mut self, first: char) -> Result<char, SyntaxError> {
        let mut value = hex_val(first);
        let mut count = 1u32;
        let limit = if first <= '3' { 3 } else { 2 };
        while count < limit {
            let Some(c) = self.peek().filter(|c| c.is_ascii_digit() && *c < '8') else {
                break;
            };
            self.bump();
            value = (value << 3) | hex_val(c);
            count += 1;
        }
        char::from_u32(value).ok_or_else(|| self.error("invalid octal escape"))
    }

    fn read_regexp(&mut self) -> Result<Tok, SyntaxError> {
        self.bump();
        let mut pattern = String::new();
        let mut units = Vec::new();
        let mut exact_units = false;
        let mut in_class = false;
        loop {
            let ch_start = self.i;
            let Some(ch) = self.bump() else {
                return Err(self.error("unterminated regular expression"));
            };
            if ch == '\\' {
                pattern.push('\\');
                units.extend([u16::from(b'\\')]);
                let next_start = self.i;
                let Some(next) = self.bump() else {
                    return Err(self.error("unterminated regular expression"));
                };
                if is_line_terminator(next) {
                    return Err(self.error("unterminated regular expression"));
                }
                pattern.push(next);
                exact_units |= self.surrogate_at(next_start).is_some();
                self.push_exact(&mut units, next, next_start);
                continue;
            }
            if is_line_terminator(ch) {
                return Err(self.error("unterminated regular expression"));
            }
            if ch == '[' {
                in_class = true;
            } else if ch == ']' {
                in_class = false;
            } else if ch == '/' && !in_class {
                break;
            }
            pattern.push(ch);
            exact_units |= self.surrogate_at(ch_start).is_some();
            self.push_exact(&mut units, ch, ch_start);
        }
        let mut flags = String::new();
        while self.peek().is_some_and(is_ident_continue) {
            if let Some(ch) = self.bump() {
                flags.push(ch);
            }
        }
        Ok(Tok::Regex {
            pattern,
            flags,
            units: exact_units.then_some(units),
        })
    }

    fn read_template_chunk(&mut self) -> Result<Token, SyntaxError> {
        let newline_before = false;
        let offset = self.i;
        self.read_template_chunk_from(newline_before, offset)
    }

    fn read_template_chunk_from(
        &mut self,
        newline_before: bool,
        offset: usize,
    ) -> Result<Token, SyntaxError> {
        let mut cooked = String::new();
        let mut cooked_ok = true;
        let raw_start = self.i;
        loop {
            let Some(ch) = self.bump() else {
                return Err(self.error("unterminated template"));
            };
            if ch == '`' {
                self.template = false;
                let raw = self.template_raw(raw_start, self.i - 1);
                return Ok(Token {
                    kind: Tok::Template {
                        cooked: cooked_ok.then_some(cooked),
                        raw,
                        tail: true,
                    },
                    newline_before,
                    offset,
                    end: self.i,
                    escaped: false,
                });
            }
            if ch == '$' && self.eat('{') {
                // A substitution switches the lexer back to ordinary ECMAScript
                // input until the parser reaches the closing brace and resumes
                // template scanning (ECMA-262 §12.8.6).
                self.template = false;
                let raw = self.template_raw(raw_start, self.i - 2);
                return Ok(Token {
                    kind: Tok::Template {
                        cooked: cooked_ok.then_some(cooked),
                        raw,
                        tail: false,
                    },
                    newline_before,
                    offset,
                    end: self.i,
                    escaped: false,
                });
            }
            if ch == '\\' {
                let Some(esc) = self.bump() else {
                    return Err(self.error("unterminated template"));
                };
                match esc {
                    'n' => {
                        if cooked_ok {
                            cooked.push('\n');
                        }
                    }
                    'r' => {
                        if cooked_ok {
                            cooked.push('\r');
                        }
                    }
                    't' => {
                        if cooked_ok {
                            cooked.push('\t');
                        }
                    }
                    'b' => {
                        if cooked_ok {
                            cooked.push('\u{0008}');
                        }
                    }
                    'f' => {
                        if cooked_ok {
                            cooked.push('\u{000c}');
                        }
                    }
                    'v' => {
                        if cooked_ok {
                            cooked.push('\u{000b}');
                        }
                    }
                    '`' | '\\' | '$' => {
                        if cooked_ok {
                            cooked.push(esc);
                        }
                    }
                    '\n' => {}
                    '\r' => {
                        self.eat('\n');
                    }
                    // A line continuation swallows every line terminator
                    // kind, separators included (ECMA-262 §12.9.6.1 — the TV
                    // of `<LS>`/`<PS>` after the reverse solidus is empty).
                    '\u{2028}' | '\u{2029}' => {}
                    // Peek, don't consume a non-hex follower. `hex_char`
                    // would swallow the closing `` ` `` of `\u0``.
                    'x' => {
                        let mut value = 0u32;
                        let mut ok = true;
                        for _ in 0..2 {
                            match self.peek() {
                                Some(h) if h.is_ascii_hexdigit() => {
                                    self.bump();
                                    value = (value << 4) | hex_val(h);
                                }
                                _ => {
                                    ok = false;
                                    break;
                                }
                            }
                        }
                        if ok && cooked_ok {
                            match char::from_u32(value) {
                                Some(ch) => cooked.push(ch),
                                None => cooked_ok = false,
                            }
                        } else if !ok {
                            cooked_ok = false;
                        }
                    }
                    'u' => {
                        if self.peek() == Some('{') {
                            self.bump();
                            let start = self.i;
                            while self.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
                                self.bump();
                            }
                            let closed = self.eat('}');
                            let digits = self
                                .src
                                .get(start..self.i.saturating_sub(usize::from(closed)))
                                .unwrap_or("");
                            let ch = closed
                                .then(|| parse_hex_cp(digits).and_then(char::from_u32))
                                .flatten();
                            if let Some(ch) = ch {
                                if cooked_ok {
                                    cooked.push(ch);
                                }
                            } else {
                                cooked_ok = false;
                            }
                        } else {
                            let mut value = 0u32;
                            let mut ok = true;
                            for _ in 0..4 {
                                match self.peek() {
                                    Some(h) if h.is_ascii_hexdigit() => {
                                        self.bump();
                                        value = (value << 4) | hex_val(h);
                                    }
                                    _ => {
                                        ok = false;
                                        break;
                                    }
                                }
                            }
                            if ok && cooked_ok {
                                match char::from_u32(value) {
                                    Some(ch) => cooked.push(ch),
                                    None => cooked_ok = false,
                                }
                            } else if !ok {
                                cooked_ok = false;
                            }
                        }
                    }
                    '0' if !self.peek().is_some_and(|c| c.is_ascii_digit()) => {
                        if cooked_ok {
                            cooked.push('\0');
                        }
                    }
                    // Legacy octal and `\8`/`\9` are not template escapes.
                    // The chunk's cooked value is undefined; an untagged
                    // template rejects that later (ECMA-262 §12.9.6).
                    c if c.is_ascii_digit() => {
                        cooked_ok = false;
                        if c < '8' {
                            let _ = self.octal_escape(c);
                        }
                    }
                    other => {
                        if cooked_ok {
                            cooked.push(self.literal_char(other));
                        }
                    }
                }
            } else if ch == '\r' {
                // The TV normalizes line terminator sequences exactly like
                // the TRV — a bare carriage return collapses with a following
                // newline into the single LF (ECMA-262 §12.9.6.1).
                self.eat('\n');
                cooked.push('\n');
            } else {
                cooked.push(self.literal_char(ch));
            }
        }
    }

    pub(crate) fn resume_template(&mut self) {
        self.template = true;
    }

    pub(crate) fn mark(&self) -> (usize, bool) {
        (self.i, self.template)
    }

    pub(crate) fn rewind(&mut self, i: usize, template: bool) {
        self.i = i;
        self.template = template;
    }

    fn skip_ws_and_comments(&mut self) -> Result<bool, SyntaxError> {
        if self.i == 0 && self.src.starts_with("#!") {
            // A hashbang comment ends at the first LineTerminator of any
            // kind — CR, LF, LS, or PS (ECMA-262 §12.5 `SingleLineCommentChar`).
            while let Some(ch) = self.peek() {
                self.bump();
                if is_line_terminator(ch) {
                    break;
                }
            }
        }
        let mut newline = false;
        loop {
            let Some(ch) = self.peek() else {
                return Ok(newline);
            };
            if ch == '\u{feff}' || is_ws(ch) {
                if is_line_terminator(ch) {
                    newline = true;
                }
                self.bump();
                continue;
            }
            if ch == '/' && self.peek_at(1) == Some('/') {
                self.bump();
                self.bump();
                while let Some(c) = self.peek() {
                    if is_line_terminator(c) {
                        break;
                    }
                    self.bump();
                }
                continue;
            }
            if ch == '/' && self.peek_at(1) == Some('*') {
                self.bump();
                self.bump();
                loop {
                    let Some(c) = self.bump() else {
                        return Err(self.error("unterminated block comment"));
                    };
                    if is_line_terminator(c) {
                        newline = true;
                    }
                    if c == '*' && self.eat('/') {
                        break;
                    }
                }
                continue;
            }
            // Annex B.1.3 HTML-like comments. Modules do not have this production.
            if self.allow_html_comments && ch == '<' && self.starts_with("<!--") {
                while let Some(c) = self.peek() {
                    if is_line_terminator(c) {
                        break;
                    }
                    self.bump();
                }
                continue;
            }
            if self.allow_html_comments
                && ch == '-'
                && (newline || !self.seen_token)
                && self.starts_with("-->")
            {
                while let Some(c) = self.peek() {
                    if is_line_terminator(c) {
                        break;
                    }
                    self.bump();
                }
                continue;
            }
            return Ok(newline);
        }
    }

    fn starts_with(&self, text: &str) -> bool {
        self.src
            .get(self.i..)
            .is_some_and(|rest| rest.starts_with(text))
    }

    fn peek(&self) -> Option<char> {
        self.src.get(self.i..)?.chars().next()
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.src.get(self.i..)?.chars().nth(n)
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.i += ch.len_utf8();
        Some(ch)
    }

    fn eat(&mut self, expected: char) -> bool {
        if self.peek() == Some(expected) {
            self.bump();
            true
        } else {
            false
        }
    }
}

/// A scanned string literal: its scalar text, whether it contains a legacy
/// octal or `\8`/`\9` escape, its UTF-16 units when it holds an unpaired
/// surrogate, and whether it spelled any escape at all.
type ScannedString = (String, bool, Option<Vec<u16>>, bool);

fn is_ident_start(ch: char) -> bool {
    ch == '$' || ch == '_' || is_xid_start(ch) || is_other_id_start(ch)
}

fn is_ident_continue(ch: char) -> bool {
    ch == '$'
        || ch == '\u{200c}'
        || ch == '\u{200d}'
        || is_xid_continue(ch)
        || is_other_id_start(ch)
        || is_other_id_continue(ch)
}

/// Grandfathered `Other_ID_Start` code points (Unicode 4.0 and 9.0) that the
/// XID properties do not cover (ECMA-262 §12.7.1, Table 61).
fn is_other_id_start(ch: char) -> bool {
    matches!(
        ch,
        '\u{1885}' | '\u{1886}' | '\u{2118}' | '\u{212e}' | '\u{309b}' | '\u{309c}'
    )
}

/// `Other_ID_Continue` code points (Unicode 4.1, 5.1, and 6.0) that
/// `XID_Continue` does not already include (ECMA-262 §12.7.1, Table 62).
fn is_other_id_continue(ch: char) -> bool {
    matches!(
        ch,
        '\u{00b7}' | '\u{0387}' | '\u{1369}'..='\u{1371}' | '\u{19da}'
    )
}

fn push_scalar(units: &mut Vec<u16>, ch: char) {
    let mut buf = [0u16; 2];
    units.extend_from_slice(ch.encode_utf16(&mut buf));
}

fn finish_string_units(units: Vec<u16>, legacy: bool) -> (String, bool, Option<Vec<u16>>) {
    match String::from_utf16(&units) {
        Ok(text) => (text, legacy, None),
        Err(_) => (String::from_utf16_lossy(&units), legacy, Some(units)),
    }
}

fn is_line_terminator(ch: char) -> bool {
    matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_ws(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\u{000b}'
            | '\u{000c}'
            | ' '
            | '\u{00a0}'
            | '\u{feff}'
            | '\n'
            | '\r'
            | '\u{2028}'
            | '\u{2029}'
    ) || ch.is_whitespace()
}

fn keyword(name: &str) -> Option<Kw> {
    Some(match name {
        "break" => Kw::Break,
        "case" => Kw::Case,
        "catch" => Kw::Catch,
        "class" => Kw::Class,
        "const" => Kw::Const,
        "continue" => Kw::Continue,
        "debugger" => Kw::Debugger,
        "default" => Kw::Default,
        "delete" => Kw::Delete,
        "do" => Kw::Do,
        "else" => Kw::Else,
        "enum" => Kw::Enum,
        "export" => Kw::Export,
        "extends" => Kw::Extends,
        "false" => Kw::False,
        "finally" => Kw::Finally,
        "for" => Kw::For,
        "function" => Kw::Function,
        "if" => Kw::If,
        "implements" => Kw::Implements,
        "import" => Kw::Import,
        "in" => Kw::In,
        "instanceof" => Kw::Instanceof,
        "interface" => Kw::Interface,
        "let" => Kw::Let,
        "new" => Kw::New,
        "null" => Kw::Null,
        "package" => Kw::Package,
        "private" => Kw::Private,
        "protected" => Kw::Protected,
        "public" => Kw::Public,
        "return" => Kw::Return,
        "static" => Kw::Static,
        "super" => Kw::Super,
        "switch" => Kw::Switch,
        "this" => Kw::This,
        "throw" => Kw::Throw,
        "true" => Kw::True,
        "try" => Kw::Try,
        "typeof" => Kw::Typeof,
        "var" => Kw::Var,
        "void" => Kw::Void,
        "while" => Kw::While,
        "with" => Kw::With,
        "yield" => Kw::Yield,
        _ => return None,
    })
}

fn hex_val(ch: char) -> u32 {
    match ch {
        '0'..='9' => u32::from(ch) - u32::from('0'),
        'a'..='f' => u32::from(ch) - u32::from('a') + 10,
        'A'..='F' => u32::from(ch) - u32::from('A') + 10,
        _ => 0,
    }
}

/// Template raw values normalize every line terminator sequence to LF —
/// the raw slice is verbatim except CRLF and lone CR both collapse
/// (ECMA-262 §12.9.6.1 — the TRV of `<CRLF>` and `<CR>` is `<LF>`).
fn normalize_trv(raw: &str) -> String {
    if !raw.contains('\r') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    out
}

fn parse_hex_cp(digits: &str) -> Option<u32> {
    if digits.is_empty() || digits.len() > 6 {
        return None;
    }
    let mut value = 0u32;
    for ch in digits.chars() {
        value = value.checked_shl(4)?.checked_add(hex_val(ch))?;
    }
    if value > 0x10_FFFF {
        return None;
    }
    Some(value)
}

/// Validate numeric-separator placement for a consumed literal span: every
/// underscore must sit between two digits valid in the literal's radix, and
/// legacy octal literals reject separators outright (ECMA-262 §12.8.3).
fn numeric_separators_valid(span: &str) -> bool {
    let chars: Vec<char> = span.chars().collect();
    let radix: u32 = if chars.len() >= 2 && chars[0] == '0' {
        match chars[1] {
            'x' | 'X' => 16,
            'b' | 'B' => 2,
            'o' | 'O' => 8,
            _ => 10,
        }
    } else {
        10
    };
    let prefixed = radix != 10;
    // Legacy octal: leading zero, decimal radix, no fraction/exponent marker.
    let legacy_octal = !prefixed
        && chars.len() > 1
        && chars[0] == '0'
        && chars[1].is_ascii_digit()
        && !chars.iter().any(|c| matches!(c, '.' | 'e' | 'E'))
        && !chars.iter().any(|c| matches!(c, '8' | '9'));
    if legacy_octal {
        return false;
    }
    let digit_ok = |c: char| -> bool {
        if prefixed {
            c.is_digit(radix)
        } else {
            c.is_ascii_digit()
        }
    };
    // Leading-zero integer sections are nonoctal decimal literals, which the
    // separator grammar excludes entirely (ECMA-262 §12.9.3).
    let int_len = chars
        .iter()
        .position(|c| matches!(c, '.' | 'e' | 'E' | 'n'))
        .unwrap_or(chars.len());
    let leading_zero_int = !prefixed
        && int_len > 1
        && chars.first() == Some(&'0')
        && chars[1..int_len].iter().any(|c| c.is_ascii_digit());
    for (index, ch) in chars.iter().enumerate() {
        if *ch != '_' {
            continue;
        }
        if index == 0 || index + 1 >= chars.len() {
            return false;
        }
        if leading_zero_int && index < int_len {
            return false;
        }
        if !digit_ok(chars[index - 1]) || !digit_ok(chars[index + 1]) {
            return false;
        }
    }
    true
}

fn radix_of(mark: char) -> bool {
    matches!(mark, 'x' | 'X')
}

fn radix_value(mark: char) -> f64 {
    match mark {
        'x' | 'X' => 16.0,
        'b' | 'B' => 2.0,
        _ => 8.0,
    }
}

fn int_from_digits(digits: &str, radix: f64) -> Result<f64, SyntaxError> {
    let mut value = 0.0f64;
    for ch in digits.chars() {
        let digit = if ch.is_ascii_digit() {
            f64::from(u32::from(ch) - u32::from('0'))
        } else {
            f64::from(hex_val(ch))
        };
        if digit >= radix {
            return Err(SyntaxError {
                message: "digit does not fit the numeric literal radix".to_owned(),
                line: 1,
                column: 1,
            });
        }
        value = value.mul_add(radix, digit);
    }
    Ok(value)
}

fn parse_decimal(text: &str) -> Result<f64, SyntaxError> {
    let parsed = text.parse::<f64>().map_err(|_| SyntaxError {
        message: "invalid numeric literal".to_owned(),
        line: 1,
        column: 1,
    })?;
    Ok(parsed)
}

pub(crate) fn allows_regexp(kind: &Tok) -> bool {
    // Spec: ECMA-262 §12 (InputElementRegExp) — after `TemplateHead` or
    // `TemplateMiddle` (`tail == false`, ending in `${`), a new expression
    // begins so `/` starts a RegularExpressionLiteral rather than division.
    !matches!(
        kind,
        Tok::Ident(_)
            | Tok::EscapedKw(_)
            | Tok::PrivateIdent(_)
            | Tok::Number { .. }
            | Tok::BigInt(_)
            | Tok::String { .. }
            | Tok::Regex { .. }
            | Tok::Template { tail: true, .. }
            | Tok::RParen
            | Tok::RBrack
            | Tok::Inc
            | Tok::Dec
            | Tok::Kw(Kw::This | Kw::Super | Kw::True | Kw::False | Kw::Null)
    )
}
