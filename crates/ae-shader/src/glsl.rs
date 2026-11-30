//! Clean-room `GLSL ES 3.00` lexer and parser lowering WebGL shaders into [`ShaderModule`].
//!
//! Spec: Khronos OpenGL ES Shading Language 3.00 Specification

use std::collections::{HashMap, HashSet};

use crate::ir::{
    AddressSpace, AssignOp, BinaryOp, Builtin, ConstDecl, DiagnosticKind, Expr, Function,
    GlobalVar, IoBinding, Param, ResourceBinding, ScalarType, ShaderDiagnostic, ShaderError,
    ShaderModule, ShaderStage, SourceSpan, Stmt, StructDef, StructField, Type, UnaryOp,
};

const MAX_RECURSION_DEPTH: usize = 128;

#[derive(Debug, Clone, PartialEq)]
enum TokKind {
    Ident(String),
    Int(i32),
    Uint(u32),
    Float(f32),
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Semi,
    Dot,
    Question,
    Colon,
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
    PlusPlus,
    MinusMinus,
    Eof,
}

#[derive(Debug, Clone)]
struct Tok {
    kind: TokKind,
    span: SourceSpan,
}

struct GlslLexer<'a> {
    bytes: &'a [u8],
    pos: usize,
    line: u32,
    col: u32,
}

impl<'a> GlslLexer<'a> {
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

    fn skip_ws_comments_directives(&mut self) -> Result<(), ShaderError> {
        loop {
            while self.peek().is_some_and(|b| b.is_ascii_whitespace()) {
                self.advance();
            }
            if self.peek() == Some(b'#') {
                // Skip `#version 300 es` / `#extension` / `#pragma` preprocessor lines.
                let start = self.pos;
                while let Some(b) = self.advance() {
                    if b == b'\n' {
                        break;
                    }
                }
                let line = String::from_utf8_lossy(&self.bytes[start..self.pos]);
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix("#version") {
                    let ver = rest.trim();
                    if ver != "300 es" && ver != "300" {
                        return Err(ShaderError::single(ShaderDiagnostic::at(
                            DiagnosticKind::Lex,
                            self.span(),
                            format!("unsupported GLSL version '{ver}' (expected '300 es')"),
                        )));
                    }
                }
                continue;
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
                loop {
                    match (self.peek(), self.peek_next()) {
                        (Some(b'*'), Some(b'/')) => {
                            self.advance();
                            self.advance();
                            break;
                        }
                        (Some(_), _) => {
                            self.advance();
                        }
                        (None, _) => {
                            return Err(ShaderError::single(ShaderDiagnostic::at(
                                DiagnosticKind::Lex,
                                start,
                                "unterminated GLSL block comment",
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

    fn lex_all(mut self) -> Result<Vec<Tok>, ShaderError> {
        let mut out = Vec::new();
        loop {
            self.skip_ws_comments_directives()?;
            let span = self.span();
            let Some(b) = self.peek() else {
                out.push(Tok {
                    kind: TokKind::Eof,
                    span,
                });
                return Ok(out);
            };
            if b.is_ascii_alphabetic() || b == b'_' {
                let start = self.pos;
                while self
                    .peek()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_')
                {
                    self.advance();
                }
                let text = String::from_utf8_lossy(&self.bytes[start..self.pos]).into_owned();
                out.push(Tok {
                    kind: TokKind::Ident(text),
                    span,
                });
                continue;
            }
            if b.is_ascii_digit()
                || (b == b'.' && self.peek_next().is_some_and(|c| c.is_ascii_digit()))
            {
                out.push(self.lex_num(span)?);
                continue;
            }
            out.push(self.lex_punct(span)?);
        }
    }

    fn lex_num(&mut self, span: SourceSpan) -> Result<Tok, ShaderError> {
        let start = self.pos;
        let mut is_float = false;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.advance();
        }
        if self.peek() == Some(b'.') {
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
        let end = self.pos;
        let suffix = match self.peek() {
            Some(c @ (b'u' | b'U' | b'f' | b'F')) => {
                self.advance();
                Some(c.to_ascii_lowercase())
            }
            _ => None,
        };
        let text = std::str::from_utf8(&self.bytes[start..end]).map_err(|_| {
            ShaderError::single(ShaderDiagnostic::at(
                DiagnosticKind::Lex,
                span,
                "invalid UTF-8 in GLSL number",
            ))
        })?;
        if is_float || suffix == Some(b'f') {
            let v = text.parse::<f32>().map_err(|_| {
                ShaderError::single(ShaderDiagnostic::at(
                    DiagnosticKind::Lex,
                    span,
                    format!("invalid GLSL float '{text}'"),
                ))
            })?;
            return Ok(Tok {
                kind: TokKind::Float(v),
                span,
            });
        }
        if suffix == Some(b'u') {
            let v = text.parse::<u32>().map_err(|_| {
                ShaderError::single(ShaderDiagnostic::at(
                    DiagnosticKind::Lex,
                    span,
                    format!("invalid GLSL uint '{text}'"),
                ))
            })?;
            return Ok(Tok {
                kind: TokKind::Uint(v),
                span,
            });
        }
        let v = text.parse::<i32>().map_err(|_| {
            ShaderError::single(ShaderDiagnostic::at(
                DiagnosticKind::Lex,
                span,
                format!("invalid GLSL int '{text}'"),
            ))
        })?;
        Ok(Tok {
            kind: TokKind::Int(v),
            span,
        })
    }

    fn lex_punct(&mut self, span: SourceSpan) -> Result<Tok, ShaderError> {
        let Some(b) = self.advance() else {
            return Ok(Tok {
                kind: TokKind::Eof,
                span,
            });
        };
        let next = self.peek();
        let kind = match b {
            b'(' => TokKind::LParen,
            b')' => TokKind::RParen,
            b'{' => TokKind::LBrace,
            b'}' => TokKind::RBrace,
            b'[' => TokKind::LBracket,
            b']' => TokKind::RBracket,
            b',' => TokKind::Comma,
            b';' => TokKind::Semi,
            b'.' => TokKind::Dot,
            b'?' => TokKind::Question,
            b':' => TokKind::Colon,
            b'~' => TokKind::Tilde,
            b'^' => TokKind::Caret,
            b'+' => match next {
                Some(b'=') => {
                    self.advance();
                    TokKind::PlusEq
                }
                Some(b'+') => {
                    self.advance();
                    TokKind::PlusPlus
                }
                _ => TokKind::Plus,
            },
            b'-' => match next {
                Some(b'=') => {
                    self.advance();
                    TokKind::MinusEq
                }
                Some(b'-') => {
                    self.advance();
                    TokKind::MinusMinus
                }
                _ => TokKind::Minus,
            },
            b'*' => self.two(b'=', TokKind::StarEq, TokKind::Star),
            b'/' => self.two(b'=', TokKind::SlashEq, TokKind::Slash),
            b'%' => self.two(b'=', TokKind::PercentEq, TokKind::Percent),
            b'!' => self.two(b'=', TokKind::Ne, TokKind::Bang),
            b'=' => self.two(b'=', TokKind::EqEq, TokKind::Eq),
            b'&' => self.two(b'&', TokKind::AndAnd, TokKind::Amp),
            b'|' => self.two(b'|', TokKind::OrOr, TokKind::Pipe),
            b'<' => match next {
                Some(b'=') => {
                    self.advance();
                    TokKind::Le
                }
                Some(b'<') => {
                    self.advance();
                    TokKind::Shl
                }
                _ => TokKind::Lt,
            },
            b'>' => match next {
                Some(b'=') => {
                    self.advance();
                    TokKind::Ge
                }
                Some(b'>') => {
                    self.advance();
                    TokKind::Shr
                }
                _ => TokKind::Gt,
            },
            other => {
                return Err(ShaderError::single(ShaderDiagnostic::at(
                    DiagnosticKind::Lex,
                    span,
                    format!("unexpected GLSL token '{}'", char::from(other)),
                )));
            }
        };
        Ok(Tok { kind, span })
    }

    fn two(&mut self, expect: u8, matched: TokKind, fallback: TokKind) -> TokKind {
        if self.peek() == Some(expect) {
            self.advance();
            matched
        } else {
            fallback
        }
    }
}

#[derive(Debug, Clone)]
struct GlslIoVar {
    name: String,
    ty: Type,
    location: u32,
}

struct GlslParser {
    tokens: Vec<Tok>,
    pos: usize,
    stage: ShaderStage,
    depth: usize,
    inputs: Vec<GlslIoVar>,
    outputs: Vec<GlslIoVar>,
    samplers: HashSet<String>,
    struct_names: HashSet<String>,
    next_binding: u32,
}

impl GlslParser {
    fn new(tokens: Vec<Tok>, stage: ShaderStage) -> Self {
        Self {
            tokens,
            pos: 0,
            stage,
            depth: 0,
            inputs: Vec::new(),
            outputs: Vec::new(),
            samplers: HashSet::new(),
            struct_names: HashSet::new(),
            next_binding: 0,
        }
    }

    fn peek(&self) -> &Tok {
        let idx = self.pos.min(self.tokens.len().saturating_sub(1));
        &self.tokens[idx]
    }

    fn peek_kind(&self) -> &TokKind {
        &self.peek().kind
    }

    fn peek_span(&self) -> SourceSpan {
        self.peek().span
    }

    fn advance(&mut self) -> Tok {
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
        matches!(self.peek_kind(), TokKind::Ident(s) if s == kw)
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
            TokKind::Ident(s) => Ok(s),
            other => Err(self.err(format!("expected identifier, found {other:?}"))),
        }
    }

    fn expect(&mut self, kind: &TokKind) -> Result<(), ShaderError> {
        if self.peek_kind() == kind {
            self.advance();
            Ok(())
        } else {
            Err(self.err(format!("expected {kind:?}, found {:?}", self.peek_kind())))
        }
    }

    fn skip_precision_qualifiers(&mut self) {
        while matches!(
            self.peek_kind(),
            TokKind::Ident(s) if matches!(s.as_str(), "highp" | "mediump" | "lowp" | "flat" | "smooth")
        ) {
            self.advance();
        }
    }

    fn parse_module(&mut self) -> Result<ShaderModule, ShaderError> {
        let mut module = ShaderModule::default();

        while *self.peek_kind() != TokKind::Eof {
            if *self.peek_kind() == TokKind::Semi {
                self.advance();
                continue;
            }
            if self.eat_ident("precision") {
                self.skip_precision_qualifiers();
                let _ty = self.expect_ident()?;
                self.expect(&TokKind::Semi)?;
                continue;
            }
            if self.eat_ident("struct") {
                let sdef = self.parse_struct()?;
                self.struct_names.insert(sdef.name.clone());
                module.structs.push(sdef);
                continue;
            }

            let location = self.parse_optional_layout()?;
            self.skip_precision_qualifiers();

            if self.eat_ident("in") {
                self.skip_precision_qualifiers();
                let ty = self.parse_type()?;
                let name = self.expect_ident()?;
                self.expect(&TokKind::Semi)?;
                let loc = location.unwrap_or_else(|| u32::try_from(self.inputs.len()).unwrap_or(0));
                self.inputs.push(GlslIoVar {
                    name,
                    ty,
                    location: loc,
                });
                continue;
            }
            if self.eat_ident("out") {
                self.skip_precision_qualifiers();
                let ty = self.parse_type()?;
                let name = self.expect_ident()?;
                self.expect(&TokKind::Semi)?;
                let loc =
                    location.unwrap_or_else(|| u32::try_from(self.outputs.len()).unwrap_or(0));
                self.outputs.push(GlslIoVar {
                    name,
                    ty,
                    location: loc,
                });
                continue;
            }
            if self.eat_ident("uniform") {
                self.parse_uniform(&mut module)?;
                continue;
            }
            if self.eat_ident("const") {
                self.skip_precision_qualifiers();
                let span = self.peek_span();
                let ty = self.parse_type()?;
                let name = self.expect_ident()?;
                self.expect(&TokKind::Eq)?;
                let init = self.parse_expr()?;
                self.expect(&TokKind::Semi)?;
                module.consts.push(ConstDecl {
                    name,
                    ty: Some(ty),
                    init,
                    span,
                });
                continue;
            }

            let ret_ty = self.parse_type()?;
            let name = self.expect_ident()?;
            let func = self.parse_function(ret_ty, name, &mut module)?;
            module.functions.push(func);
        }

        Ok(module)
    }

    fn parse_optional_layout(&mut self) -> Result<Option<u32>, ShaderError> {
        if !self.eat_ident("layout") {
            return Ok(None);
        }
        self.expect(&TokKind::LParen)?;
        let mut loc = None;
        while *self.peek_kind() != TokKind::RParen && *self.peek_kind() != TokKind::Eof {
            let key = self.expect_ident()?;
            if *self.peek_kind() == TokKind::Eq {
                self.advance();
                let val_tok = self.advance();
                if key == "location" {
                    loc =
                        match val_tok.kind {
                            TokKind::Int(v) => Some(u32::try_from(v).map_err(|_| {
                                self.err(format!("negative GLSL layout location {v}"))
                            })?),
                            TokKind::Uint(v) => Some(v),
                            other => {
                                return Err(
                                    self.err(format!("expected integer location, found {other:?}"))
                                );
                            }
                        };
                }
            }
            if *self.peek_kind() == TokKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(&TokKind::RParen)?;
        Ok(loc)
    }

    fn parse_struct(&mut self) -> Result<StructDef, ShaderError> {
        let name = self.expect_ident()?;
        self.expect(&TokKind::LBrace)?;
        let mut fields = Vec::new();
        while *self.peek_kind() != TokKind::RBrace && *self.peek_kind() != TokKind::Eof {
            self.skip_precision_qualifiers();
            let ty = self.parse_type()?;
            let fname = self.expect_ident()?;
            self.expect(&TokKind::Semi)?;
            fields.push(StructField {
                name: fname,
                ty,
                binding: None,
            });
        }
        self.expect(&TokKind::RBrace)?;
        self.expect(&TokKind::Semi)?;
        Ok(StructDef { name, fields })
    }

    fn parse_uniform(&mut self, module: &mut ShaderModule) -> Result<(), ShaderError> {
        let span = self.peek_span();
        self.skip_precision_qualifiers();
        let ty = self.parse_type()?;
        let name = self.expect_ident()?;
        self.expect(&TokKind::Semi)?;

        if matches!(ty, Type::Texture2d(_)) {
            let tex_binding = self.alloc_binding();
            let samp_binding = self.alloc_binding();
            self.samplers.insert(name.clone());
            module.globals.push(GlobalVar {
                name: format!("{name}_tex"),
                ty: Type::Texture2d(ScalarType::F32),
                address_space: AddressSpace::Handle,
                binding: Some(ResourceBinding {
                    group: 0,
                    binding: tex_binding,
                }),
                init: None,
                span,
            });
            module.globals.push(GlobalVar {
                name: format!("{name}_sampler"),
                ty: Type::Sampler,
                address_space: AddressSpace::Handle,
                binding: Some(ResourceBinding {
                    group: 0,
                    binding: samp_binding,
                }),
                init: None,
                span,
            });
            return Ok(());
        }

        let binding = self.alloc_binding();
        module.globals.push(GlobalVar {
            name,
            ty,
            address_space: AddressSpace::Uniform,
            binding: Some(ResourceBinding { group: 0, binding }),
            init: None,
            span,
        });
        Ok(())
    }

    const fn alloc_binding(&mut self) -> u32 {
        let b = self.next_binding;
        self.next_binding = self.next_binding.saturating_add(1);
        b
    }

    fn parse_function(
        &mut self,
        ret_ty: Type,
        name: String,
        module: &mut ShaderModule,
    ) -> Result<Function, ShaderError> {
        let span = self.peek_span();
        self.expect(&TokKind::LParen)?;
        let mut params = Vec::new();
        while *self.peek_kind() != TokKind::RParen && *self.peek_kind() != TokKind::Eof {
            self.skip_precision_qualifiers();
            let pty = self.parse_type()?;
            if matches!(pty, Type::Void) && *self.peek_kind() == TokKind::RParen {
                break;
            }
            let pname = self.expect_ident()?;
            params.push(Param {
                name: pname,
                ty: pty,
                binding: None,
            });
            if *self.peek_kind() == TokKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(&TokKind::RParen)?;
        let mut body = self.parse_block()?;

        if name != "main" {
            return Ok(Function {
                name,
                stage: None,
                workgroup_size: None,
                params,
                return_type: ret_ty,
                return_binding: None,
                body,
                span,
            });
        }

        self.lower_main_entry(span, &mut body, module)
    }

    fn lower_main_entry(
        &self,
        span: SourceSpan,
        body: &mut Vec<Stmt>,
        module: &mut ShaderModule,
    ) -> Result<Function, ShaderError> {
        let mut entry_params = Vec::new();
        for inp in &self.inputs {
            entry_params.push(Param {
                name: inp.name.clone(),
                ty: inp.ty.clone(),
                binding: Some(IoBinding::Location {
                    index: inp.location,
                    interpolation: None,
                }),
            });
        }

        match self.stage {
            ShaderStage::Vertex => {
                let out_struct_name = "GlslVertexOut".to_owned();
                let mut fields = vec![StructField {
                    name: "gl_Position".to_owned(),
                    ty: Type::vec_f32(4),
                    binding: Some(IoBinding::Builtin(Builtin::Position)),
                }];
                let mut out_map = HashMap::new();
                out_map.insert("gl_Position".to_owned(), "gl_Position".to_owned());
                for out in &self.outputs {
                    fields.push(StructField {
                        name: out.name.clone(),
                        ty: out.ty.clone(),
                        binding: Some(IoBinding::Location {
                            index: out.location,
                            interpolation: None,
                        }),
                    });
                    out_map.insert(out.name.clone(), out.name.clone());
                }
                module.structs.push(StructDef {
                    name: out_struct_name.clone(),
                    fields,
                });

                let mut lowered = Vec::with_capacity(body.len() + 2);
                lowered.push(Stmt::Var {
                    name: "_ae_out".to_owned(),
                    ty: Some(Type::Struct(out_struct_name.clone())),
                    init: None,
                    span,
                });
                rewrite_stmts(body, &out_map, "_ae_out", &self.samplers);
                lowered.append(body);
                lowered.push(Stmt::Return {
                    value: Some(Expr::Ident("_ae_out".to_owned())),
                    span,
                });

                Ok(Function {
                    name: "vs_main".to_owned(),
                    stage: Some(ShaderStage::Vertex),
                    workgroup_size: None,
                    params: entry_params,
                    return_type: Type::Struct(out_struct_name),
                    return_binding: None,
                    body: lowered,
                    span,
                })
            }
            ShaderStage::Fragment => {
                let (out_name, out_ty, out_loc) = if let Some(first) = self.outputs.first() {
                    (first.name.clone(), first.ty.clone(), first.location)
                } else {
                    ("gl_FragColor".to_owned(), Type::vec_f32(4), 0)
                };
                let mut lowered = Vec::with_capacity(body.len() + 2);
                lowered.push(Stmt::Var {
                    name: out_name.clone(),
                    ty: Some(out_ty.clone()),
                    init: None,
                    span,
                });
                let empty_map = HashMap::new();
                rewrite_stmts(body, &empty_map, "", &self.samplers);
                lowered.append(body);
                lowered.push(Stmt::Return {
                    value: Some(Expr::Ident(out_name)),
                    span,
                });

                Ok(Function {
                    name: "fs_main".to_owned(),
                    stage: Some(ShaderStage::Fragment),
                    workgroup_size: None,
                    params: entry_params,
                    return_type: out_ty,
                    return_binding: Some(IoBinding::Location {
                        index: out_loc,
                        interpolation: None,
                    }),
                    body: lowered,
                    span,
                })
            }
            ShaderStage::Compute => Err(ShaderError::single(ShaderDiagnostic::at(
                DiagnosticKind::Parse,
                span,
                "GLSL ES 3.00 does not support compute shaders",
            ))),
        }
    }

    fn parse_type(&mut self) -> Result<Type, ShaderError> {
        let name = self.expect_ident()?;
        parse_glsl_type_name(&name, &self.struct_names).ok_or_else(|| {
            ShaderError::single(ShaderDiagnostic::at(
                DiagnosticKind::Parse,
                self.peek_span(),
                format!("unknown GLSL type '{name}'"),
            ))
        })
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, ShaderError> {
        self.enter_depth()?;
        self.expect(&TokKind::LBrace)?;
        let mut stmts = Vec::new();
        while *self.peek_kind() != TokKind::RBrace && *self.peek_kind() != TokKind::Eof {
            if *self.peek_kind() == TokKind::Semi {
                self.advance();
                continue;
            }
            stmts.push(self.parse_stmt()?);
        }
        self.expect(&TokKind::RBrace)?;
        self.leave_depth();
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, ShaderError> {
        let span = self.peek_span();
        if self.eat_ident("if") {
            self.expect(&TokKind::LParen)?;
            let cond = self.parse_expr()?;
            self.expect(&TokKind::RParen)?;
            let then_block = self.parse_stmt_or_block()?;
            let else_block = if self.eat_ident("else") {
                self.parse_stmt_or_block()?
            } else {
                Vec::new()
            };
            return Ok(Stmt::If {
                cond,
                then_block,
                else_block,
                span,
            });
        }
        if self.eat_ident("while") {
            self.expect(&TokKind::LParen)?;
            let cond = self.parse_expr()?;
            self.expect(&TokKind::RParen)?;
            let body = self.parse_stmt_or_block()?;
            return Ok(Stmt::While { cond, body, span });
        }
        if self.eat_ident("for") {
            return self.parse_for(span);
        }
        if self.eat_ident("break") {
            self.expect(&TokKind::Semi)?;
            return Ok(Stmt::Break(span));
        }
        if self.eat_ident("continue") {
            self.expect(&TokKind::Semi)?;
            return Ok(Stmt::Continue(span));
        }
        if self.eat_ident("discard") {
            self.expect(&TokKind::Semi)?;
            return Ok(Stmt::Discard(span));
        }
        if self.eat_ident("return") {
            let value = if *self.peek_kind() == TokKind::Semi {
                None
            } else {
                Some(self.parse_expr()?)
            };
            self.expect(&TokKind::Semi)?;
            return Ok(Stmt::Return { value, span });
        }

        if let Some(decl) = self.try_parse_local_decl(span)? {
            self.expect(&TokKind::Semi)?;
            return Ok(decl);
        }

        let stmt = self.parse_simple_stmt(span)?;
        self.expect(&TokKind::Semi)?;
        Ok(stmt)
    }

    fn parse_stmt_or_block(&mut self) -> Result<Vec<Stmt>, ShaderError> {
        if *self.peek_kind() == TokKind::LBrace {
            self.parse_block()
        } else {
            Ok(vec![self.parse_stmt()?])
        }
    }

    fn parse_for(&mut self, span: SourceSpan) -> Result<Stmt, ShaderError> {
        self.expect(&TokKind::LParen)?;
        let init = if *self.peek_kind() == TokKind::Semi {
            None
        } else if let Some(decl) = self.try_parse_local_decl(self.peek_span())? {
            Some(Box::new(decl))
        } else {
            Some(Box::new(self.parse_simple_stmt(self.peek_span())?))
        };
        self.expect(&TokKind::Semi)?;
        let cond = if *self.peek_kind() == TokKind::Semi {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.expect(&TokKind::Semi)?;
        let update = if *self.peek_kind() == TokKind::RParen {
            None
        } else {
            Some(Box::new(self.parse_simple_stmt(self.peek_span())?))
        };
        self.expect(&TokKind::RParen)?;
        let body = self.parse_stmt_or_block()?;
        Ok(Stmt::For {
            init,
            cond,
            update,
            body,
            span,
        })
    }

    fn try_parse_local_decl(&mut self, span: SourceSpan) -> Result<Option<Stmt>, ShaderError> {
        let save = self.pos;
        let is_const = self.eat_ident("const");
        self.skip_precision_qualifiers();
        let TokKind::Ident(type_name) = self.peek_kind().clone() else {
            self.pos = save;
            return Ok(None);
        };
        let Some(ty) = parse_glsl_type_name(&type_name, &self.struct_names) else {
            self.pos = save;
            return Ok(None);
        };
        self.advance();
        if !matches!(self.peek_kind(), TokKind::Ident(_)) {
            self.pos = save;
            return Ok(None);
        }
        let name = self.expect_ident()?;
        let init = if *self.peek_kind() == TokKind::Eq {
            self.advance();
            Some(self.parse_expr()?)
        } else {
            None
        };
        if is_const {
            let Some(init_expr) = init else {
                return Err(self.err("GLSL const declaration requires an initializer"));
            };
            Ok(Some(Stmt::Let {
                name,
                ty: Some(ty),
                init: init_expr,
                span,
            }))
        } else {
            Ok(Some(Stmt::Var {
                name,
                ty: Some(ty),
                init,
                span,
            }))
        }
    }

    fn parse_simple_stmt(&mut self, span: SourceSpan) -> Result<Stmt, ShaderError> {
        let lhs = self.parse_expr()?;
        let op = match self.peek_kind() {
            TokKind::Eq => Some(AssignOp::Assign),
            TokKind::PlusEq => Some(AssignOp::AddAssign),
            TokKind::MinusEq => Some(AssignOp::SubAssign),
            TokKind::StarEq => Some(AssignOp::MulAssign),
            TokKind::SlashEq => Some(AssignOp::DivAssign),
            TokKind::PercentEq => Some(AssignOp::ModAssign),
            _ => None,
        };
        if let Some(assign_op) = op {
            self.advance();
            let value = self.parse_expr()?;
            return Ok(Stmt::Assign {
                target: lhs,
                op: assign_op,
                value,
                span,
            });
        }
        if *self.peek_kind() == TokKind::PlusPlus {
            self.advance();
            return Ok(Stmt::Assign {
                target: lhs,
                op: AssignOp::AddAssign,
                value: Expr::IntLit(1),
                span,
            });
        }
        if *self.peek_kind() == TokKind::MinusMinus {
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

    fn parse_expr(&mut self) -> Result<Expr, ShaderError> {
        let cond = self.parse_prec(1)?;
        if *self.peek_kind() == TokKind::Question {
            self.advance();
            let t_expr = self.parse_expr()?;
            self.expect(&TokKind::Colon)?;
            let f_expr = self.parse_expr()?;
            return Ok(Expr::Call {
                callee: "select".to_owned(),
                args: vec![f_expr, t_expr, cond],
            });
        }
        Ok(cond)
    }

    fn parse_prec(&mut self, min_prec: u8) -> Result<Expr, ShaderError> {
        self.enter_depth()?;
        let mut lhs = self.parse_unary()?;
        while let Some((op, prec)) = glsl_binop(self.peek_kind()) {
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
            TokKind::Minus => {
                self.advance();
                let e = self.parse_unary()?;
                Ok(Expr::Unary {
                    op: UnaryOp::Neg,
                    expr: Box::new(e),
                })
            }
            TokKind::Bang => {
                self.advance();
                let e = self.parse_unary()?;
                Ok(Expr::Unary {
                    op: UnaryOp::Not,
                    expr: Box::new(e),
                })
            }
            TokKind::Tilde => {
                self.advance();
                let e = self.parse_unary()?;
                Ok(Expr::Unary {
                    op: UnaryOp::BitNot,
                    expr: Box::new(e),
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
                TokKind::Dot => {
                    self.advance();
                    let field = self.expect_ident()?;
                    expr = Expr::Member {
                        base: Box::new(expr),
                        field,
                    };
                }
                TokKind::LBracket => {
                    self.advance();
                    let idx = self.parse_expr()?;
                    self.expect(&TokKind::RBracket)?;
                    expr = Expr::Index {
                        base: Box::new(expr),
                        index: Box::new(idx),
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
            TokKind::Float(v) => Ok(Expr::FloatLit(v)),
            TokKind::Int(v) => Ok(Expr::IntLit(v)),
            TokKind::Uint(v) => Ok(Expr::UintLit(v)),
            TokKind::LParen => {
                let e = self.parse_expr()?;
                self.expect(&TokKind::RParen)?;
                Ok(e)
            }
            TokKind::Ident(name) => {
                if name == "true" {
                    return Ok(Expr::BoolLit(true));
                }
                if name == "false" {
                    return Ok(Expr::BoolLit(false));
                }
                if *self.peek_kind() == TokKind::LParen {
                    let args = self.parse_args()?;
                    if let Some(ty) = parse_glsl_ctor_type(&name) {
                        return Ok(Expr::TypeConstruct { ty, args });
                    }
                    if name == "mod" && args.len() == 2 {
                        let mut it = args.into_iter();
                        if let (Some(a), Some(b)) = (it.next(), it.next()) {
                            return Ok(Expr::Binary {
                                op: BinaryOp::Mod,
                                lhs: Box::new(a),
                                rhs: Box::new(b),
                            });
                        }
                        return Ok(Expr::Call {
                            callee: name,
                            args: Vec::new(),
                        });
                    }
                    let callee = if name == "atan" && args.len() == 2 {
                        "atan2".to_owned()
                    } else {
                        name
                    };
                    return Ok(Expr::Call { callee, args });
                }
                Ok(Expr::Ident(name))
            }
            other => Err(ShaderError::single(ShaderDiagnostic::at(
                DiagnosticKind::Parse,
                tok.span,
                format!("unexpected GLSL expression token {other:?}"),
            ))),
        }
    }

    fn parse_args(&mut self) -> Result<Vec<Expr>, ShaderError> {
        self.expect(&TokKind::LParen)?;
        let mut args = Vec::new();
        while *self.peek_kind() != TokKind::RParen && *self.peek_kind() != TokKind::Eof {
            args.push(self.parse_expr()?);
            if *self.peek_kind() == TokKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(&TokKind::RParen)?;
        Ok(args)
    }

    fn enter_depth(&mut self) -> Result<(), ShaderError> {
        self.depth += 1;
        if self.depth > MAX_RECURSION_DEPTH {
            return Err(self.err("GLSL nesting depth exceeded maximum limit"));
        }
        Ok(())
    }

    const fn leave_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }
}

fn parse_glsl_ctor_type(name: &str) -> Option<Type> {
    match name {
        "bool" => Some(Type::Scalar(ScalarType::Bool)),
        "int" => Some(Type::Scalar(ScalarType::I32)),
        "uint" => Some(Type::Scalar(ScalarType::U32)),
        "float" => Some(Type::Scalar(ScalarType::F32)),
        "vec2" => Some(Type::vec_f32(2)),
        "vec3" => Some(Type::vec_f32(3)),
        "vec4" => Some(Type::vec_f32(4)),
        "ivec2" => Some(Type::vec_i32(2)),
        "ivec3" => Some(Type::vec_i32(3)),
        "ivec4" => Some(Type::vec_i32(4)),
        "uvec2" => Some(Type::vec_u32(2)),
        "uvec3" => Some(Type::vec_u32(3)),
        "uvec4" => Some(Type::vec_u32(4)),
        "bvec2" => Some(Type::Vector {
            size: 2,
            scalar: ScalarType::Bool,
        }),
        "bvec3" => Some(Type::Vector {
            size: 3,
            scalar: ScalarType::Bool,
        }),
        "bvec4" => Some(Type::Vector {
            size: 4,
            scalar: ScalarType::Bool,
        }),
        "mat2" => Some(Type::Matrix {
            cols: 2,
            rows: 2,
            scalar: ScalarType::F32,
        }),
        "mat3" => Some(Type::Matrix {
            cols: 3,
            rows: 3,
            scalar: ScalarType::F32,
        }),
        "mat4" => Some(Type::Matrix {
            cols: 4,
            rows: 4,
            scalar: ScalarType::F32,
        }),
        _ => None,
    }
}

fn parse_glsl_type_name(name: &str, structs: &HashSet<String>) -> Option<Type> {
    if name == "void" {
        return Some(Type::Void);
    }
    if name == "sampler2D" {
        return Some(Type::Texture2d(ScalarType::F32));
    }
    if let Some(ty) = parse_glsl_ctor_type(name) {
        return Some(ty);
    }
    if structs.contains(name) {
        return Some(Type::Struct(name.to_owned()));
    }
    None
}

const fn glsl_binop(kind: &TokKind) -> Option<(BinaryOp, u8)> {
    match kind {
        TokKind::OrOr => Some((BinaryOp::Or, 1)),
        TokKind::AndAnd => Some((BinaryOp::And, 2)),
        TokKind::Pipe => Some((BinaryOp::BitOr, 3)),
        TokKind::Caret => Some((BinaryOp::BitXor, 4)),
        TokKind::Amp => Some((BinaryOp::BitAnd, 5)),
        TokKind::EqEq => Some((BinaryOp::Eq, 6)),
        TokKind::Ne => Some((BinaryOp::Ne, 6)),
        TokKind::Lt => Some((BinaryOp::Lt, 7)),
        TokKind::Le => Some((BinaryOp::Le, 7)),
        TokKind::Gt => Some((BinaryOp::Gt, 7)),
        TokKind::Ge => Some((BinaryOp::Ge, 7)),
        TokKind::Shl => Some((BinaryOp::Shl, 8)),
        TokKind::Shr => Some((BinaryOp::Shr, 8)),
        TokKind::Plus => Some((BinaryOp::Add, 9)),
        TokKind::Minus => Some((BinaryOp::Sub, 9)),
        TokKind::Star => Some((BinaryOp::Mul, 10)),
        TokKind::Slash => Some((BinaryOp::Div, 10)),
        TokKind::Percent => Some((BinaryOp::Mod, 10)),
        _ => None,
    }
}

fn rewrite_stmts(
    stmts: &mut [Stmt],
    out_fields: &HashMap<String, String>,
    out_var: &str,
    samplers: &HashSet<String>,
) {
    for stmt in stmts {
        match stmt {
            Stmt::Let { init, .. } => rewrite_expr(init, out_fields, out_var, samplers),
            Stmt::Var { init, .. } => {
                if let Some(e) = init {
                    rewrite_expr(e, out_fields, out_var, samplers);
                }
            }
            Stmt::Assign { target, value, .. } => {
                rewrite_expr(target, out_fields, out_var, samplers);
                rewrite_expr(value, out_fields, out_var, samplers);
            }
            Stmt::Expr { expr, .. } => rewrite_expr(expr, out_fields, out_var, samplers),
            Stmt::If {
                cond,
                then_block,
                else_block,
                ..
            } => {
                rewrite_expr(cond, out_fields, out_var, samplers);
                rewrite_stmts(then_block, out_fields, out_var, samplers);
                rewrite_stmts(else_block, out_fields, out_var, samplers);
            }
            Stmt::For {
                init,
                cond,
                update,
                body,
                ..
            } => {
                if let Some(s) = init {
                    rewrite_stmts(std::slice::from_mut(s), out_fields, out_var, samplers);
                }
                if let Some(c) = cond {
                    rewrite_expr(c, out_fields, out_var, samplers);
                }
                if let Some(u) = update {
                    rewrite_stmts(std::slice::from_mut(u), out_fields, out_var, samplers);
                }
                rewrite_stmts(body, out_fields, out_var, samplers);
            }
            Stmt::While { cond, body, .. } => {
                rewrite_expr(cond, out_fields, out_var, samplers);
                rewrite_stmts(body, out_fields, out_var, samplers);
            }
            Stmt::Loop { body, .. } => rewrite_stmts(body, out_fields, out_var, samplers),
            Stmt::Return { value, .. } => {
                if let Some(v) = value {
                    rewrite_expr(v, out_fields, out_var, samplers);
                }
            }
            Stmt::Break(_) | Stmt::Continue(_) | Stmt::Discard(_) => {}
        }
    }
}

fn rewrite_expr(
    expr: &mut Expr,
    out_fields: &HashMap<String, String>,
    out_var: &str,
    samplers: &HashSet<String>,
) {
    match expr {
        Expr::Ident(name) => {
            if let Some(field) = out_fields.get(name.as_str()) {
                *expr = Expr::Member {
                    base: Box::new(Expr::Ident(out_var.to_owned())),
                    field: field.clone(),
                };
            }
        }
        Expr::Unary { expr: inner, .. } => rewrite_expr(inner, out_fields, out_var, samplers),
        Expr::Binary { lhs, rhs, .. } => {
            rewrite_expr(lhs, out_fields, out_var, samplers);
            rewrite_expr(rhs, out_fields, out_var, samplers);
        }
        Expr::Member { base, .. } => rewrite_expr(base, out_fields, out_var, samplers),
        Expr::Index { base, index } => {
            rewrite_expr(base, out_fields, out_var, samplers);
            rewrite_expr(index, out_fields, out_var, samplers);
        }
        Expr::TypeConstruct { args, .. } => {
            for arg in args {
                rewrite_expr(arg, out_fields, out_var, samplers);
            }
        }
        Expr::Call { callee, args } => {
            if callee == "texture"
                && args.len() == 2
                && let Expr::Ident(samp_name) = &args[0]
                && samplers.contains(samp_name)
            {
                let mut uv = args[1].clone();
                rewrite_expr(&mut uv, out_fields, out_var, samplers);
                let tex_name = format!("{samp_name}_tex");
                let sampler_name = format!("{samp_name}_sampler");
                "textureSample".clone_into(callee);
                *args = vec![Expr::Ident(tex_name), Expr::Ident(sampler_name), uv];
                return;
            }
            for arg in args {
                rewrite_expr(arg, out_fields, out_var, samplers);
            }
        }
        Expr::BoolLit(_) | Expr::IntLit(_) | Expr::UintLit(_) | Expr::FloatLit(_) => {}
    }
}

/// Parses a `GLSL ES 3.00` vertex or fragment shader into a unified [`ShaderModule`].
///
/// Spec: Khronos OpenGL ES Shading Language 3.00
///
/// # Errors
/// Returns [`ShaderError`] with structured diagnostics if lexing or parsing fails.
pub fn parse_glsl(source: &str, stage: ShaderStage) -> Result<ShaderModule, ShaderError> {
    let tokens = GlslLexer::new(source).lex_all()?;
    let mut parser = GlslParser::new(tokens, stage);
    parser.parse_module()
}
