//! Clean-room `WGSL` lexer and recursive-descent parser lowering into [`ShaderModule`].
//!
//! Spec: W3C WebGPU Shading Language (WGSL) §5–§12

use std::collections::HashMap;

use crate::ir::{
    AddressSpace, AssignOp, BinaryOp, Builtin, ConstDecl, DiagnosticKind, Expr, Function,
    GlobalVar, Interpolation, IoBinding, Param, ResourceBinding, ScalarType, ShaderDiagnostic,
    ShaderError, ShaderModule, ShaderStage, SourceSpan, Stmt, StructDef, StructField, Type,
    UnaryOp,
};

const MAX_RECURSION_DEPTH: usize = 128;

#[derive(Debug, Clone, PartialEq)]
enum TokenKind {
    Ident(String),
    Int(i64),
    Uint(u32),
    Float(f32),
    At,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    Semi,
    Dot,
    Arrow,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Bang,
    Tilde,
    Amp,
    Pipe,
    Caret,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    EqEq,
    Ne,
    AndAnd,
    OrOr,
    Shl,
    Shr,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    AmpEq,
    PipeEq,
    CaretEq,
    ShlEq,
    ShrEq,
    PlusPlus,
    MinusMinus,
    Eof,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokenKind,
    span: SourceSpan,
}

struct Lexer<'a> {
    bytes: &'a [u8],
    pos: usize,
    line: u32,
    col: u32,
}

impl<'a> Lexer<'a> {
    const fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
            col: 1,
        }
    }

    const fn span(&self) -> SourceSpan {
        SourceSpan::new(self.line, self.col)
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_next(&self) -> Option<u8> {
        self.bytes.get(self.pos + 1).copied()
    }

    fn advance(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        if b == b'\n' {
            self.line = self.line.saturating_add(1);
            self.col = 1;
        } else {
            self.col = self.col.saturating_add(1);
        }
        Some(b)
    }

    fn skip_ws_and_comments(&mut self) -> Result<(), ShaderError> {
        loop {
            while let Some(b) = self.peek() {
                if b.is_ascii_whitespace() {
                    self.advance();
                } else {
                    break;
                }
            }
            if self.peek() == Some(b'/') && self.peek_next() == Some(b'/') {
                while let Some(b) = self.advance() {
                    if b == b'\n' {
                        break;
                    }
                }
                continue;
            }
            if self.peek() == Some(b'/') && self.peek_next() == Some(b'*') {
                let start = self.span();
                self.advance();
                self.advance();
                let mut depth: u32 = 1;
                while depth > 0 {
                    match (self.peek(), self.peek_next()) {
                        (Some(b'/'), Some(b'*')) => {
                            self.advance();
                            self.advance();
                            depth = depth.saturating_add(1);
                        }
                        (Some(b'*'), Some(b'/')) => {
                            self.advance();
                            self.advance();
                            depth -= 1;
                        }
                        (Some(_), _) => {
                            self.advance();
                        }
                        (None, _) => {
                            return Err(ShaderError::single(ShaderDiagnostic::at(
                                DiagnosticKind::Lex,
                                start,
                                "unterminated WGSL block comment",
                            )));
                        }
                    }
                }
                continue;
            }
            break;
        }
        Ok(())
    }

    fn lex_all(mut self) -> Result<Vec<Token>, ShaderError> {
        let mut tokens = Vec::new();
        loop {
            self.skip_ws_and_comments()?;
            let span = self.span();
            let Some(b) = self.peek() else {
                tokens.push(Token {
                    kind: TokenKind::Eof,
                    span,
                });
                return Ok(tokens);
            };

            if is_ident_start(b) {
                tokens.push(self.lex_ident(span));
                continue;
            }
            if b.is_ascii_digit()
                || (b == b'.' && self.peek_next().is_some_and(|n| n.is_ascii_digit()))
            {
                tokens.push(self.lex_number(span)?);
                continue;
            }
            tokens.push(self.lex_punct(span)?);
        }
    }

    fn lex_ident(&mut self, span: SourceSpan) -> Token {
        let start = self.pos;
        while self.peek().is_some_and(is_ident_continue) {
            self.advance();
        }
        let text = String::from_utf8_lossy(&self.bytes[start..self.pos]).into_owned();
        Token {
            kind: TokenKind::Ident(text),
            span,
        }
    }

    fn lex_number(&mut self, span: SourceSpan) -> Result<Token, ShaderError> {
        let start = self.pos;
        if self.peek() == Some(b'0') && matches!(self.peek_next(), Some(b'x' | b'X')) {
            self.advance();
            self.advance();
            let hex_start = self.pos;
            while self.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
                self.advance();
            }
            let hex_str = std::str::from_utf8(&self.bytes[hex_start..self.pos]).map_err(|_| {
                ShaderError::single(ShaderDiagnostic::at(
                    DiagnosticKind::Lex,
                    span,
                    "invalid UTF-8 in hex literal",
                ))
            })?;
            let suffix = self.consume_numeric_suffix();
            return parse_radix_literal(hex_str, 16, suffix, span);
        }

        let mut is_float = false;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.advance();
        }
        if self.peek() == Some(b'.') && self.peek_next() != Some(b'.') {
            is_float = true;
            self.advance();
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.advance();
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.advance();
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.advance();
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.advance();
            }
        }
        let num_end = self.pos;
        let suffix = self.consume_numeric_suffix();
        let text = std::str::from_utf8(&self.bytes[start..num_end]).map_err(|_| {
            ShaderError::single(ShaderDiagnostic::at(
                DiagnosticKind::Lex,
                span,
                "invalid UTF-8 in numeric literal",
            ))
        })?;

        if is_float || suffix == Some(b'f') {
            let val = text.parse::<f32>().map_err(|_| {
                ShaderError::single(ShaderDiagnostic::at(
                    DiagnosticKind::Lex,
                    span,
                    format!("invalid float literal '{text}'"),
                ))
            })?;
            return Ok(Token {
                kind: TokenKind::Float(val),
                span,
            });
        }
        parse_radix_literal(text, 10, suffix, span)
    }

    fn consume_numeric_suffix(&mut self) -> Option<u8> {
        match self.peek() {
            Some(s @ (b'u' | b'i' | b'f')) => {
                self.advance();
                Some(s)
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_lines)]
    fn lex_punct(&mut self, span: SourceSpan) -> Result<Token, ShaderError> {
        let Some(b) = self.advance() else {
            return Ok(Token {
                kind: TokenKind::Eof,
                span,
            });
        };
        let next = self.peek();
        let kind = match b {
            b'@' => TokenKind::At,
            b'(' => TokenKind::LParen,
            b')' => TokenKind::RParen,
            b'{' => TokenKind::LBrace,
            b'}' => TokenKind::RBrace,
            b'[' => TokenKind::LBracket,
            b']' => TokenKind::RBracket,
            b',' => TokenKind::Comma,
            b':' => TokenKind::Colon,
            b';' => TokenKind::Semi,
            b'.' => TokenKind::Dot,
            b'~' => TokenKind::Tilde,
            b'+' => match next {
                Some(b'=') => {
                    self.advance();
                    TokenKind::PlusEq
                }
                Some(b'+') => {
                    self.advance();
                    TokenKind::PlusPlus
                }
                _ => TokenKind::Plus,
            },
            b'-' => match next {
                Some(b'>') => {
                    self.advance();
                    TokenKind::Arrow
                }
                Some(b'=') => {
                    self.advance();
                    TokenKind::MinusEq
                }
                Some(b'-') => {
                    self.advance();
                    TokenKind::MinusMinus
                }
                _ => TokenKind::Minus,
            },
            b'*' => self.two_char(b'=', TokenKind::StarEq, TokenKind::Star),
            b'/' => self.two_char(b'=', TokenKind::SlashEq, TokenKind::Slash),
            b'%' => self.two_char(b'=', TokenKind::PercentEq, TokenKind::Percent),
            b'!' => self.two_char(b'=', TokenKind::Ne, TokenKind::Bang),
            b'=' => self.two_char(b'=', TokenKind::EqEq, TokenKind::Eq),
            b'^' => self.two_char(b'=', TokenKind::CaretEq, TokenKind::Caret),
            b'&' => match next {
                Some(b'&') => {
                    self.advance();
                    TokenKind::AndAnd
                }
                Some(b'=') => {
                    self.advance();
                    TokenKind::AmpEq
                }
                _ => TokenKind::Amp,
            },
            b'|' => match next {
                Some(b'|') => {
                    self.advance();
                    TokenKind::OrOr
                }
                Some(b'=') => {
                    self.advance();
                    TokenKind::PipeEq
                }
                _ => TokenKind::Pipe,
            },
            b'<' => match next {
                Some(b'=') => {
                    self.advance();
                    TokenKind::Le
                }
                Some(b'<') => {
                    self.advance();
                    self.two_char(b'=', TokenKind::ShlEq, TokenKind::Shl)
                }
                _ => TokenKind::Lt,
            },
            b'>' => match next {
                Some(b'=') => {
                    self.advance();
                    TokenKind::Ge
                }
                Some(b'>') => {
                    self.advance();
                    self.two_char(b'=', TokenKind::ShrEq, TokenKind::Shr)
                }
                _ => TokenKind::Gt,
            },
            other => {
                return Err(ShaderError::single(ShaderDiagnostic::at(
                    DiagnosticKind::Lex,
                    span,
                    format!("unexpected character '{}'", char::from(other)),
                )));
            }
        };
        Ok(Token { kind, span })
    }

    fn two_char(&mut self, expect: u8, matched: TokenKind, fallback: TokenKind) -> TokenKind {
        if self.peek() == Some(expect) {
            self.advance();
            matched
        } else {
            fallback
        }
    }
}

fn parse_radix_literal(
    text: &str,
    radix: u32,
    suffix: Option<u8>,
    span: SourceSpan,
) -> Result<Token, ShaderError> {
    if text.is_empty() {
        return Err(ShaderError::single(ShaderDiagnostic::at(
            DiagnosticKind::Lex,
            span,
            "empty integer literal",
        )));
    }
    match suffix {
        Some(b'u') => {
            let val = u32::from_str_radix(text, radix).map_err(|_| {
                ShaderError::single(ShaderDiagnostic::at(
                    DiagnosticKind::Lex,
                    span,
                    format!("u32 literal out of range: '{text}'"),
                ))
            })?;
            Ok(Token {
                kind: TokenKind::Uint(val),
                span,
            })
        }
        Some(b'i') | None => {
            let val = i64::from_str_radix(text, radix).map_err(|_| {
                ShaderError::single(ShaderDiagnostic::at(
                    DiagnosticKind::Lex,
                    span,
                    format!("integer literal out of range: '{text}'"),
                ))
            })?;
            Ok(Token {
                kind: TokenKind::Int(val),
                span,
            })
        }
        Some(_) => Err(ShaderError::single(ShaderDiagnostic::at(
            DiagnosticKind::Lex,
            span,
            format!("unsupported numeric suffix on '{text}'"),
        ))),
    }
}

const fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

const fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[derive(Debug, Default)]
struct ParsedAttrs {
    group: Option<u32>,
    binding: Option<u32>,
    stage: Option<ShaderStage>,
    workgroup_size: Option<[u32; 3]>,
    location: Option<u32>,
    builtin: Option<Builtin>,
    interpolation: Option<Interpolation>,
}

impl ParsedAttrs {
    fn to_io_binding(&self) -> Option<IoBinding> {
        if let Some(b) = self.builtin {
            Some(IoBinding::Builtin(b))
        } else {
            self.location.map(|index| IoBinding::Location {
                index,
                interpolation: self.interpolation,
            })
        }
    }
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    pending_gt: bool,
    depth: usize,
    aliases: HashMap<String, Type>,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            pos: 0,
            pending_gt: false,
            depth: 0,
            aliases: HashMap::new(),
        }
    }

    fn peek(&self) -> &Token {
        let idx = self.pos.min(self.tokens.len().saturating_sub(1));
        &self.tokens[idx]
    }

    fn peek_kind(&self) -> &TokenKind {
        &self.peek().kind
    }

    fn peek_span(&self) -> SourceSpan {
        self.peek().span
    }

    fn advance(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn err(&self, msg: impl Into<String>) -> ShaderError {
        ShaderError::single(ShaderDiagnostic::at(
            DiagnosticKind::Parse,
            self.peek_span(),
            msg,
        ))
    }

    fn check_ident(&self, kw: &str) -> bool {
        matches!(self.peek_kind(), TokenKind::Ident(s) if s == kw)
    }

    fn eat_ident(&mut self, kw: &str) -> bool {
        if self.check_ident(kw) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect_ident(&mut self) -> Result<String, ShaderError> {
        match self.advance().kind {
            TokenKind::Ident(s) => Ok(s),
            other => Err(ShaderError::single(ShaderDiagnostic::at(
                DiagnosticKind::Parse,
                self.peek_span(),
                format!("expected identifier, found {other:?}"),
            ))),
        }
    }

    fn expect(&mut self, expected: &TokenKind) -> Result<(), ShaderError> {
        if self.peek_kind() == expected {
            self.advance();
            Ok(())
        } else {
            Err(self.err(format!(
                "expected {expected:?}, found {:?}",
                self.peek_kind()
            )))
        }
    }

    fn expect_gt(&mut self) -> Result<(), ShaderError> {
        if self.pending_gt {
            self.pending_gt = false;
            return Ok(());
        }
        match self.peek_kind() {
            TokenKind::Gt => {
                self.advance();
                Ok(())
            }
            TokenKind::Shr => {
                self.advance();
                self.pending_gt = true;
                Ok(())
            }
            other => Err(self.err(format!("expected '>', found {other:?}"))),
        }
    }

    fn expect_u32_lit(&mut self) -> Result<u32, ShaderError> {
        let tok = self.advance();
        match tok.kind {
            TokenKind::Uint(v) => Ok(v),
            TokenKind::Int(v) => u32::try_from(v).map_err(|_| {
                ShaderError::single(ShaderDiagnostic::at(
                    DiagnosticKind::Parse,
                    tok.span,
                    format!("expected non-negative u32 literal, found {v}"),
                ))
            }),
            other => Err(ShaderError::single(ShaderDiagnostic::at(
                DiagnosticKind::Parse,
                tok.span,
                format!("expected integer literal, found {other:?}"),
            ))),
        }
    }

    fn parse_module(&mut self) -> Result<ShaderModule, ShaderError> {
        let mut module = ShaderModule::default();
        while *self.peek_kind() != TokenKind::Eof {
            if *self.peek_kind() == TokenKind::Semi {
                self.advance();
                continue;
            }
            let attrs = self.parse_attributes()?;
            if self.eat_ident("struct") {
                module.structs.push(self.parse_struct()?);
            } else if self.eat_ident("alias") {
                let name = self.expect_ident()?;
                self.expect(&TokenKind::Eq)?;
                let ty = self.parse_type()?;
                self.expect(&TokenKind::Semi)?;
                self.aliases.insert(name, ty);
            } else if self.eat_ident("const") {
                module.consts.push(self.parse_const()?);
            } else if self.eat_ident("var") {
                module.globals.push(self.parse_global_var(&attrs)?);
            } else if self.eat_ident("fn") {
                module.functions.push(self.parse_function(&attrs)?);
            } else {
                return Err(self.err(format!("unexpected top-level token {:?}", self.peek_kind())));
            }
        }
        Ok(module)
    }

    fn parse_attributes(&mut self) -> Result<ParsedAttrs, ShaderError> {
        let mut attrs = ParsedAttrs::default();
        while *self.peek_kind() == TokenKind::At {
            self.advance();
            let name = self.expect_ident()?;
            match name.as_str() {
                "vertex" => attrs.stage = Some(ShaderStage::Vertex),
                "fragment" => attrs.stage = Some(ShaderStage::Fragment),
                "compute" => attrs.stage = Some(ShaderStage::Compute),
                "group" => {
                    self.expect(&TokenKind::LParen)?;
                    attrs.group = Some(self.expect_u32_lit()?);
                    self.expect(&TokenKind::RParen)?;
                }
                "binding" => {
                    self.expect(&TokenKind::LParen)?;
                    attrs.binding = Some(self.expect_u32_lit()?);
                    self.expect(&TokenKind::RParen)?;
                }
                "location" => {
                    self.expect(&TokenKind::LParen)?;
                    attrs.location = Some(self.expect_u32_lit()?);
                    self.expect(&TokenKind::RParen)?;
                }
                "builtin" => {
                    self.expect(&TokenKind::LParen)?;
                    let bname = self.expect_ident()?;
                    self.expect(&TokenKind::RParen)?;
                    attrs.builtin = Some(parse_builtin_name(&bname, self.peek_span())?);
                }
                "interpolate" => {
                    self.expect(&TokenKind::LParen)?;
                    let mode = self.expect_ident()?;
                    attrs.interpolation = Some(match mode.as_str() {
                        "flat" => Interpolation::Flat,
                        "perspective" => Interpolation::Perspective,
                        "linear" => Interpolation::Linear,
                        _ => {
                            return Err(
                                self.err(format!("unsupported interpolation mode '{mode}'"))
                            );
                        }
                    });
                    if *self.peek_kind() == TokenKind::Comma {
                        self.advance();
                        let _sampling = self.expect_ident()?;
                    }
                    self.expect(&TokenKind::RParen)?;
                }
                "workgroup_size" => {
                    self.expect(&TokenKind::LParen)?;
                    let x = self.expect_u32_lit()?;
                    let mut y = 1;
                    let mut z = 1;
                    if *self.peek_kind() == TokenKind::Comma {
                        self.advance();
                        if *self.peek_kind() != TokenKind::RParen {
                            y = self.expect_u32_lit()?;
                            if *self.peek_kind() == TokenKind::Comma {
                                self.advance();
                                if *self.peek_kind() != TokenKind::RParen {
                                    z = self.expect_u32_lit()?;
                                }
                            }
                        }
                    }
                    self.expect(&TokenKind::RParen)?;
                    attrs.workgroup_size = Some([x, y, z]);
                }
                other => {
                    return Err(self.err(format!("unsupported WGSL attribute '@{other}'")));
                }
            }
        }
        Ok(attrs)
    }

    fn parse_struct(&mut self) -> Result<StructDef, ShaderError> {
        let name = self.expect_ident()?;
        self.expect(&TokenKind::LBrace)?;
        let mut fields = Vec::new();
        while *self.peek_kind() != TokenKind::RBrace && *self.peek_kind() != TokenKind::Eof {
            let attrs = self.parse_attributes()?;
            let field_name = self.expect_ident()?;
            self.expect(&TokenKind::Colon)?;
            let ty = self.parse_type()?;
            fields.push(StructField {
                name: field_name,
                ty,
                binding: attrs.to_io_binding(),
            });
            if *self.peek_kind() == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(&TokenKind::RBrace)?;
        if *self.peek_kind() == TokenKind::Semi {
            self.advance();
        }
        Ok(StructDef { name, fields })
    }

    fn parse_const(&mut self) -> Result<ConstDecl, ShaderError> {
        let span = self.peek_span();
        let name = self.expect_ident()?;
        let ty = if *self.peek_kind() == TokenKind::Colon {
            self.advance();
            Some(self.parse_type()?)
        } else {
            None
        };
        self.expect(&TokenKind::Eq)?;
        let init = self.parse_expr()?;
        self.expect(&TokenKind::Semi)?;
        Ok(ConstDecl {
            name,
            ty,
            init,
            span,
        })
    }

    fn parse_global_var(&mut self, attrs: &ParsedAttrs) -> Result<GlobalVar, ShaderError> {
        let span = self.peek_span();
        let address_space = if *self.peek_kind() == TokenKind::Lt {
            self.advance();
            let space_name = self.expect_ident()?;
            let space = match space_name.as_str() {
                "uniform" => AddressSpace::Uniform,
                "private" => AddressSpace::Private,
                "workgroup" => AddressSpace::Workgroup,
                "storage" => {
                    let mut read_write = false;
                    if *self.peek_kind() == TokenKind::Comma {
                        self.advance();
                        let access = self.expect_ident()?;
                        read_write = match access.as_str() {
                            "read" => false,
                            "read_write" => true,
                            _ => {
                                return Err(
                                    self.err(format!("invalid storage access mode '{access}'"))
                                );
                            }
                        };
                    }
                    AddressSpace::Storage { read_write }
                }
                _ => {
                    return Err(self.err(format!("unsupported address space '{space_name}'")));
                }
            };
            self.expect_gt()?;
            space
        } else {
            AddressSpace::Handle
        };

        let name = self.expect_ident()?;
        self.expect(&TokenKind::Colon)?;
        let ty = self.parse_type()?;
        let init = if *self.peek_kind() == TokenKind::Eq {
            self.advance();
            Some(self.parse_expr()?)
        } else {
            None
        };
        self.expect(&TokenKind::Semi)?;

        let binding = match (attrs.group, attrs.binding) {
            (Some(group), Some(binding)) => Some(ResourceBinding { group, binding }),
            (None, None) => None,
            _ => {
                return Err(ShaderError::single(ShaderDiagnostic::at(
                    DiagnosticKind::Parse,
                    span,
                    "resource variable must specify both @group and @binding",
                )));
            }
        };

        Ok(GlobalVar {
            name,
            ty,
            address_space,
            binding,
            init,
            span,
        })
    }

    fn parse_function(&mut self, attrs: &ParsedAttrs) -> Result<Function, ShaderError> {
        let span = self.peek_span();
        let name = self.expect_ident()?;
        self.expect(&TokenKind::LParen)?;
        let mut params = Vec::new();
        while *self.peek_kind() != TokenKind::RParen && *self.peek_kind() != TokenKind::Eof {
            let p_attrs = self.parse_attributes()?;
            let p_name = self.expect_ident()?;
            self.expect(&TokenKind::Colon)?;
            let ty = self.parse_type()?;
            params.push(Param {
                name: p_name,
                ty,
                binding: p_attrs.to_io_binding(),
            });
            if *self.peek_kind() == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(&TokenKind::RParen)?;

        let (return_type, return_binding) = if *self.peek_kind() == TokenKind::Arrow {
            self.advance();
            let ret_attrs = self.parse_attributes()?;
            let ret_ty = self.parse_type()?;
            (ret_ty, ret_attrs.to_io_binding())
        } else {
            (Type::Void, None)
        };

        let body = self.parse_block()?;
        Ok(Function {
            name,
            stage: attrs.stage,
            workgroup_size: attrs.workgroup_size,
            params,
            return_type,
            return_binding,
            body,
            span,
        })
    }

    fn parse_type(&mut self) -> Result<Type, ShaderError> {
        let name = self.expect_ident()?;
        self.parse_type_from_name(&name)
    }

    fn parse_type_from_name(&mut self, name: &str) -> Result<Type, ShaderError> {
        if let Some(aliased) = self.aliases.get(name) {
            return Ok(aliased.clone());
        }
        match name {
            "bool" => Ok(Type::Scalar(ScalarType::Bool)),
            "i32" => Ok(Type::Scalar(ScalarType::I32)),
            "u32" => Ok(Type::Scalar(ScalarType::U32)),
            "f32" => Ok(Type::Scalar(ScalarType::F32)),
            "vec2f" => Ok(Type::vec_f32(2)),
            "vec3f" => Ok(Type::vec_f32(3)),
            "vec4f" => Ok(Type::vec_f32(4)),
            "vec2u" => Ok(Type::vec_u32(2)),
            "vec3u" => Ok(Type::vec_u32(3)),
            "vec4u" => Ok(Type::vec_u32(4)),
            "vec2i" => Ok(Type::vec_i32(2)),
            "vec3i" => Ok(Type::vec_i32(3)),
            "vec4i" => Ok(Type::vec_i32(4)),
            "mat2x2f" => Ok(Type::Matrix {
                cols: 2,
                rows: 2,
                scalar: ScalarType::F32,
            }),
            "mat3x3f" => Ok(Type::Matrix {
                cols: 3,
                rows: 3,
                scalar: ScalarType::F32,
            }),
            "mat4x4f" => Ok(Type::Matrix {
                cols: 4,
                rows: 4,
                scalar: ScalarType::F32,
            }),
            "sampler" => Ok(Type::Sampler),
            "vec2" | "vec3" | "vec4" => {
                let size = match name {
                    "vec2" => 2,
                    "vec3" => 3,
                    _ => 4,
                };
                self.expect(&TokenKind::Lt)?;
                let elem = self.parse_scalar_type()?;
                self.expect_gt()?;
                Ok(Type::Vector { size, scalar: elem })
            }
            "mat2x2" | "mat3x3" | "mat4x4" | "mat2x3" | "mat3x2" | "mat3x4" | "mat4x3"
            | "mat2x4" | "mat4x2" => {
                let bytes = name.as_bytes();
                let cols = bytes[3] - b'0';
                let rows = bytes[5] - b'0';
                self.expect(&TokenKind::Lt)?;
                let elem = self.parse_scalar_type()?;
                self.expect_gt()?;
                Ok(Type::Matrix {
                    cols,
                    rows,
                    scalar: elem,
                })
            }
            "array" => {
                self.expect(&TokenKind::Lt)?;
                let elem = self.parse_type()?;
                let count = if *self.peek_kind() == TokenKind::Comma {
                    self.advance();
                    Some(self.expect_u32_lit()?)
                } else {
                    None
                };
                self.expect_gt()?;
                Ok(Type::Array {
                    elem: Box::new(elem),
                    count,
                })
            }
            "texture_2d" => {
                self.expect(&TokenKind::Lt)?;
                let elem = self.parse_scalar_type()?;
                self.expect_gt()?;
                Ok(Type::Texture2d(elem))
            }
            other => Ok(Type::Struct(other.to_owned())),
        }
    }

    fn parse_scalar_type(&mut self) -> Result<ScalarType, ShaderError> {
        let name = self.expect_ident()?;
        match name.as_str() {
            "bool" => Ok(ScalarType::Bool),
            "i32" => Ok(ScalarType::I32),
            "u32" => Ok(ScalarType::U32),
            "f32" => Ok(ScalarType::F32),
            _ => Err(self.err(format!("expected scalar type, found '{name}'"))),
        }
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, ShaderError> {
        self.enter_depth()?;
        self.expect(&TokenKind::LBrace)?;
        let mut stmts = Vec::new();
        while *self.peek_kind() != TokenKind::RBrace && *self.peek_kind() != TokenKind::Eof {
            if *self.peek_kind() == TokenKind::Semi {
                self.advance();
                continue;
            }
            stmts.push(self.parse_stmt()?);
        }
        self.expect(&TokenKind::RBrace)?;
        self.leave_depth();
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, ShaderError> {
        let span = self.peek_span();
        if self.eat_ident("let") || self.eat_ident("const") {
            let name = self.expect_ident()?;
            let ty = if *self.peek_kind() == TokenKind::Colon {
                self.advance();
                Some(self.parse_type()?)
            } else {
                None
            };
            self.expect(&TokenKind::Eq)?;
            let init = self.parse_expr()?;
            self.expect(&TokenKind::Semi)?;
            return Ok(Stmt::Let {
                name,
                ty,
                init,
                span,
            });
        }
        if self.eat_ident("var") {
            let stmt = self.parse_var_stmt(span)?;
            self.expect(&TokenKind::Semi)?;
            return Ok(stmt);
        }
        if self.eat_ident("if") {
            return self.parse_if_stmt(span);
        }
        if self.eat_ident("for") {
            return self.parse_for_stmt(span);
        }
        if self.eat_ident("while") {
            let cond = self.parse_expr()?;
            let body = self.parse_block()?;
            return Ok(Stmt::While { cond, body, span });
        }
        if self.eat_ident("loop") {
            let body = self.parse_block()?;
            return Ok(Stmt::Loop { body, span });
        }
        if self.eat_ident("break") {
            self.expect(&TokenKind::Semi)?;
            return Ok(Stmt::Break(span));
        }
        if self.eat_ident("continue") {
            self.expect(&TokenKind::Semi)?;
            return Ok(Stmt::Continue(span));
        }
        if self.eat_ident("discard") {
            self.expect(&TokenKind::Semi)?;
            return Ok(Stmt::Discard(span));
        }
        if self.eat_ident("return") {
            let value = if *self.peek_kind() == TokenKind::Semi {
                None
            } else {
                Some(self.parse_expr()?)
            };
            self.expect(&TokenKind::Semi)?;
            return Ok(Stmt::Return { value, span });
        }

        let stmt = self.parse_simple_stmt(span)?;
        self.expect(&TokenKind::Semi)?;
        Ok(stmt)
    }

    fn parse_var_stmt(&mut self, span: SourceSpan) -> Result<Stmt, ShaderError> {
        let name = self.expect_ident()?;
        let ty = if *self.peek_kind() == TokenKind::Colon {
            self.advance();
            Some(self.parse_type()?)
        } else {
            None
        };
        let init = if *self.peek_kind() == TokenKind::Eq {
            self.advance();
            Some(self.parse_expr()?)
        } else {
            None
        };
        Ok(Stmt::Var {
            name,
            ty,
            init,
            span,
        })
    }

    fn parse_if_stmt(&mut self, span: SourceSpan) -> Result<Stmt, ShaderError> {
        self.enter_depth()?;
        let cond = self.parse_expr()?;
        let then_block = self.parse_block()?;
        let else_block = if self.eat_ident("else") {
            if self.eat_ident("if") {
                vec![self.parse_if_stmt(self.peek_span())?]
            } else {
                self.parse_block()?
            }
        } else {
            Vec::new()
        };
        self.leave_depth();
        Ok(Stmt::If {
            cond,
            then_block,
            else_block,
            span,
        })
    }

    fn parse_for_stmt(&mut self, span: SourceSpan) -> Result<Stmt, ShaderError> {
        self.expect(&TokenKind::LParen)?;
        let init = if *self.peek_kind() == TokenKind::Semi {
            None
        } else if self.eat_ident("var") {
            Some(Box::new(self.parse_var_stmt(self.peek_span())?))
        } else if self.eat_ident("let") {
            let s = self.peek_span();
            let name = self.expect_ident()?;
            let ty = if *self.peek_kind() == TokenKind::Colon {
                self.advance();
                Some(self.parse_type()?)
            } else {
                None
            };
            self.expect(&TokenKind::Eq)?;
            let init_expr = self.parse_expr()?;
            Some(Box::new(Stmt::Let {
                name,
                ty,
                init: init_expr,
                span: s,
            }))
        } else {
            Some(Box::new(self.parse_simple_stmt(self.peek_span())?))
        };
        self.expect(&TokenKind::Semi)?;

        let cond = if *self.peek_kind() == TokenKind::Semi {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.expect(&TokenKind::Semi)?;

        let update = if *self.peek_kind() == TokenKind::RParen {
            None
        } else {
            Some(Box::new(self.parse_simple_stmt(self.peek_span())?))
        };
        self.expect(&TokenKind::RParen)?;
        let body = self.parse_block()?;
        Ok(Stmt::For {
            init,
            cond,
            update,
            body,
            span,
        })
    }

    fn parse_simple_stmt(&mut self, span: SourceSpan) -> Result<Stmt, ShaderError> {
        let lhs = self.parse_expr()?;
        if let Some(op) = self.try_assign_op() {
            let value = self.parse_expr()?;
            return Ok(Stmt::Assign {
                target: lhs,
                op,
                value,
                span,
            });
        }
        if *self.peek_kind() == TokenKind::PlusPlus {
            self.advance();
            return Ok(Stmt::Assign {
                target: lhs,
                op: AssignOp::AddAssign,
                value: Expr::IntLit(1),
                span,
            });
        }
        if *self.peek_kind() == TokenKind::MinusMinus {
            self.advance();
            return Ok(Stmt::Assign {
                target: lhs,
                op: AssignOp::SubAssign,
                value: Expr::IntLit(1),
                span,
            });
        }
        Ok(Stmt::Expr { expr: lhs, span })
    }

    fn try_assign_op(&mut self) -> Option<AssignOp> {
        let op = match self.peek_kind() {
            TokenKind::Eq => AssignOp::Assign,
            TokenKind::PlusEq => AssignOp::AddAssign,
            TokenKind::MinusEq => AssignOp::SubAssign,
            TokenKind::StarEq => AssignOp::MulAssign,
            TokenKind::SlashEq => AssignOp::DivAssign,
            TokenKind::PercentEq => AssignOp::ModAssign,
            TokenKind::AmpEq => AssignOp::BitAndAssign,
            TokenKind::PipeEq => AssignOp::BitOrAssign,
            TokenKind::CaretEq => AssignOp::BitXorAssign,
            TokenKind::ShlEq => AssignOp::ShlAssign,
            TokenKind::ShrEq => AssignOp::ShrAssign,
            _ => return None,
        };
        self.advance();
        Some(op)
    }

    fn parse_expr(&mut self) -> Result<Expr, ShaderError> {
        self.parse_prec(1)
    }

    fn parse_prec(&mut self, min_prec: u8) -> Result<Expr, ShaderError> {
        self.enter_depth()?;
        let mut lhs = self.parse_unary()?;
        while let Some((op, prec)) = binary_op_prec(self.peek_kind()) {
            if prec < min_prec {
                break;
            }
            self.advance();
            let rhs = self.parse_prec(prec + 1)?;
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        self.leave_depth();
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, ShaderError> {
        self.enter_depth()?;
        let res = match self.peek_kind() {
            TokenKind::Minus => {
                self.advance();
                let inner = self.parse_unary()?;
                Ok(Expr::Unary {
                    op: UnaryOp::Neg,
                    expr: Box::new(inner),
                })
            }
            TokenKind::Bang => {
                self.advance();
                let inner = self.parse_unary()?;
                Ok(Expr::Unary {
                    op: UnaryOp::Not,
                    expr: Box::new(inner),
                })
            }
            TokenKind::Tilde => {
                self.advance();
                let inner = self.parse_unary()?;
                Ok(Expr::Unary {
                    op: UnaryOp::BitNot,
                    expr: Box::new(inner),
                })
            }
            _ => self.parse_postfix(),
        };
        self.leave_depth();
        res
    }

    fn parse_postfix(&mut self) -> Result<Expr, ShaderError> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.peek_kind() {
                TokenKind::Dot => {
                    self.advance();
                    let field = self.expect_ident()?;
                    expr = Expr::Member {
                        base: Box::new(expr),
                        field,
                    };
                }
                TokenKind::LBracket => {
                    self.advance();
                    let index = self.parse_expr()?;
                    self.expect(&TokenKind::RBracket)?;
                    expr = Expr::Index {
                        base: Box::new(expr),
                        index: Box::new(index),
                    };
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, ShaderError> {
        let tok = self.advance();
        match tok.kind {
            TokenKind::Float(v) => Ok(Expr::FloatLit(v)),
            TokenKind::Uint(v) => Ok(Expr::UintLit(v)),
            TokenKind::Int(v) => {
                let i = i32::try_from(v).map_err(|_| {
                    ShaderError::single(ShaderDiagnostic::at(
                        DiagnosticKind::Parse,
                        tok.span,
                        format!("i32 literal out of range: {v}"),
                    ))
                })?;
                Ok(Expr::IntLit(i))
            }
            TokenKind::LParen => {
                let inner = self.parse_expr()?;
                self.expect(&TokenKind::RParen)?;
                Ok(inner)
            }
            TokenKind::Ident(name) => self.parse_ident_expr(name),
            other => Err(ShaderError::single(ShaderDiagnostic::at(
                DiagnosticKind::Parse,
                tok.span,
                format!("unexpected expression token {other:?}"),
            ))),
        }
    }

    fn parse_ident_expr(&mut self, name: String) -> Result<Expr, ShaderError> {
        if name == "true" {
            return Ok(Expr::BoolLit(true));
        }
        if name == "false" {
            return Ok(Expr::BoolLit(false));
        }

        // Parameterized type constructor like `vec4<f32>(...)` or `array<f32, 4>(...)`.
        if is_generic_type_ctor(&name) && *self.peek_kind() == TokenKind::Lt {
            let ty = self.parse_type_from_name(&name)?;
            let args = self.parse_arg_list()?;
            return Ok(Expr::TypeConstruct { ty, args });
        }

        // Non-generic scalar/vector/matrix/alias constructor like `f32(x)` or `vec2f(...)`.
        if *self.peek_kind() == TokenKind::LParen {
            if let Some(ty) = self.try_simple_ctor_type(&name) {
                let args = self.parse_arg_list()?;
                return Ok(Expr::TypeConstruct { ty, args });
            }
            let args = self.parse_arg_list()?;
            return Ok(Expr::Call { callee: name, args });
        }

        Ok(Expr::Ident(name))
    }

    fn try_simple_ctor_type(&self, name: &str) -> Option<Type> {
        if let Some(aliased) = self.aliases.get(name) {
            return Some(aliased.clone());
        }
        match name {
            "bool" => Some(Type::Scalar(ScalarType::Bool)),
            "i32" => Some(Type::Scalar(ScalarType::I32)),
            "u32" => Some(Type::Scalar(ScalarType::U32)),
            "f32" => Some(Type::Scalar(ScalarType::F32)),
            "vec2f" => Some(Type::vec_f32(2)),
            "vec3f" => Some(Type::vec_f32(3)),
            "vec4f" => Some(Type::vec_f32(4)),
            "vec2u" => Some(Type::vec_u32(2)),
            "vec3u" => Some(Type::vec_u32(3)),
            "vec4u" => Some(Type::vec_u32(4)),
            "vec2i" => Some(Type::vec_i32(2)),
            "vec3i" => Some(Type::vec_i32(3)),
            "vec4i" => Some(Type::vec_i32(4)),
            "mat2x2f" => Some(Type::Matrix {
                cols: 2,
                rows: 2,
                scalar: ScalarType::F32,
            }),
            "mat3x3f" => Some(Type::Matrix {
                cols: 3,
                rows: 3,
                scalar: ScalarType::F32,
            }),
            "mat4x4f" => Some(Type::Matrix {
                cols: 4,
                rows: 4,
                scalar: ScalarType::F32,
            }),
            _ => None,
        }
    }

    fn parse_arg_list(&mut self) -> Result<Vec<Expr>, ShaderError> {
        self.expect(&TokenKind::LParen)?;
        let mut args = Vec::new();
        while *self.peek_kind() != TokenKind::RParen && *self.peek_kind() != TokenKind::Eof {
            args.push(self.parse_expr()?);
            if *self.peek_kind() == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(&TokenKind::RParen)?;
        Ok(args)
    }

    fn enter_depth(&mut self) -> Result<(), ShaderError> {
        self.depth += 1;
        if self.depth > MAX_RECURSION_DEPTH {
            return Err(self.err("WGSL nesting depth exceeded maximum limit"));
        }
        Ok(())
    }

    const fn leave_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }
}

fn is_generic_type_ctor(name: &str) -> bool {
    matches!(
        name,
        "vec2"
            | "vec3"
            | "vec4"
            | "mat2x2"
            | "mat3x3"
            | "mat4x4"
            | "mat2x3"
            | "mat3x2"
            | "mat3x4"
            | "mat4x3"
            | "mat2x4"
            | "mat4x2"
            | "array"
    )
}

const fn binary_op_prec(kind: &TokenKind) -> Option<(BinaryOp, u8)> {
    match kind {
        TokenKind::OrOr => Some((BinaryOp::Or, 1)),
        TokenKind::AndAnd => Some((BinaryOp::And, 2)),
        TokenKind::Pipe => Some((BinaryOp::BitOr, 3)),
        TokenKind::Caret => Some((BinaryOp::BitXor, 4)),
        TokenKind::Amp => Some((BinaryOp::BitAnd, 5)),
        TokenKind::EqEq => Some((BinaryOp::Eq, 6)),
        TokenKind::Ne => Some((BinaryOp::Ne, 6)),
        TokenKind::Lt => Some((BinaryOp::Lt, 7)),
        TokenKind::Le => Some((BinaryOp::Le, 7)),
        TokenKind::Gt => Some((BinaryOp::Gt, 7)),
        TokenKind::Ge => Some((BinaryOp::Ge, 7)),
        TokenKind::Shl => Some((BinaryOp::Shl, 8)),
        TokenKind::Shr => Some((BinaryOp::Shr, 8)),
        TokenKind::Plus => Some((BinaryOp::Add, 9)),
        TokenKind::Minus => Some((BinaryOp::Sub, 9)),
        TokenKind::Star => Some((BinaryOp::Mul, 10)),
        TokenKind::Slash => Some((BinaryOp::Div, 10)),
        TokenKind::Percent => Some((BinaryOp::Mod, 10)),
        _ => None,
    }
}

fn parse_builtin_name(name: &str, span: SourceSpan) -> Result<Builtin, ShaderError> {
    match name {
        "vertex_index" => Ok(Builtin::VertexIndex),
        "instance_index" => Ok(Builtin::InstanceIndex),
        "position" => Ok(Builtin::Position),
        "front_facing" => Ok(Builtin::FrontFacing),
        "frag_depth" => Ok(Builtin::FragDepth),
        "local_invocation_id" => Ok(Builtin::LocalInvocationId),
        "global_invocation_id" => Ok(Builtin::GlobalInvocationId),
        "workgroup_id" => Ok(Builtin::WorkgroupId),
        "num_workgroups" => Ok(Builtin::NumWorkgroups),
        "local_invocation_index" => Ok(Builtin::LocalInvocationIndex),
        _ => Err(ShaderError::single(ShaderDiagnostic::at(
            DiagnosticKind::Parse,
            span,
            format!("unknown WGSL builtin '{name}'"),
        ))),
    }
}

/// Parses a `WGSL` shader source string into a [`ShaderModule`].
///
/// Spec: W3C WGSL §5–§12
///
/// # Errors
/// Returns [`ShaderError`] with structured diagnostics if lexing or parsing fails.
pub fn parse_wgsl(source: &str) -> Result<ShaderModule, ShaderError> {
    let tokens = Lexer::new(source).lex_all()?;
    let mut parser = Parser::new(tokens);
    parser.parse_module()
}
