//! Hand-written lexer and recursive-descent parser for `.aeidl` files.

use std::fmt;

use crate::ast::{
    Bound, ConstDecl, EnumDecl, Field, File, HandleDecl, IdDecl, Item, LenWidth, MessageDecl,
    MessageGroup, Primitive, StructDecl, TypeExpr, VariantDecl,
};

/// Syntax error with 1-based line and column location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// 1-based line number.
    pub line: usize,
    /// 1-based column number.
    pub col: usize,
    /// Human-readable reason.
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.col, self.message)
    }
}

impl std::error::Error for ParseError {}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokenKind {
    Ident(String),
    Int(u64),
    Doc(String),
    At,
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LAngle,
    RAngle,
    Colon,
    Semi,
    Comma,
    Eq,
    Eof,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokenKind,
    line: usize,
    col: usize,
}

/// Parses one `.aeidl` source string into a [`File`] AST.
///
/// # Errors
/// Returns [`ParseError`] on any lexical or syntactic violation.
pub fn parse_file(source: &str) -> Result<File, ParseError> {
    let tokens = lex(source)?;
    Parser { tokens, pos: 0 }.parse_file()
}

fn lex(source: &str) -> Result<Vec<Token>, ParseError> {
    let bytes = source.as_bytes();
    let mut i = 0;
    let mut line = 1_usize;
    let mut col = 1_usize;
    let mut out = Vec::new();

    while i < bytes.len() {
        let ch = bytes[i];
        if ch == b' ' || ch == b'\t' || ch == b'\r' {
            i += 1;
            col += 1;
            continue;
        }
        if ch == b'\n' {
            i += 1;
            line += 1;
            col = 1;
            continue;
        }
        if ch == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            if let Some(tok) = lex_line_comment(source, &mut i, line, &mut col) {
                out.push(tok);
            }
            continue;
        }
        if ch == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            lex_block_comment(bytes, &mut i, &mut line, &mut col)?;
            continue;
        }
        if let Some(kind) = single_punct(ch) {
            out.push(Token { kind, line, col });
            i += 1;
            col += 1;
            continue;
        }
        let start_col = col;
        if ch.is_ascii_digit() {
            out.push(lex_int(source, &mut i, line, &mut col)?);
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
                col += 1;
            }
            out.push(Token {
                kind: TokenKind::Ident(source[start..i].to_owned()),
                line,
                col: start_col,
            });
            continue;
        }
        return Err(ParseError {
            line,
            col: start_col,
            message: format!("unexpected character '{}'", ch as char),
        });
    }

    out.push(Token {
        kind: TokenKind::Eof,
        line,
        col,
    });
    Ok(out)
}

fn lex_line_comment(source: &str, i: &mut usize, line: usize, col: &mut usize) -> Option<Token> {
    let bytes = source.as_bytes();
    let start_col = *col;
    let is_doc = *i + 2 < bytes.len() && bytes[*i + 2] == b'/';
    let step = if is_doc { 3 } else { 2 };
    *i += step;
    *col += step;
    let text_start = *i;
    while *i < bytes.len() && bytes[*i] != b'\n' {
        *i += 1;
        *col += 1;
    }
    if !is_doc {
        return None;
    }
    Some(Token {
        kind: TokenKind::Doc(source[text_start..*i].trim().to_owned()),
        line,
        col: start_col,
    })
}

fn lex_block_comment(
    bytes: &[u8],
    i: &mut usize,
    line: &mut usize,
    col: &mut usize,
) -> Result<(), ParseError> {
    let start_line = *line;
    let start_col = *col;
    *i += 2;
    *col += 2;
    while *i + 1 < bytes.len() {
        if bytes[*i] == b'*' && bytes[*i + 1] == b'/' {
            *i += 2;
            *col += 2;
            return Ok(());
        }
        if bytes[*i] == b'\n' {
            *line += 1;
            *col = 1;
        } else {
            *col += 1;
        }
        *i += 1;
    }
    Err(ParseError {
        line: start_line,
        col: start_col,
        message: "unterminated block comment".to_owned(),
    })
}

const fn single_punct(ch: u8) -> Option<TokenKind> {
    match ch {
        b'@' => Some(TokenKind::At),
        b'{' => Some(TokenKind::LBrace),
        b'}' => Some(TokenKind::RBrace),
        b'(' => Some(TokenKind::LParen),
        b')' => Some(TokenKind::RParen),
        b'[' => Some(TokenKind::LBracket),
        b']' => Some(TokenKind::RBracket),
        b'<' => Some(TokenKind::LAngle),
        b'>' => Some(TokenKind::RAngle),
        b':' => Some(TokenKind::Colon),
        b';' => Some(TokenKind::Semi),
        b',' => Some(TokenKind::Comma),
        b'=' => Some(TokenKind::Eq),
        _ => None,
    }
}

fn lex_int(source: &str, i: &mut usize, line: usize, col: &mut usize) -> Result<Token, ParseError> {
    let bytes = source.as_bytes();
    let start = *i;
    let start_col = *col;
    while *i < bytes.len() && (bytes[*i].is_ascii_digit() || bytes[*i] == b'_') {
        *i += 1;
        *col += 1;
    }
    let raw = source[start..*i].replace('_', "");
    let value = raw.parse::<u64>().map_err(|_| ParseError {
        line,
        col: start_col,
        message: format!("invalid integer literal '{raw}'"),
    })?;
    Ok(Token {
        kind: TokenKind::Int(value),
        line,
        col: start_col,
    })
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> &Token {
        &self.tokens[self.pos.min(self.tokens.len().saturating_sub(1))]
    }

    fn bump(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn err(&self, message: impl Into<String>) -> ParseError {
        let tok = self.peek();
        ParseError {
            line: tok.line,
            col: tok.col,
            message: message.into(),
        }
    }

    fn take_doc(&mut self) -> Vec<String> {
        let mut doc = Vec::new();
        while let TokenKind::Doc(line) = &self.peek().kind {
            doc.push(line.clone());
            self.bump();
        }
        doc
    }

    fn expect(&mut self, expected: &TokenKind, label: &str) -> Result<(), ParseError> {
        if self.peek().kind == *expected {
            self.bump();
            Ok(())
        } else {
            Err(self.err(format!("expected {label}, found {:?}", self.peek().kind)))
        }
    }

    fn expect_ident(&mut self) -> Result<String, ParseError> {
        match self.peek().kind.clone() {
            TokenKind::Ident(name) => {
                self.bump();
                Ok(name)
            }
            _ => Err(self.err(format!("expected identifier, found {:?}", self.peek().kind))),
        }
    }

    fn expect_keyword(&mut self, kw: &str) -> Result<(), ParseError> {
        let tok = self.peek().clone();
        if matches!(&tok.kind, TokenKind::Ident(s) if s == kw) {
            self.bump();
            Ok(())
        } else {
            Err(self.err(format!("expected '{kw}', found {:?}", tok.kind)))
        }
    }

    fn expect_int(&mut self) -> Result<u64, ParseError> {
        match self.peek().kind {
            TokenKind::Int(val) => {
                self.bump();
                Ok(val)
            }
            _ => Err(self.err(format!("expected integer, found {:?}", self.peek().kind))),
        }
    }

    fn expect_u16_attr(&mut self, attr: &str) -> Result<u16, ParseError> {
        self.expect(&TokenKind::At, "'@'")?;
        self.expect_keyword(attr)?;
        self.expect(&TokenKind::LParen, "'('")?;
        let val = self.expect_int()?;
        let val = u16::try_from(val).map_err(|_| self.err(format!("@{attr} must fit in u16")))?;
        self.expect(&TokenKind::RParen, "')'")?;
        Ok(val)
    }

    fn expect_u8_tag(&mut self) -> Result<u8, ParseError> {
        let raw = self.expect_int()?;
        u8::try_from(raw).map_err(|_| self.err("wire tag must fit in 0..=255"))
    }

    fn parse_file(&mut self) -> Result<File, ParseError> {
        let mut imports = Vec::new();
        let mut doc = self.take_doc();

        while matches!(&self.peek().kind, TokenKind::Ident(s) if s == "import") {
            if !doc.is_empty() {
                return Err(self.err("doc comment cannot precede import declaration"));
            }
            self.bump();
            imports.push(self.expect_ident()?);
            self.expect(&TokenKind::Semi, "';'")?;
            doc = self.take_doc();
        }

        self.expect_keyword("interface")?;
        let name = self.expect_ident()?;
        let id = self.expect_u16_attr("id")?;
        let version = self.expect_u16_attr("version")?;
        let legacy_header = if self.peek().kind == TokenKind::At {
            self.bump();
            self.expect_keyword("legacy_header")?;
            true
        } else {
            false
        };
        self.expect(&TokenKind::LBrace, "'{'")?;

        let mut items = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unterminated interface body"));
            }
            items.push(self.parse_item()?);
        }
        self.bump();
        if self.peek().kind != TokenKind::Eof {
            return Err(self.err("expected end of file after interface body"));
        }

        Ok(File {
            doc,
            imports,
            name,
            id,
            version,
            legacy_header,
            items,
        })
    }

    fn parse_item(&mut self) -> Result<Item, ParseError> {
        let doc = self.take_doc();
        let kw = self.expect_ident()?;
        match kw.as_str() {
            "const" => {
                let name = self.expect_ident()?;
                self.expect(&TokenKind::Eq, "'='")?;
                let value = self.expect_int()?;
                self.expect(&TokenKind::Semi, "';'")?;
                Ok(Item::Const(ConstDecl { doc, name, value }))
            }
            "id" => {
                let name = self.expect_ident()?;
                let nonzero = if self.peek().kind == TokenKind::At {
                    self.bump();
                    self.expect_keyword("nonzero")?;
                    true
                } else {
                    false
                };
                self.expect(&TokenKind::Semi, "';'")?;
                Ok(Item::Id(IdDecl { doc, name, nonzero }))
            }
            "handle" => {
                let name = self.expect_ident()?;
                self.expect(&TokenKind::Semi, "';'")?;
                Ok(Item::Handle(HandleDecl { doc, name }))
            }
            "enum" => Ok(Item::Enum(self.parse_enum(doc)?)),
            "struct" => Ok(Item::Struct(self.parse_struct(doc)?)),
            "messages" => Ok(Item::Messages(self.parse_messages(doc)?)),
            other => Err(self.err(format!("unexpected declaration keyword '{other}'"))),
        }
    }

    fn parse_enum(&mut self, doc: Vec<String>) -> Result<EnumDecl, ParseError> {
        let name = self.expect_ident()?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut variants = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            let vdoc = self.take_doc();
            if self.peek().kind == TokenKind::RBrace {
                return Err(self.err("doc comment without enum variant"));
            }
            let vname = self.expect_ident()?;
            let payload = if self.peek().kind == TokenKind::LParen {
                self.bump();
                let ty = self.parse_type()?;
                self.expect(&TokenKind::RParen, "')'")?;
                Some(ty)
            } else {
                None
            };
            self.expect(&TokenKind::Eq, "'='")?;
            let tag = self.expect_u8_tag()?;
            self.expect(&TokenKind::Comma, "','")?;
            variants.push(VariantDecl {
                doc: vdoc,
                name: vname,
                payload,
                tag,
            });
        }
        self.bump();
        Ok(EnumDecl {
            doc,
            name,
            variants,
        })
    }

    fn parse_struct(&mut self, doc: Vec<String>) -> Result<StructDecl, ParseError> {
        let name = self.expect_ident()?;
        let fields = self.parse_fields()?;
        Ok(StructDecl { doc, name, fields })
    }

    fn parse_messages(&mut self, doc: Vec<String>) -> Result<MessageGroup, ParseError> {
        let name = self.expect_ident()?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut messages = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            let mdoc = self.take_doc();
            if self.peek().kind == TokenKind::RBrace {
                return Err(self.err("doc comment without message declaration"));
            }
            let mname = self.expect_ident()?;
            self.expect(&TokenKind::Eq, "'='")?;
            let tag = self.expect_u8_tag()?;
            let handshake = if self.peek().kind == TokenKind::At {
                self.bump();
                self.expect_keyword("handshake")?;
                true
            } else {
                false
            };
            let fields = self.parse_fields()?;
            messages.push(MessageDecl {
                doc: mdoc,
                name: mname,
                tag,
                handshake,
                fields,
            });
        }
        self.bump();
        Ok(MessageGroup {
            doc,
            name,
            messages,
        })
    }

    fn parse_fields(&mut self) -> Result<Vec<Field>, ParseError> {
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut fields = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            let fdoc = self.take_doc();
            if self.peek().kind == TokenKind::RBrace {
                return Err(self.err("doc comment without field declaration"));
            }
            let fname = self.expect_ident()?;
            self.expect(&TokenKind::Colon, "':'")?;
            let ty = self.parse_type()?;
            self.expect(&TokenKind::Comma, "','")?;
            fields.push(Field {
                doc: fdoc,
                name: fname,
                ty,
            });
        }
        self.bump();
        Ok(fields)
    }

    fn parse_bound(&mut self) -> Result<Bound, ParseError> {
        self.expect(&TokenKind::LBracket, "'['")?;
        let bound = match self.peek().kind.clone() {
            TokenKind::Int(val) => {
                self.bump();
                Bound::Literal(val)
            }
            TokenKind::Ident(name) => {
                self.bump();
                Bound::Const(name)
            }
            _ => {
                return Err(self.err(format!(
                    "expected bound integer or constant, found {:?}",
                    self.peek().kind
                )));
            }
        };
        self.expect(&TokenKind::RBracket, "']'")?;
        Ok(bound)
    }

    fn parse_type(&mut self) -> Result<TypeExpr, ParseError> {
        let name = self.expect_ident()?;
        match name.as_str() {
            "bool" => Ok(TypeExpr::Prim(Primitive::Bool)),
            "u8" => Ok(TypeExpr::Prim(Primitive::U8)),
            "u16" => Ok(TypeExpr::Prim(Primitive::U16)),
            "u32" => Ok(TypeExpr::Prim(Primitive::U32)),
            "u64" => Ok(TypeExpr::Prim(Primitive::U64)),
            "i32" => Ok(TypeExpr::Prim(Primitive::I32)),
            "i64" => Ok(TypeExpr::Prim(Primitive::I64)),
            "f32" => Ok(TypeExpr::Prim(Primitive::F32)),
            "f64" => Ok(TypeExpr::Prim(Primitive::F64)),
            "string" => Ok(TypeExpr::String(self.parse_bound()?, LenWidth::U32)),
            "string16" => Ok(TypeExpr::String(self.parse_bound()?, LenWidth::U16)),
            "bytes" => Ok(TypeExpr::Bytes(self.parse_bound()?, LenWidth::U32)),
            "bytes16" => Ok(TypeExpr::Bytes(self.parse_bound()?, LenWidth::U16)),
            "vec" => {
                self.expect(&TokenKind::LAngle, "'<'")?;
                let inner = self.parse_type()?;
                self.expect(&TokenKind::RAngle, "'>'")?;
                let bound = self.parse_bound()?;
                Ok(TypeExpr::Vec(Box::new(inner), bound, LenWidth::U32))
            }
            "vec16" => {
                self.expect(&TokenKind::LAngle, "'<'")?;
                let inner = self.parse_type()?;
                self.expect(&TokenKind::RAngle, "'>'")?;
                let bound = self.parse_bound()?;
                Ok(TypeExpr::Vec(Box::new(inner), bound, LenWidth::U16))
            }
            "option" => {
                self.expect(&TokenKind::LAngle, "'<'")?;
                let inner = self.parse_type()?;
                self.expect(&TokenKind::RAngle, "'>'")?;
                Ok(TypeExpr::Option(Box::new(inner)))
            }
            "owned" => Ok(TypeExpr::Owned(self.expect_ident()?)),
            other => Ok(TypeExpr::Named(other.to_owned())),
        }
    }
}
