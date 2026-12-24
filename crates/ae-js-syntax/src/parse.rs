//! Recursive-descent ECMAScript parser.
//!
//! Spec: ECMA-262 §12.9 (ASI), §13–§15, Annex B.1.3 and B.3.3.
//! Nesting is bounded only by a host stack guard so a hostile script returns
//! [`SyntaxError`] instead of overflowing the thread.

use ae_base::stack;

use crate::ast::*;
use crate::lex::{Kw, Lexer, Tok, Token, allows_regexp};

/// Stack that one level of tree height may cost the passes that walk a parsed
/// tree without a way to report an error: the early-error scans here, the
/// binding and capture scans in the bytecode compiler, and dropping the tree.
pub const WALK_BYTES_PER_LEVEL: usize = if cfg!(debug_assertions) { 768 } else { 256 };

/// Syntax error in untrusted source. Carries a 1-based line and column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxError {
    /// Diagnostic.
    pub message: String,
    /// 1-based line.
    pub line: u32,
    /// 1-based column.
    pub column: u32,
}

impl SyntaxError {
    pub(crate) fn at(src: &str, offset: usize, message: impl Into<String>) -> Self {
        let mut line = 1u32;
        let mut column = 1u32;
        for (index, ch) in src.char_indices() {
            if index >= offset {
                break;
            }
            if ch == '\n' {
                line = line.saturating_add(1);
                column = 1;
            } else {
                column = column.saturating_add(1);
            }
        }
        Self {
            message: message.into(),
            line,
            column,
        }
    }

    /// Whether the source was refused because it nests deeper than the native
    /// stack allows, which script observes as a `RangeError`, rather than for
    /// breaking the grammar.
    #[must_use]
    pub fn is_stack_exhausted(&self) -> bool {
        self.message == stack::EXHAUSTED_MESSAGE
    }
}

impl std::fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "syntax error at {}:{}: {}",
            self.line, self.column, self.message
        )
    }
}

impl std::error::Error for SyntaxError {}

/// Parses `source` as a script (not a module).
///
/// # Errors
/// Returns [`SyntaxError`] for invalid syntax, rejected language features, or a host
/// stack guard trip. Does not panic.
pub fn parse_script(source: &str) -> Result<Script, SyntaxError> {
    parse_script_with_strict(source, false)
}

/// Parses `source` as a script in a context whose strictness is inherited.
///
/// This is required for direct `eval`: ECMA-262 §19.2.1.1 makes eval code strict
/// when the direct caller is strict even when the eval source has no directive.
/// The parser first builds the same AST as [`parse_script`], then propagates the
/// inherited strictness through nested functions exactly as it does for a
/// `"use strict"` directive and runs the strict early-error pass.
///
/// # Errors
/// Returns [`SyntaxError`] for invalid syntax, strict early errors, rejected
/// language features, or a host stack guard trip. Does not panic.
pub fn parse_script_with_strict(
    source: &str,
    inherited_strict: bool,
) -> Result<Script, SyntaxError> {
    parse_script_source(source, None, inherited_strict)
}

/// Parses exact UTF-16 code units as a script.
///
/// ECMAScript source text is a sequence of UTF-16 code units (ECMA-262 §11)
/// and may contain unpaired surrogates, which a Rust `&str` cannot represent.
/// Well-formed text parses exactly as [`parse_script_with_strict`] would; text
/// containing unpaired surrogates is transcoded for the lexer so string and
/// regular expression literals keep the exact units.
///
/// # Errors
/// Returns [`SyntaxError`] for invalid syntax, strict early errors, rejected
/// language features, or a host stack guard trip. Does not panic.
pub fn parse_script_units(units: &[u16], inherited_strict: bool) -> Result<Script, SyntaxError> {
    match String::from_utf16(units) {
        Ok(source) => parse_script_with_strict(&source, inherited_strict),
        Err(_) => {
            let transcoded = crate::lex::Transcoded::from_units(units);
            parse_script_source(&transcoded.text, Some(&transcoded), inherited_strict)
        }
    }
}

fn parse_script_source(
    source: &str,
    transcoded: Option<&crate::lex::Transcoded>,
    inherited_strict: bool,
) -> Result<Script, SyntaxError> {
    let mut parser = Parser::open_source(source, transcoded, true)?;
    let mut body = parser.parse_stmt_list(0, true)?;
    if parser.cur.kind != Tok::Eof {
        return Err(parser.err("unexpected token after script"));
    }
    let strict = inherited_strict || has_use_strict(&body);
    if strict {
        propagate_strict(&mut body);
        enforce_strict_list(&body)?;
    }
    Ok(Script {
        body,
        strict,
        module: false,
        height: parser.height(),
    })
}

/// Parses `source` as a module.
///
/// Modules are strict, `await` is reserved as a binding or label, and an
/// `await` expression is legal at the top level (ECMA-262 §16.1, §14.1).
///
/// # Errors
/// Returns [`SyntaxError`] for invalid syntax or a host stack guard trip.
pub fn parse_module(source: &str) -> Result<Script, SyntaxError> {
    let mut parser = Parser::open(source, false)?;
    parser.in_module = true;
    parser.module_top = true;
    parser.allow_module_items = true;
    let mut body = parser.parse_stmt_list(0, true)?;
    if parser.cur.kind != Tok::Eof {
        return Err(parser.err("unexpected token after module"));
    }
    propagate_strict(&mut body);
    enforce_strict_list(&body)?;
    Ok(Script {
        body,
        strict: true,
        module: true,
        height: parser.height(),
    })
}

/// Parses dynamic-constructor formal parameters and body as a script whose one
/// statement is the resulting function expression, named `anonymous`.
///
/// Spec: ECMA-262 §20.2.1.1.1 (`CreateDynamicFunction`). Parameters and body are
/// parsed as independent source texts rather than by concatenating user-controlled
/// text into a larger program. The parameter text is wrapped only in the grammar's
/// required parentheses, so a `)` inside it cannot escape into the body; likewise
/// the body is wrapped only in the required braces and trailing source is rejected.
///
/// # Errors
/// Returns [`SyntaxError`] for invalid syntax or the same early errors that apply
/// to an equivalent function expression. Does not panic.
pub fn parse_dynamic_function(
    parameters: &str,
    body_source: &str,
    is_async: bool,
    is_generator: bool,
) -> Result<Script, SyntaxError> {
    // The synthetic closer must sit on its own line — a trailing line comment
    // (`//` or an annex-B `-->`) inside the parameter text otherwise swallows
    // it and the parse errors at end of input.
    let parameter_source = format!("({parameters}\n)");
    let mut parameter_parser = Parser::new(&parameter_source)?;
    parameter_parser.expect(Tok::LParen, "'('")?;
    let (params, rest) = parameter_parser.parse_params(1)?;
    parameter_parser.expect(Tok::RParen, "')'")?;
    if parameter_parser.cur.kind != Tok::Eof {
        return Err(parameter_parser.err("unexpected token after formal parameters"));
    }
    if is_async && async_params_are_invalid(&params, rest.as_deref()) {
        return Err(parameter_parser.err("'await' is not valid in async function parameters"));
    }
    if is_generator && generator_params_are_invalid(&params, rest.as_deref()) {
        // ECMA-262 §20.2.1.1.1 step 28: a dynamic generator or async
        // generator rejects `yield` anywhere in its formal parameters, while
        // the body remains a generator context.
        return Err(parameter_parser.err("'yield' is not valid in generator function parameters"));
    }

    let wrapped_body = format!(
        "{{
{body_source}
}}"
    );
    let mut body_parser = Parser::new(&wrapped_body)?;
    body_parser.expect(Tok::LBrace, "'{'")?;
    body_parser.in_async = is_async;
    body_parser.in_generator = is_generator;
    let mut body = body_parser.parse_stmt_list(1, false)?;
    body_parser.in_async = false;
    body_parser.in_generator = false;
    body_parser.expect(Tok::RBrace, "'}'")?;
    if body_parser.cur.kind != Tok::Eof {
        return Err(body_parser.err("unexpected token after function body"));
    }

    let directive = has_use_strict(&body);
    if directive && params_are_non_simple(&params, rest.as_deref()) {
        return Err(body_parser
            .err("strict directive is not allowed in a function with non-simple parameters"));
    }
    if directive {
        propagate_strict(&mut body);
        enforce_strict_list(&body)?;
        // ECMA-262 §20.2.1.1 CreateDynamicFunction: in strict mode the
        // formal parameters reject eval/arguments and the strict reserved
        // words exactly as a source-declared strict function does.
        for param in &params {
            enforce_strict_binding(&param.binding)?;
        }
        if let Some(rest) = &rest {
            enforce_strict_binding(rest)?;
        }
        reject_duplicate_or_strict_params(&params, rest.as_deref())?;
    } else if params_are_non_simple(&params, rest.as_deref()) {
        reject_duplicate_or_strict_params(&params, rest.as_deref())?;
    }
    reject_formals_body_duplicates(&params, rest.as_deref(), &body)?;
    let func = Func {
        name: Some("anonymous".to_owned()),
        params,
        rest,
        body,
        expression: None,
        arrow: false,
        is_async,
        is_generator,
        strict: directive,
        mentions_arguments: parameter_parser.arguments_mentions != 0
            || body_parser.arguments_mentions != 0,
        // The parameter and body texts were parsed separately; there is no
        // single production in the original source to slice.
        source: None,
    };
    Ok(Script {
        body: vec![Stmt::Expr(Expr::Function(func))],
        strict: false,
        module: false,
        // The statement and the expression around the parsed parts.
        height: parameter_parser
            .height()
            .max(body_parser.height())
            .saturating_add(2),
    })
}

/// Whether an identifier token can name, or let code name, the enclosing
/// function's arguments object. Escapes are already decoded in the token.
fn may_reach_arguments(token: &Tok) -> bool {
    matches!(token, Tok::Ident(name) if name == "arguments" || name == "eval")
}

struct Mark {
    i: usize,
    template: bool,
    cur: Token,
    braces: usize,
    last_end: usize,
}

struct Parser<'a> {
    lex: Lexer<'a>,
    cur: Token,
    /// Byte offset just past the most recently consumed token. A function's
    /// `[[SourceText]]` ends here once its closing brace has been consumed.
    last_end: usize,
    /// How many `arguments` and `eval` identifier tokens were read so far. The
    /// count only grows: tokens read again after a rewind count again.
    arguments_mentions: usize,
    in_async: bool,
    /// Module goal. `await` is reserved as a binding name in every nested
    /// function, not only in async functions.
    in_module: bool,
    /// Top level of a module, outside nested functions. `await` expressions
    /// are legal here.
    module_top: bool,
    /// `import` and `export` are legal only in the module's own statement list.
    allow_module_items: bool,
    in_generator: bool,
    /// Set while parsing a class static initialization block body: `await`
    /// is a reserved identifier there even though await expressions are not
    /// valid either (ECMA-262 §15.7.14 early errors).
    in_static_block: bool,
    active_labels: Vec<String>,
    /// Set while parsing a single-statement body (`if`/`for`/`while`/`with`
    /// bodies and labels): lexical declarations are not statements, so `let`
    /// there is an identifier in sloppy mode — `for (;;) let\n{}` parses as
    /// the identifier `let`, an ASI boundary, and a block (ECMA-262 §14.3.1
    /// note 1 — the lookahead restriction covers only `let [`).
    no_lexical_decl: bool,
    /// Set while parsing a `with` body: annex-B function statements extend
    /// if/iteration bodies only, so the with production rejects every
    /// function declaration form outright (ECMA-262 §14.11 with §B.3.4).
    no_fn_decl: bool,
    /// Regex/division disambiguation: one entry per `{` in flight, `true`
    /// when the brace was lexed in expression-start position — object
    /// literals and destructuring are values, so a `/` after their closing
    /// brace divides; block-end braces still allow a regex to follow.
    brace_stack: Vec<bool>,
    /// The regex flag the most recent lexer read used — the classification
    /// of whatever token that read produced.
    last_regex_flag: bool,
    /// Arrow forms are AssignmentExpressions. Once a lower-precedence
    /// operator has taken its left operand, a following `=>` is a syntax
    /// error (`#f in () => {}`, `1 + () => 1`), not an arrow.
    allow_arrow: bool,
    /// Deepest recursion level reached so far.
    deepest: u32,
    /// Height of the tallest operator or member chain parsed since the last
    /// `take_chain`. A loop builds `a + b + c` and `a.b.c`, so these trees grow
    /// taller than the recursion that parses them.
    chain: u32,
    /// Set once the native stack ran out. Every later level then fails at once,
    /// so a caller that tries a second reading of the same source after an
    /// error cannot repeat the work at each level of the nesting.
    exhausted: bool,
}

impl<'a> Parser<'a> {
    fn new(source: &'a str) -> Result<Self, SyntaxError> {
        Self::open(source, true)
    }

    fn open(source: &'a str, html_comments: bool) -> Result<Self, SyntaxError> {
        Self::open_source(source, None, html_comments)
    }

    fn open_source(
        source: &'a str,
        transcoded: Option<&'a crate::lex::Transcoded>,
        html_comments: bool,
    ) -> Result<Self, SyntaxError> {
        let mut lex = match transcoded {
            Some(transcoded) => Lexer::from_transcoded(transcoded),
            None => Lexer::new(source),
        };
        lex.allow_html_comments = html_comments;
        let cur = lex.read(true)?;
        Ok(Self {
            lex,
            arguments_mentions: usize::from(may_reach_arguments(&cur.kind)),
            cur,
            last_end: 0,
            in_async: false,
            in_module: false,
            module_top: false,
            allow_module_items: false,
            in_generator: false,
            in_static_block: false,
            active_labels: Vec::new(),
            no_lexical_decl: false,
            no_fn_decl: false,
            brace_stack: Vec::new(),
            last_regex_flag: true,
            allow_arrow: false,
            deepest: 0,
            chain: 0,
            exhausted: false,
        })
    }

    fn err(&self, message: impl Into<String>) -> SyntaxError {
        SyntaxError::at(self.lex.source(), self.cur.offset, message)
    }

    /// Refuses to go one recursion level deeper once the native stack is used up.
    fn depth(&mut self, depth: u32) -> Result<(), SyntaxError> {
        self.deepest = self.deepest.max(depth);
        if self.exhausted || stack::exhausted() {
            return Err(self.stack_exhausted());
        }
        Ok(())
    }

    fn stack_exhausted(&mut self) -> SyntaxError {
        self.exhausted = true;
        self.err(stack::EXHAUSTED_MESSAGE)
    }

    /// Starts measuring a new chain and returns the height recorded so far.
    fn take_chain(&mut self) -> u32 {
        std::mem::take(&mut self.chain)
    }

    /// Adds one link on top of the tallest chain recorded so far. The tree may
    /// not outgrow what the passes that walk it can recurse through.
    fn grow_chain(&mut self) -> Result<(), SyntaxError> {
        self.chain = self.chain.saturating_add(1);
        if self.chain as usize > stack::remaining() / WALK_BYTES_PER_LEVEL {
            return Err(self.stack_exhausted());
        }
        Ok(())
    }

    /// Upper bound on the height of the tree parsed so far.
    fn height(&self) -> u32 {
        self.deepest.saturating_add(self.chain)
    }

    fn mark(&self) -> Mark {
        let (i, template) = self.lex.mark();
        Mark {
            i,
            template,
            cur: self.cur.clone(),
            braces: self.brace_stack.len(),
            last_end: self.last_end,
        }
    }

    fn rewind(&mut self, mark: Mark) {
        self.lex.rewind(mark.i, mark.template);
        self.cur = mark.cur;
        self.brace_stack.truncate(mark.braces);
        self.last_end = mark.last_end;
    }

    fn advance(&mut self) -> Result<(), SyntaxError> {
        let regex = if self.await_operator_token() {
            // `await` takes a UnaryExpression, so `/` starts a
            // RegularExpressionLiteral (ECMA-262 §12.9.5).
            true
        } else if matches!(self.cur.kind, Tok::RBrace) {
            // A brace that opened in expression-start position closed an
            // object literal or destructuring — a value — so what follows
            // divides rather than opening a regex. Blocks close in statement
            // position and leave the expression-start context intact.
            !self.brace_stack.pop().unwrap_or(false)
        } else {
            allows_regexp(&self.cur.kind)
        };
        self.advance_with_regex(regex)
    }

    fn advance_with_regex(&mut self, regex: bool) -> Result<(), SyntaxError> {
        if matches!(self.cur.kind, Tok::LBrace) {
            self.brace_stack.push(self.last_regex_flag);
        }
        self.last_end = self.cur.end;
        self.cur = self.lex.read(regex)?;
        if may_reach_arguments(&self.cur.kind) {
            self.arguments_mentions += 1;
        }
        self.last_regex_flag = regex;
        Ok(())
    }

    /// Consumes the closing `)` of a statement header (`if`, `while`, `for`, `with`,
    /// `do..while`), after which a statement begins so `/` opens a
    /// `RegularExpressionLiteral` rather than dividing (ECMA-262 §12 / §14).
    fn expect_stmt_rparen(&mut self) -> Result<(), SyntaxError> {
        if self.cur.kind == Tok::RParen {
            self.advance_with_regex(true)
        } else {
            Err(self.err("expected ')'"))
        }
    }

    /// Source text between byte offsets `start` and `end`, exactly as written.
    ///
    /// Offsets always fall on token boundaries, so the slice is a valid UTF-8
    /// substring; `None` only for an out-of-range range, which the parser
    /// never produces. Transcoded eval source maps its unpaired-surrogate
    /// sentinels back to the replacement character, because a Rust `String`
    /// cannot carry the surrogate itself.
    fn source_slice(&self, start: usize, end: usize) -> Option<SourceText> {
        self.lex.source_text(start, end).map(SourceText::new)
    }

    fn bump_if(&mut self, expected: Tok) -> Result<bool, SyntaxError> {
        if self.cur.kind == expected {
            self.advance()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn expect(&mut self, expected: Tok, label: &str) -> Result<(), SyntaxError> {
        if self.cur.kind == expected {
            self.advance()?;
            Ok(())
        } else {
            Err(self.err(format!("expected {label}")))
        }
    }

    fn at_kw(&self, kw: Kw) -> bool {
        matches!(self.cur.kind, Tok::Kw(got) if got == kw)
    }

    fn eat_kw(&mut self, kw: Kw) -> Result<bool, SyntaxError> {
        if self.at_kw(kw) {
            self.advance()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn ident_text(&self) -> Option<String> {
        match &self.cur.kind {
            Tok::Ident(name) => Some(name.clone()),
            Tok::Kw(kw) => sloppy_keyword_name(*kw).map(str::to_owned),
            // An escape-written keyword is never the keyword itself
            // (ECMA-262 §12.1.1); as an identifier it is valid exactly where
            // the plain future-reserved word is valid in sloppy mode.
            Tok::EscapedKw(name) => match name.as_str() {
                "let" | "yield" | "static" | "implements" | "interface" | "package" | "private"
                | "protected" | "public" => Some(name.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    fn take_name(&mut self, strict: bool, lexical: bool) -> Result<String, SyntaxError> {
        let Some(name) = self.ident_text() else {
            return Err(self.err("expected identifier"));
        };
        if matches!(self.cur.kind, Tok::Kw(kw) if sloppy_keyword_name(kw).is_none()) {
            return Err(self.err(format!("'{name}' is reserved")));
        }
        if matches!(self.cur.kind, Tok::Kw(_) | Tok::EscapedKw(_)) && strict {
            return Err(self.err(format!("'{name}' is reserved in strict mode")));
        }
        if lexical && name == "let" {
            return Err(self.err("'let' is not a valid lexical binding name"));
        }
        if (self.in_module || self.in_async || self.in_static_block) && name == "await" {
            return Err(
                self.err("'await' is not a valid binding name in a module or async function")
            );
        }
        if self.in_generator && name == "yield" {
            return Err(self.err("'yield' is not a valid binding name in a generator"));
        }
        if strict && (name == "eval" || name == "arguments") {
            return Err(self.err("cannot bind 'eval' or 'arguments' in strict mode"));
        }
        self.advance()?;
        Ok(name)
    }

    fn module_top_decl(&self, kind: &str) -> Result<(), SyntaxError> {
        if self.in_module && self.module_top && self.allow_module_items && !self.no_lexical_decl {
            return Ok(());
        }
        Err(self.err(format!(
            "{kind} declarations can only appear at the top level of a module"
        )))
    }

    fn eat_contextual(&mut self, word: &str) -> Result<bool, SyntaxError> {
        if self.cur.escaped {
            return Ok(false);
        }
        if matches!(&self.cur.kind, Tok::Ident(name) if name == word) {
            self.advance()?;
            return Ok(true);
        }
        Ok(false)
    }

    fn expect_contextual(&mut self, word: &str) -> Result<(), SyntaxError> {
        if self.eat_contextual(word)? {
            Ok(())
        } else {
            Err(self.err(format!("expected '{word}'")))
        }
    }

    fn module_export_name(&mut self) -> Result<String, SyntaxError> {
        if let Tok::String {
            value,
            legacy_octal_escape,
            units,
            ..
        } = &self.cur.kind
        {
            if *legacy_octal_escape {
                return Err(self.err("legacy octal escape in module export name"));
            }
            // ModuleExportName rejects a StringLiteral that is not
            // well-formed Unicode (ECMA-262 §16.2.3.1). Unpaired surrogates
            // are the case the lexer records as UTF-16 units.
            if units.is_some() {
                return Err(self.err("module export name is not well-formed Unicode"));
            }
            let name = value.clone();
            self.advance()?;
            return Ok(name);
        }
        let name = match &self.cur.kind {
            Tok::Ident(name) | Tok::EscapedKw(name) => name.clone(),
            Tok::Kw(kw) => keyword_token_name(*kw)
                .ok_or_else(|| self.err("expected export name"))?
                .to_owned(),
            _ => return Err(self.err("expected export name")),
        };
        self.advance()?;
        Ok(name)
    }

    fn take_specifier(&mut self) -> Result<String, SyntaxError> {
        let Tok::String {
            value,
            legacy_octal_escape,
            ..
        } = &self.cur.kind
        else {
            return Err(self.err("expected a module specifier string"));
        };
        if *legacy_octal_escape {
            return Err(self.err("legacy octal escape in module specifier"));
        }
        let value = value.clone();
        self.advance()?;
        Ok(value)
    }

    /// Entries are `(left, right, left_is_local_binding)`.
    fn parse_name_pairs(
        &mut self,
        export: bool,
    ) -> Result<Vec<(String, String, bool)>, SyntaxError> {
        self.expect(Tok::LBrace, "'{'")?;
        let mut names = Vec::new();
        if self.cur.kind != Tok::RBrace {
            loop {
                let first_was_string = matches!(self.cur.kind, Tok::String { .. });
                let first_was_reserved = matches!(self.cur.kind, Tok::Kw(_) | Tok::EscapedKw(_));
                let left_is_binding = !first_was_string && !first_was_reserved;
                let first = self.module_export_name()?;
                let (left, right) = if self.eat_contextual("as")? {
                    let second = if export {
                        self.module_export_name()?
                    } else {
                        self.take_name(true, true)?
                    };
                    (first, second)
                } else if !export && (first_was_string || first_was_reserved) {
                    return Err(self.err("a module name in this position requires 'as'"));
                } else if export && first_was_string {
                    // `export { "name" } from "..."` re-exports that name.
                    // Without `from`, the later binding check rejects it.
                    let exported = first.clone();
                    (first, exported)
                } else if !export && (first == "eval" || first == "arguments") {
                    return Err(self.err("cannot bind 'eval' or 'arguments' in strict mode"));
                } else {
                    let local = first.clone();
                    (first, local)
                };
                names.push((left, right, left_is_binding));
                if !self.bump_if(Tok::Comma)? || self.cur.kind == Tok::RBrace {
                    break;
                }
            }
        }
        self.expect(Tok::RBrace, "'}'")?;
        Ok(names)
    }

    /// `with { ... }` or the legacy `assert { ... }` (no line terminator before
    /// `assert`). Duplicate decoded keys are a syntax error.
    fn parse_with_clause(&mut self) -> Result<Vec<(String, String)>, SyntaxError> {
        if !self.at_attributes_keyword() {
            return Ok(Vec::new());
        }
        self.advance()?;
        self.expect(Tok::LBrace, "'{'")?;
        let mut attributes = Vec::new();
        if self.cur.kind != Tok::RBrace {
            loop {
                let key = self.attribute_key()?;
                self.expect(Tok::Colon, "':'")?;
                let value = self.attribute_value()?;
                if attributes.iter().any(|(found, _)| found == &key) {
                    return Err(self.err("duplicate import attribute key"));
                }
                attributes.push((key, value));
                if !self.bump_if(Tok::Comma)? || self.cur.kind == Tok::RBrace {
                    break;
                }
            }
        }
        self.expect(Tok::RBrace, "'}'")?;
        Ok(attributes)
    }

    fn at_attributes_keyword(&self) -> bool {
        if self.at_kw(Kw::With) {
            return true;
        }
        // Legacy `assert` keyword. A line terminator makes it a statement.
        self.cur_is_exact("assert") && !self.cur.newline_before
    }

    fn attribute_key(&mut self) -> Result<String, SyntaxError> {
        if matches!(self.cur.kind, Tok::String { .. }) {
            return self.module_string_value("import attribute key");
        }
        let name = match &self.cur.kind {
            Tok::Ident(name) => name.clone(),
            Tok::Kw(kw) => keyword_token_name(*kw)
                .ok_or_else(|| self.err("expected an import attribute key"))?
                .to_owned(),
            _ => return Err(self.err("expected an import attribute key")),
        };
        self.advance()?;
        Ok(name)
    }

    fn attribute_value(&mut self) -> Result<String, SyntaxError> {
        if !matches!(self.cur.kind, Tok::String { .. }) {
            return Err(self.err("import attribute value must be a string"));
        }
        self.module_string_value("import attribute value")
    }

    fn module_string_value(&mut self, what: &str) -> Result<String, SyntaxError> {
        let Tok::String {
            value,
            legacy_octal_escape,
            ..
        } = &self.cur.kind
        else {
            return Err(self.err(format!("expected a string for {what}")));
        };
        if *legacy_octal_escape {
            return Err(self.err(format!("legacy octal escape in {what}")));
        }
        let value = value.clone();
        self.advance()?;
        Ok(value)
    }

    /// `import source Binding from "..."` is a source-phase import.
    /// `import source from "..."` is a default import whose local name is `source`.
    fn source_phase_import(&mut self) -> Result<bool, SyntaxError> {
        if !self.cur_is_exact("source") {
            return Ok(false);
        }
        let mark = self.mark();
        self.advance()?;
        let phase = if self.cur.kind == Tok::Comma {
            false
        } else if self.cur_is_exact("from") {
            let nested = self.mark();
            self.advance()?;
            let from_clause = matches!(self.cur.kind, Tok::String { .. });
            self.rewind(nested);
            !from_clause
        } else {
            matches!(self.cur.kind, Tok::Ident(_))
        };
        self.rewind(mark);
        Ok(phase)
    }

    fn parse_import(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        let stmt = self.parse_import_inner(depth)?;
        // ECMA-262 §16.2.1.1: it is a Syntax Error if the BoundNames of an
        // ImportDeclaration contains duplicate entries. Checked here so the
        // failure is a parse-phase SyntaxError, before module resolution.
        if let Stmt::Module(ModuleItem::Import {
            default_bind,
            names,
            namespace,
            ..
        }) = &stmt
        {
            let mut bound: Vec<&String> = Vec::new();
            if let Some(name) = default_bind {
                bound.push(name);
            }
            if let Some(name) = namespace {
                bound.push(name);
            }
            for (_, local) in names {
                bound.push(local);
            }
            for (index, name) in bound.iter().enumerate() {
                if bound[..index].iter().any(|seen| seen == name) {
                    return Err(self.err(format!("duplicate import binding '{name}'")));
                }
            }
        }
        Ok(stmt)
    }

    fn parse_import_inner(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        self.module_top_decl("import")?;
        self.advance()?;
        if self.cur.kind == Tok::LParen {
            return Err(self.err("dynamic import is not a module declaration"));
        }
        if matches!(self.cur.kind, Tok::String { .. }) {
            let specifier = self.take_specifier()?;
            let attributes = self.parse_with_clause()?;
            self.semi()?;
            return Ok(Stmt::Module(ModuleItem::Import {
                default_bind: None,
                names: Vec::new(),
                namespace: None,
                specifier,
                attributes,
                source_phase: false,
                deferred: false,
            }));
        }
        if self.defer_namespace_import()? {
            self.advance()?;
            if self.cur.kind != Tok::Star {
                return Err(self.err("import defer expects '* as'"));
            }
            self.advance()?;
            self.expect_contextual("as")?;
            let namespace = Some(self.take_name(true, true)?);
            self.expect_contextual("from")?;
            let specifier = self.take_specifier()?;
            let attributes = self.parse_with_clause()?;
            self.semi()?;
            let _ = depth;
            return Ok(Stmt::Module(ModuleItem::Import {
                default_bind: None,
                names: Vec::new(),
                namespace,
                specifier,
                attributes,
                source_phase: false,
                deferred: true,
            }));
        }
        if self.source_phase_import()? {
            self.advance()?;
            let local = self.take_name(true, true)?;
            self.expect_contextual("from")?;
            let specifier = self.take_specifier()?;
            let attributes = self.parse_with_clause()?;
            self.semi()?;
            let _ = depth;
            return Ok(Stmt::Module(ModuleItem::Import {
                default_bind: Some(local),
                names: Vec::new(),
                namespace: None,
                specifier,
                attributes,
                source_phase: true,
                deferred: false,
            }));
        }
        let mut default_bind = None;
        let mut namespace = None;
        let mut names = Vec::new();
        if self.cur.kind == Tok::Star {
            self.advance()?;
            self.expect_contextual("as")?;
            namespace = Some(self.take_name(true, true)?);
        } else if self.cur.kind == Tok::LBrace {
            names = self
                .parse_name_pairs(false)?
                .into_iter()
                .map(|(imported, local, _)| (imported, local))
                .collect();
        } else {
            default_bind = Some(self.take_name(true, true)?);
            if self.bump_if(Tok::Comma)? {
                if self.cur.kind == Tok::Star {
                    self.advance()?;
                    self.expect_contextual("as")?;
                    namespace = Some(self.take_name(true, true)?);
                } else if self.cur.kind == Tok::LBrace {
                    names = self
                        .parse_name_pairs(false)?
                        .into_iter()
                        .map(|(imported, local, _)| (imported, local))
                        .collect();
                } else {
                    return Err(self.err("expected named imports"));
                }
            }
        }
        self.expect_contextual("from")?;
        let specifier = self.take_specifier()?;
        let attributes = self.parse_with_clause()?;
        self.semi()?;
        let _ = depth;
        Ok(Stmt::Module(ModuleItem::Import {
            default_bind,
            names,
            namespace,
            specifier,
            attributes,
            source_phase: false,
            deferred: false,
        }))
    }

    /// `import defer * as ns` is a deferred namespace import.
    /// `import defer from "..."` is a default import named `defer`.
    fn defer_namespace_import(&mut self) -> Result<bool, SyntaxError> {
        if !self.cur_is_exact("defer") {
            return Ok(false);
        }
        let mark = self.mark();
        self.advance()?;
        let deferred = self.cur.kind == Tok::Star;
        self.rewind(mark);
        Ok(deferred)
    }

    fn parse_export(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        self.module_top_decl("export")?;
        self.advance()?;
        if self.cur.kind == Tok::Star {
            self.advance()?;
            let namespace = if self.eat_contextual("as")? {
                Some(self.module_export_name()?)
            } else {
                None
            };
            self.expect_contextual("from")?;
            let specifier = self.take_specifier()?;
            let attributes = self.parse_with_clause()?;
            self.semi()?;
            return Ok(Stmt::Module(ModuleItem::ExportAll {
                specifier,
                namespace,
                attributes,
            }));
        }
        if self.cur.kind == Tok::LBrace {
            let parsed = self.parse_name_pairs(true)?;
            let (from, attributes) = if self.eat_contextual("from")? {
                let specifier = self.take_specifier()?;
                let attributes = self.parse_with_clause()?;
                (Some(specifier), attributes)
            } else {
                (None, Vec::new())
            };
            if from.is_none() {
                for (local, _, binding) in &parsed {
                    if !binding || local == "eval" || local == "arguments" {
                        return Err(self.err(format!("'{local}' is not a local export binding")));
                    }
                }
            }
            let names = parsed
                .into_iter()
                .map(|(left, right, _)| (left, right))
                .collect();
            self.semi()?;
            return Ok(Stmt::Module(ModuleItem::ExportNames {
                names,
                from,
                attributes,
            }));
        }
        if self.eat_kw(Kw::Default)? {
            return self.parse_export_default(depth);
        }
        let decl = self.parse_stmt(depth, false)?;
        if !matches!(
            decl,
            Stmt::Var { .. } | Stmt::Function { .. } | Stmt::Class(_)
        ) {
            return Err(self.err("export expects a declaration"));
        }
        Ok(Stmt::Module(ModuleItem::ExportDecl(Box::new(decl))))
    }

    fn parse_export_default(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        if self.cur_is_exact("async") {
            let mark = self.mark();
            let async_start = self.cur.offset;
            self.advance()?;
            if self.at_kw(Kw::Function) && !self.cur.newline_before {
                self.advance()?;
                let is_generator = self.bump_if(Tok::Star)?;
                let mut func = self.parse_function(
                    depth + 1,
                    true,
                    true,
                    false,
                    true,
                    is_generator,
                    async_start,
                )?;
                if func.name.is_none() {
                    func.name = Some("*default*".to_owned());
                }
                return Ok(Stmt::Module(ModuleItem::ExportDefault {
                    decl: Some(Box::new(Stmt::Function {
                        func,
                        annex_b: false,
                    })),
                    expr: None,
                }));
            }
            self.rewind(mark);
        }
        if self.at_kw(Kw::Function) {
            let start = self.cur.offset;
            self.advance()?;
            let is_generator = self.bump_if(Tok::Star)?;
            let mut func =
                self.parse_function(depth + 1, true, true, false, false, is_generator, start)?;
            if func.name.is_none() {
                func.name = Some("*default*".to_owned());
            }
            return Ok(Stmt::Module(ModuleItem::ExportDefault {
                decl: Some(Box::new(Stmt::Function {
                    func,
                    annex_b: false,
                })),
                expr: None,
            }));
        }
        if self.at_kw(Kw::Class) {
            let start = self.cur.offset;
            self.advance()?;
            let class = self.parse_class(depth + 1, true, Vec::new(), start)?;
            return Ok(Stmt::Module(ModuleItem::ExportDefault {
                decl: Some(Box::new(Stmt::Class(class))),
                expr: None,
            }));
        }
        let expr = self.parse_assign(depth + 1, true)?;
        self.semi()?;
        Ok(Stmt::Module(ModuleItem::ExportDefault {
            decl: None,
            expr: Some(expr),
        }))
    }

    fn parse_stmt_list(&mut self, depth: u32, until_eof: bool) -> Result<Vec<Stmt>, SyntaxError> {
        self.depth(depth)?;
        let mut body = Vec::new();
        while (until_eof || self.cur.kind != Tok::RBrace) && self.cur.kind != Tok::Eof {
            body.push(self.parse_stmt(depth + 1, false)?);
        }
        Ok(body)
    }

    fn parse_stmt(&mut self, depth: u32, annex_ok: bool) -> Result<Stmt, SyntaxError> {
        self.depth(depth)?;
        match self.cur.kind {
            Tok::Semi => {
                self.advance()?;
                Ok(Stmt::Empty)
            }
            Tok::LBrace => self.parse_block(depth + 1),
            Tok::Kw(Kw::Var) => self.parse_var(depth, VarKind::Var),
            Tok::Kw(Kw::Const) => {
                if self.no_lexical_decl {
                    return Err(self.err("'const' is not a valid single-statement body"));
                }
                self.parse_var(depth, VarKind::Const)
            }
            Tok::Kw(Kw::Let) => {
                if !self.no_lexical_decl && self.let_is_decl()? {
                    self.parse_var(depth, VarKind::Let)
                } else {
                    // `let [` is in the ExpressionStatement lookahead
                    // restriction with no LineTerminator caveat (ECMA-262
                    // §13.5.1) — in a single-statement body, where no lexical
                    // declaration is possible either, there is no valid parse
                    // at all.
                    if self.no_lexical_decl {
                        let mark = self.mark();
                        self.advance()?;
                        let brack = self.cur.kind == Tok::LBrack;
                        self.rewind(mark);
                        if brack {
                            return Err(self.err("'let [' is not a valid statement start"));
                        }
                    }
                    self.parse_expr_stmt(depth)
                }
            }
            Tok::Kw(Kw::Function) => {
                if self.no_fn_decl {
                    return Err(self.err("function declarations are not valid with bodies"));
                }
                let start = self.cur.offset;
                self.advance()?;
                let is_generator = self.cur.kind == Tok::Star;
                if is_generator {
                    self.advance()?;
                }
                let func = self.parse_function(
                    depth + 1,
                    false,
                    false,
                    false,
                    false,
                    is_generator,
                    start,
                )?;
                Ok(Stmt::Function {
                    func,
                    annex_b: annex_ok,
                })
            }
            Tok::Kw(Kw::Class) => {
                if self.no_lexical_decl {
                    return Err(
                        self.err("class declarations are not valid single-statement bodies")
                    );
                }
                let start = self.cur.offset;
                self.advance()?;
                Ok(Stmt::Class(self.parse_class(
                    depth + 1,
                    false,
                    Vec::new(),
                    start,
                )?))
            }
            // ClassDeclaration : DecoratorList? class BindingIdentifier ClassTail
            Tok::At => {
                if self.no_lexical_decl {
                    return Err(
                        self.err("class declarations are not valid single-statement bodies")
                    );
                }
                let start = self.cur.offset;
                let decorators = self.parse_decorators(depth + 1)?;
                if !self.at_kw(Kw::Class) {
                    return Err(self.err("decorators are only valid on classes"));
                }
                self.advance()?;
                Ok(Stmt::Class(self.parse_class(
                    depth + 1,
                    false,
                    decorators,
                    start,
                )?))
            }
            Tok::Kw(Kw::If) => self.parse_if(depth),
            Tok::Kw(Kw::While) => self.parse_while(depth),
            Tok::Kw(Kw::Do) => self.parse_do(depth),
            Tok::Kw(Kw::For) => self.parse_for(depth),
            Tok::Kw(Kw::Switch) => self.parse_switch(depth),
            Tok::Kw(Kw::Return) => self.parse_return(depth),
            Tok::Kw(Kw::Throw) => self.parse_throw(depth),
            Tok::Kw(Kw::Break) => self.parse_break_cont(depth, true),
            Tok::Kw(Kw::Continue) => self.parse_break_cont(depth, false),
            Tok::Kw(Kw::Try) => self.parse_try(depth),
            Tok::Kw(Kw::With) => self.parse_with(depth),
            Tok::Kw(Kw::Debugger) => {
                self.advance()?;
                self.semi()?;
                Ok(Stmt::Debugger)
            }
            Tok::Kw(Kw::Import) => {
                let mark = self.mark();
                self.advance()?;
                let call = matches!(self.cur.kind, Tok::LParen | Tok::Dot);
                self.rewind(mark);
                if call {
                    self.parse_expr_stmt(depth)
                } else {
                    self.parse_import(depth)
                }
            }
            Tok::Kw(Kw::Export) => self.parse_export(depth),
            Tok::Kw(Kw::Enum) => Err(self.err("'enum' is reserved")),
            Tok::Ident(_) => {
                if self.cur_is_exact("async") {
                    let mark = self.mark();
                    let async_start = self.cur.offset;
                    self.advance()?;
                    // Annex-B function statements predate async functions, so
                    // no single-statement body ever contains one — the with
                    // production's own bar and the shared lexical bar both
                    // reject here (ECMA-262 §14.11, §B.3.4 note).
                    if (self.no_lexical_decl || self.no_fn_decl)
                        && self.at_kw(Kw::Function)
                        && !self.cur.newline_before
                    {
                        return Err(self.err(
                            "async function declarations are not valid single-statement bodies",
                        ));
                    }
                    if self.at_kw(Kw::Function) && !self.cur.newline_before {
                        self.advance()?;
                        let is_generator = self.cur.kind == Tok::Star;
                        if is_generator {
                            self.advance()?;
                        }
                        let func = self.parse_function(
                            depth + 1,
                            false,
                            false,
                            false,
                            true,
                            is_generator,
                            async_start,
                        )?;
                        return Ok(Stmt::Function {
                            func,
                            annex_b: annex_ok,
                        });
                    }
                    self.rewind(mark);
                }
                if self.follows_colon()? {
                    self.parse_label(depth)
                } else {
                    self.parse_expr_stmt(depth)
                }
            }
            // Sloppy contextual keywords and escape-written reserved words
            // lead ordinary expression statements, and either may name a
            // label where the plain spelling may (ECMA-262 §12.1.1, §14.13.1).
            Tok::Kw(kw) if sloppy_keyword_name(kw).is_some() => {
                if self.follows_colon()? {
                    self.parse_label(depth)
                } else {
                    self.parse_expr_stmt(depth)
                }
            }
            Tok::EscapedKw(ref name) if escaped_kw_ident_valid(name) => {
                if self.follows_colon()? {
                    self.parse_label(depth)
                } else {
                    self.parse_expr_stmt(depth)
                }
            }
            _ => self.parse_expr_stmt(depth),
        }
    }

    /// `await` is an operator only when spelled exactly, in a context that
    /// allows AwaitExpression. Static blocks reserve the identifier and do
    /// not allow the expression (ECMA-262 §15.7.14).
    fn await_operator_token(&self) -> bool {
        !self.in_static_block && (self.in_async || self.module_top) && self.cur_is_exact("await")
    }

    fn cur_is(&self, name: &str) -> bool {
        matches!(&self.cur.kind, Tok::Ident(got) if got == name)
    }

    /// Contextual keywords are terminals and must be spelled exactly; an
    /// identifier produced through a Unicode escape is not the `async` terminal
    /// (ECMA-262 §2.1, §12.7.2, and §14.6).
    fn cur_is_exact(&self, name: &str) -> bool {
        self.cur_is(name)
            && self
                .lex
                .source()
                .get(self.cur.offset..self.cur.offset.saturating_add(name.len()))
                == Some(name)
    }

    fn follows_colon(&mut self) -> Result<bool, SyntaxError> {
        let mark = self.mark();
        self.advance()?;
        let yes = self.cur.kind == Tok::Colon && !self.cur.newline_before;
        self.rewind(mark);
        Ok(yes)
    }

    fn let_is_decl(&mut self) -> Result<bool, SyntaxError> {
        let mark = self.mark();
        self.advance()?;
        let yes = self.binding_start();
        self.rewind(mark);
        Ok(yes)
    }

    fn binding_start(&self) -> bool {
        matches!(self.cur.kind, Tok::LBrace | Tok::LBrack) || self.ident_text().is_some()
    }

    /// Whether the current position opens a function declaration — plain
    /// `function` or `async function` without a newline — for annex-B
    /// block-level marking (ECMA-262 §B.3.3).
    fn at_function_decl(&mut self) -> Result<bool, SyntaxError> {
        if matches!(self.cur.kind, Tok::Kw(Kw::Function)) {
            return Ok(true);
        }
        if !self.cur_is_exact("async") {
            return Ok(false);
        }
        let mark = self.mark();
        self.advance()?;
        let is_fn = self.at_kw(Kw::Function) && !self.cur.newline_before;
        self.rewind(mark);
        Ok(is_fn)
    }

    fn parse_block(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        let saved_no_decl = self.no_lexical_decl;
        let saved_no_fn = self.no_fn_decl;
        self.no_lexical_decl = false;
        self.no_fn_decl = false;
        let result = self.parse_block_inner(depth);
        self.no_lexical_decl = saved_no_decl;
        self.no_fn_decl = saved_no_fn;
        result
    }

    fn parse_block_inner(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        let saved = self.allow_module_items;
        self.allow_module_items = false;
        let result = self.parse_braced_statements(depth);
        self.allow_module_items = saved;
        result
    }

    fn parse_braced_statements(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        self.expect(Tok::LBrace, "'{'")?;
        // The matching `}` closes a Block, which is a statement: the token
        // after it starts a StatementListItem, so `/` there opens a
        // RegularExpressionLiteral rather than dividing the block's value
        // (ECMA-262 §12.9.5). Object literals keep the lexer's original
        // classification, where a closing brace ends an expression.
        if let Some(top) = self.brace_stack.last_mut() {
            *top = false;
        }
        let mut body = Vec::new();
        while self.cur.kind != Tok::RBrace && self.cur.kind != Tok::Eof {
            let annex = self.at_function_decl()?;
            body.push(self.parse_stmt(depth + 1, annex)?);
        }
        self.expect(Tok::RBrace, "'}'")?;
        check_block_declarations(&body)?;
        Ok(Stmt::Block(body))
    }

    fn parse_label(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        let name = self.take_name(false, false)?;
        // ECMA-262 §14.13.1: a label may not duplicate any label enclosing
        // it within the same function — the restriction is lexical, so
        // intervening blocks and loops do not lift it, though function
        // boundaries reset the active set entirely.
        if self.active_labels.contains(&name) {
            return Err(self.err(format!("duplicate label '{name}'")));
        }
        self.expect(Tok::Colon, "':'")?;
        self.active_labels.push(name.clone());
        let body = self.parse_body_stmt(depth);
        self.active_labels.pop();
        let body = body?;
        Ok(Stmt::Label {
            name,
            body: Box::new(body),
        })
    }

    fn parse_expr_stmt(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        // `using` declarations are contextual (ECMA-262 §14.3.3): the keyword
        // is only a declaration introducer when a binding identifier follows
        // it directly — `using = x`, `using.x`, and `using(x)` stay ordinary
        // expressions, and single-statement bodies reject the declaration
        // form exactly as they reject `let`.
        if self.cur_is_exact("using") && !self.no_lexical_decl {
            let mark = self.mark();
            self.advance()?;
            let declares = matches!(self.cur.kind, Tok::Ident(_))
                && self.ident_text().is_some_and(|text| text != "in");
            if declares {
                return self.parse_var(depth, VarKind::Using);
            }
            self.rewind(mark);
        }
        // `await using` declares in async contexts only (ECMA-262 §14.3.3) —
        // outside them the tokens stay an ordinary await expression over the
        // `using` identifier.
        if self.cur_is_exact("await") && (self.in_async || self.module_top) && !self.no_lexical_decl
        {
            let mark = self.mark();
            self.advance()?;
            let using_next = self.cur_is_exact("using");
            if using_next {
                self.advance()?;
            }
            let declares = using_next
                && matches!(self.cur.kind, Tok::Ident(_))
                && self.ident_text().is_some_and(|text| text != "in");
            if declares {
                return self.parse_var(depth, VarKind::AwaitUsing);
            }
            self.rewind(mark);
        }
        let expr = self.parse_expression(depth + 1, true)?;
        self.semi()?;
        Ok(Stmt::Expr(expr))
    }

    fn parse_var(&mut self, depth: u32, kind: VarKind) -> Result<Stmt, SyntaxError> {
        if matches!(kind, VarKind::Using | VarKind::AwaitUsing) {
            // The using binding list is identifier-only (ECMA-262 §14.3.3)
            // and the keyword has already been consumed by the detection
            // site, so parse the list directly.
            let decls = self.parse_decl_list(depth + 1, kind, true)?;
            for decl in &decls {
                if !matches!(decl.binding, Binding::Ident(_)) {
                    return Err(self.err("using declarations only bind simple identifiers"));
                }
            }
            self.semi()?;
            return Ok(Stmt::Var { kind, decls });
        }
        self.advance()?;
        let decls = self.parse_decl_list(depth + 1, kind, true)?;
        self.semi()?;
        Ok(Stmt::Var { kind, decls })
    }

    fn parse_decl_list(
        &mut self,
        depth: u32,
        kind: VarKind,
        allow_in: bool,
    ) -> Result<Vec<VarDecl>, SyntaxError> {
        let mut decls = Vec::new();
        loop {
            let binding = self.parse_binding(depth + 1, kind != VarKind::Var)?;
            let init = if self.bump_if(Tok::Eq)? {
                Some(self.parse_assign(depth + 1, allow_in)?)
            } else {
                if matches!(kind, VarKind::Const) && !matches!(binding, Binding::Ident(_)) {
                    return Err(self.err("const destructuring requires an initializer"));
                }
                if matches!(kind, VarKind::Const) {
                    return Err(self.err("const declaration requires an initializer"));
                }
                if matches!(kind, VarKind::Using | VarKind::AwaitUsing) {
                    return Err(self.err("using declaration requires an initializer"));
                }
                None
            };
            decls.push(VarDecl { binding, init });
            if !self.bump_if(Tok::Comma)? {
                break;
            }
        }
        Ok(decls)
    }

    /// Parses a single-statement body where lexical declarations cannot
    /// appear — control-flow bodies and labelled statements.
    fn parse_body_stmt(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        let saved = self.no_lexical_decl;
        self.no_lexical_decl = true;
        let result = self.parse_stmt(depth + 1, false);
        self.no_lexical_decl = saved;
        result
    }

    fn parse_if(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        self.advance()?;
        self.expect(Tok::LParen, "'('")?;
        let test = self.parse_expression(depth + 1, true)?;
        self.expect_stmt_rparen()?;
        let consequent = Box::new(self.parse_body_stmt(depth)?);
        let alternate = if self.eat_kw(Kw::Else)? {
            Some(Box::new(self.parse_body_stmt(depth)?))
        } else {
            None
        };
        Ok(Stmt::If {
            test,
            consequent,
            alternate,
        })
    }

    fn parse_while(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        self.advance()?;
        self.expect(Tok::LParen, "'('")?;
        let test = self.parse_expression(depth + 1, true)?;
        self.expect_stmt_rparen()?;
        let body = Box::new(self.parse_body_stmt(depth)?);
        Ok(Stmt::While { test, body })
    }

    fn parse_do(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        self.advance()?;
        let body = Box::new(self.parse_body_stmt(depth)?);
        if !self.eat_kw(Kw::While)? {
            return Err(self.err("expected 'while'"));
        }
        self.expect(Tok::LParen, "'('")?;
        let test = self.parse_expression(depth + 1, true)?;
        self.expect_stmt_rparen()?;
        let _ = self.bump_if(Tok::Semi)?;
        Ok(Stmt::Do { body, test })
    }

    fn parse_for(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        self.advance()?;
        // `for await (` and `for (await using …)` are valid in async functions
        // and at module top level (ECMA-262 §14.7.5). Nested functions clear
        // `module_top`, so a non-async function does not inherit it.
        let async_context = self.in_async || self.module_top;
        let is_await = self.cur_is_exact("await") && async_context;
        if is_await {
            self.advance()?;
        }
        self.expect(Tok::LParen, "'('")?;
        if self.bump_if(Tok::Semi)? {
            return self.finish_c_for(depth, None);
        }
        // `for (using …)` and `for (await using …)` head declarations are
        // contextual exactly as their statement forms are — the keyword only
        // introduces a declaration when a binding identifier directly follows
        // (ECMA-262 §14.7.5). `await using` uses the same async context as
        // `for await`, including module top level, not only `for await`.
        if self.cur_is_exact("using") {
            let mark = self.mark();
            self.advance()?;
            // `for (using of of …)` is never a declaration — the lookahead
            // exclusion keeps the identifier-expression reading of the
            // member-access loop shape — but `for (using of = …;;)` is one,
            // since the initializer makes the C-style production unambiguous
            // (ECMA-262 §14.7.5 lookahead applies to the of-production only).
            let declares = matches!(self.cur.kind, Tok::Ident(_))
                && self.ident_text().is_some_and(|text| text != "in");
            if declares {
                let binding = self.parse_binding(depth + 1, true)?;
                // A binding literally named `of` is only declarative when an
                // initializer follows — every other continuation keeps the
                // expression reading, since the of-production excludes it by
                // lookahead and nothing else is a valid declaration tail.
                let binding_is_of = matches!(&binding, Binding::Ident(name) if name == "of");
                if binding_is_of && self.cur.kind != Tok::Eq {
                    self.rewind(mark);
                    let expr = self.parse_expression(depth + 1, false)?;
                    if self.at_kw(Kw::In) || self.cur_is_exact("of") {
                        return self.finish_for_each(depth, ForLeft::Expr(expr), is_await);
                    }
                    self.expect(Tok::Semi, "';'")?;
                    return self.finish_c_for(depth, Some(ForInit::Expr(expr)));
                }
                if self.cur_is_exact("of") {
                    return self.finish_for_each(
                        depth,
                        ForLeft::Decl {
                            kind: VarKind::Using,
                            binding,
                            init: None,
                        },
                        is_await,
                    );
                }
                let init_expr = if self.bump_if(Tok::Eq)? {
                    Some(self.parse_assign(depth + 1, false)?)
                } else {
                    None
                };
                let mut decls = vec![VarDecl {
                    binding,
                    init: init_expr,
                }];
                if self.bump_if(Tok::Comma)? {
                    decls.extend(self.parse_decl_list(depth + 1, VarKind::Using, false)?);
                }
                self.expect(Tok::Semi, "';'")?;
                return self.finish_c_for(
                    depth,
                    Some(ForInit::Decl {
                        kind: VarKind::Using,
                        decls,
                    }),
                );
            }
            self.rewind(mark);
        }
        if self.cur_is_exact("await") && async_context {
            let mark = self.mark();
            self.advance()?;
            let using_next = self.cur_is_exact("using");
            if using_next {
                self.advance()?;
            }
            let declares = using_next
                && matches!(self.cur.kind, Tok::Ident(_))
                && self.ident_text().is_some_and(|text| text != "in");
            if declares {
                let binding = self.parse_binding(depth + 1, true)?;
                if self.cur_is_exact("of") {
                    return self.finish_for_each(
                        depth,
                        ForLeft::Decl {
                            kind: VarKind::AwaitUsing,
                            binding,
                            init: None,
                        },
                        is_await,
                    );
                }
                let init_expr = if self.bump_if(Tok::Eq)? {
                    Some(self.parse_assign(depth + 1, false)?)
                } else {
                    None
                };
                let mut decls = vec![VarDecl {
                    binding,
                    init: init_expr,
                }];
                if self.bump_if(Tok::Comma)? {
                    decls.extend(self.parse_decl_list(depth + 1, VarKind::AwaitUsing, false)?);
                }
                self.expect(Tok::Semi, "';'")?;
                return self.finish_c_for(
                    depth,
                    Some(ForInit::Decl {
                        kind: VarKind::AwaitUsing,
                        decls,
                    }),
                );
            }
            self.rewind(mark);
        }
        if self.at_kw(Kw::Var)
            || self.at_kw(Kw::Const)
            || (self.at_kw(Kw::Let) && self.let_is_decl()?)
        {
            let kind = if self.at_kw(Kw::Const) {
                VarKind::Const
            } else if self.at_kw(Kw::Let) {
                VarKind::Let
            } else {
                VarKind::Var
            };
            self.advance()?;
            let binding = self.parse_binding(depth + 1, kind != VarKind::Var)?;
            if self.at_kw(Kw::In) || self.cur_is_exact("of") {
                return self.finish_for_each(
                    depth,
                    ForLeft::Decl {
                        kind,
                        binding,
                        init: None,
                    },
                    is_await,
                );
            }
            let init_expr = if self.bump_if(Tok::Eq)? {
                Some(self.parse_assign(depth + 1, false)?)
            } else {
                None
            };
            if self.at_kw(Kw::In) || self.cur_is_exact("of") {
                // Annex B.3.5: a sloppy `for (var BindingIdentifier = init in expr)`
                // is legal. `let`/`const`, patterns, `for-of`, and strict mode are not.
                let annex_b = init_expr.is_some()
                    && kind == VarKind::Var
                    && self.at_kw(Kw::In)
                    && matches!(binding, Binding::Ident(_));
                if init_expr.is_some() && !annex_b {
                    return Err(self.err("for-in/of declaration cannot have an initializer"));
                }
                return self.finish_for_each(
                    depth,
                    ForLeft::Decl {
                        kind,
                        binding,
                        init: init_expr,
                    },
                    is_await,
                );
            }
            let mut decls = vec![VarDecl {
                binding,
                init: init_expr,
            }];
            if self.bump_if(Tok::Comma)? {
                decls.extend(self.parse_decl_list(depth + 1, kind, false)?);
            }
            self.expect(Tok::Semi, "';'")?;
            return self.finish_c_for(depth, Some(ForInit::Decl { kind, decls }));
        }
        // The synchronous production's `async of` lookahead exclusion is a
        // token-level rule: only the literally spelled `async` triggers it,
        // since an escape-spelled `\u0061sync` never matches a lookahead
        // (ECMA-262 §14.7.5 with §12.1.1). The for-await form commits to its
        // loop kind before the target parses, so its lookahead excludes only
        // `let` and the question never arises there.
        // `async of =>` is the async-arrow expression instead — the arrow
        // interpretation owns the token sequence, so the lookahead bar only
        // fires when `of` is not the arrow parameter (ECMA-262 §14.7.5 note:
        // the exclusion exists to keep `for (async of` unambiguous, and the
        // arrow form is already unambiguous the other way).
        if !is_await && self.cur_is_exact("async") {
            let mark = self.mark();
            self.advance()?;
            let mut barred = self.cur_is_exact("of");
            if barred {
                self.advance()?;
                barred = self.cur.kind != Tok::Arrow;
            }
            self.rewind(mark);
            if barred {
                return Err(self.err("'async' is not a valid for-of assignment target"));
            }
        }
        let expr = self.parse_expression(depth + 1, false)?;
        if self.at_kw(Kw::In) || self.cur_is_exact("of") {
            return self.finish_for_each(depth, ForLeft::Expr(expr), is_await);
        }
        self.expect(Tok::Semi, "';'")?;
        self.finish_c_for(depth, Some(ForInit::Expr(expr)))
    }

    fn finish_for_each(
        &mut self,
        depth: u32,
        left: ForLeft,
        is_await: bool,
    ) -> Result<Stmt, SyntaxError> {
        // ECMA-262 §14.7.5 static semantics: the expression head is a
        // LeftHandSideExpression whose AssignmentTargetType must be simple.
        if let ForLeft::Expr(expr) = &left {
            self.check_assign_target(expr)?;
        }
        let of = self.cur_is_exact("of");
        if of {
            self.advance()?;
        } else if !self.eat_kw(Kw::In)? {
            return Err(self.err("expected 'in' or 'of'"));
        }
        if is_await && !of {
            return Err(self.err("'for await' requires 'of', not 'in'"));
        }
        // Spec: ECMA-262 §14.7.5 — the for-of right side is an
        // AssignmentExpression, so a top-level comma sequence is an early
        // error; for-in takes a full Expression instead. A bare `async`
        // identifier is never a valid for-of assignment target (the `async of`
        // lookahead would be ambiguous with `for async (`).

        let right = if of {
            self.parse_assign(depth + 1, true)?
        } else {
            self.parse_expression(depth + 1, true)?
        };
        self.expect_stmt_rparen()?;
        // Spec: ECMA-262 §14.7.5 static semantics — a lexical declaration in
        // the head may not bind the same name twice (var duplicates are fine).
        if let ForLeft::Decl { kind, binding, .. } = &left {
            if !matches!(kind, VarKind::Var) {
                let mut names = Vec::new();
                collect_binding_idents(binding, &mut names);
                let mut seen = std::collections::HashSet::new();
                for name in &names {
                    if !seen.insert(name) {
                        return Err(self.err(format!(
                            "duplicate binding '{name}' in for head declaration"
                        )));
                    }
                }
            }
        }
        let body = Box::new(self.parse_body_stmt(depth)?);
        if of {
            Ok(Stmt::ForOf {
                left,
                right,
                body,
                is_await,
            })
        } else {
            Ok(Stmt::ForIn { left, right, body })
        }
    }

    fn finish_c_for(&mut self, depth: u32, init: Option<ForInit>) -> Result<Stmt, SyntaxError> {
        let test = if self.cur.kind == Tok::Semi {
            None
        } else {
            Some(self.parse_expression(depth + 1, true)?)
        };
        self.expect(Tok::Semi, "';'")?;
        let update = if self.cur.kind == Tok::RParen {
            None
        } else {
            Some(self.parse_expression(depth + 1, true)?)
        };
        self.expect_stmt_rparen()?;
        let body = Box::new(self.parse_body_stmt(depth)?);
        Ok(Stmt::For {
            init,
            test,
            update,
            body,
        })
    }

    fn parse_switch(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        let saved = self.allow_module_items;
        self.allow_module_items = false;
        let result = self.parse_switch_body(depth);
        self.allow_module_items = saved;
        result
    }

    fn parse_switch_body(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        self.advance()?;
        self.expect(Tok::LParen, "'('")?;
        let discriminant = self.parse_expression(depth + 1, true)?;
        self.expect(Tok::RParen, "')'")?;
        self.expect(Tok::LBrace, "'{'")?;
        // Spec: ECMA-262 §14.12 — CaseClause holds a StatementList, so an
        // enclosing single-statement body restriction never enters the switch.
        let saved_no_decl = self.no_lexical_decl;
        let saved_no_fn = self.no_fn_decl;
        self.no_lexical_decl = false;
        self.no_fn_decl = false;
        let parsed = (|| {
            let mut cases = Vec::new();
            let mut seen_default = false;
            while self.cur.kind != Tok::RBrace && self.cur.kind != Tok::Eof {
                let test = if self.eat_kw(Kw::Case)? {
                    let expr = self.parse_expression(depth + 1, true)?;
                    self.expect(Tok::Colon, "':'")?;
                    Some(expr)
                } else if self.eat_kw(Kw::Default)? {
                    if seen_default {
                        return Err(self.err("duplicate 'default' clause in switch"));
                    }
                    seen_default = true;
                    self.expect(Tok::Colon, "':'")?;
                    None
                } else {
                    return Err(self.err("expected 'case' or 'default'"));
                };
                let mut body = Vec::new();
                while !matches!(self.cur.kind, Tok::RBrace | Tok::Eof)
                    && !self.at_kw(Kw::Case)
                    && !self.at_kw(Kw::Default)
                {
                    // Case-block function declarations are block-level for annex-B
                    // purposes — the CaseBlock is a single lexical scope whose
                    // collisions validate as early errors (ECMA-262 §14.11.2).
                    let annex = self.at_function_decl()?;
                    body.push(self.parse_stmt(depth + 1, annex)?);
                }
                cases.push(SwitchCase { test, body });
            }
            Ok(cases)
        })();
        self.no_lexical_decl = saved_no_decl;
        self.no_fn_decl = saved_no_fn;
        let cases = parsed?;
        self.expect(Tok::RBrace, "'}'")?;
        Ok(Stmt::Switch {
            discriminant,
            cases,
        })
    }

    fn parse_return(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        // ECMA-262 §15.7.14: a class static block is not a function body for
        // `return` — the statement may not cross the block boundary even when
        // the class itself sits inside a function. Nested functions clear
        // the flag on entry, so their own returns parse unaffected.
        if self.in_static_block {
            return Err(self.err("'return' is not allowed in a class static block"));
        }
        self.advance()?;
        let argument = if self.cur.newline_before
            || matches!(self.cur.kind, Tok::Semi | Tok::RBrace | Tok::Eof)
        {
            None
        } else {
            Some(self.parse_expression(depth + 1, true)?)
        };
        self.semi()?;
        Ok(Stmt::Return(argument))
    }

    fn parse_throw(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        self.advance()?;
        if self.cur.newline_before {
            return Err(self.err("newline is not allowed after 'throw'"));
        }
        let argument = self.parse_expression(depth + 1, true)?;
        self.semi()?;
        Ok(Stmt::Throw(argument))
    }

    fn parse_break_cont(&mut self, _depth: u32, is_break: bool) -> Result<Stmt, SyntaxError> {
        self.advance()?;
        let label = if !self.cur.newline_before && self.ident_text().is_some() {
            Some(self.take_name(false, false)?)
        } else {
            None
        };
        self.semi()?;
        if is_break {
            Ok(Stmt::Break(label))
        } else {
            Ok(Stmt::Continue(label))
        }
    }

    fn parse_try(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        self.advance()?;
        let Stmt::Block(block) = self.parse_block(depth + 1)? else {
            return Err(self.err("expected try block"));
        };
        let handler = if self.eat_kw(Kw::Catch)? {
            let param = if self.bump_if(Tok::LParen)? {
                let binding = self.parse_binding(depth + 1, true)?;
                self.expect(Tok::RParen, "')'")?;
                Some(binding)
            } else {
                None
            };
            let Stmt::Block(body) = self.parse_block(depth + 1)? else {
                return Err(self.err("expected catch block"));
            };
            Some(Catch { param, body })
        } else {
            None
        };
        let finalizer = if self.eat_kw(Kw::Finally)? {
            let Stmt::Block(body) = self.parse_block(depth + 1)? else {
                return Err(self.err("expected finally block"));
            };
            Some(body)
        } else {
            None
        };
        if handler.is_none() && finalizer.is_none() {
            return Err(self.err("try requires catch or finally"));
        }
        Ok(Stmt::Try {
            block,
            handler,
            finalizer,
        })
    }

    fn parse_with(&mut self, depth: u32) -> Result<Stmt, SyntaxError> {
        self.advance()?;
        self.expect(Tok::LParen, "'('")?;
        let object = self.parse_expression(depth + 1, true)?;
        self.expect_stmt_rparen()?;
        let saved_fn = self.no_fn_decl;
        self.no_fn_decl = true;
        let body = self.parse_body_stmt(depth);
        self.no_fn_decl = saved_fn;
        let body = Box::new(body?);
        Ok(Stmt::With { object, body })
    }

    fn semi(&mut self) -> Result<(), SyntaxError> {
        if self.bump_if(Tok::Semi)? {
            return Ok(());
        }
        if self.cur.newline_before || matches!(self.cur.kind, Tok::RBrace | Tok::Eof) {
            return Ok(());
        }
        Err(self.err("expected ';'"))
    }

    fn parse_expression(&mut self, depth: u32, allow_in: bool) -> Result<Expr, SyntaxError> {
        self.depth(depth)?;
        let first = self.parse_assign(depth + 1, allow_in)?;
        if self.cur.kind != Tok::Comma {
            return Ok(first);
        }
        let mut items = vec![first];
        while self.bump_if(Tok::Comma)? {
            items.push(self.parse_assign(depth + 1, allow_in)?);
        }
        Ok(Expr::Sequence(items))
    }

    fn parse_assign(&mut self, depth: u32, allow_in: bool) -> Result<Expr, SyntaxError> {
        self.depth(depth)?;
        if self.cur.kind == Tok::Spread {
            return self.parse_spread(depth, allow_in);
        }
        if self.in_generator && matches!(self.cur.kind, Tok::Kw(Kw::Yield)) {
            return self.parse_yield(depth, allow_in);
        }
        let saved_arrow = self.allow_arrow;
        self.allow_arrow = true;
        let left = self.parse_cond(depth + 1, allow_in);
        self.allow_arrow = saved_arrow;
        let left = left?;
        match assign_op(&self.cur.kind) {
            Some(op) => self.finish_assign(depth, allow_in, op, left),
            None => Ok(left),
        }
    }

    #[inline(never)]
    fn parse_spread(&mut self, depth: u32, allow_in: bool) -> Result<Expr, SyntaxError> {
        self.advance()?;
        let inner = self.parse_assign(depth + 1, allow_in)?;
        Ok(Expr::Spread(Box::new(inner)))
    }

    /// Spec: ECMA-262 §27.3 `YieldExpression`. Valid only inside generator
    /// bodies; the operand is an assignment expression, `yield*` delegates,
    /// and a line break after `yield` ends the expression operand-less.
    #[inline(never)]
    fn parse_yield(&mut self, depth: u32, allow_in: bool) -> Result<Expr, SyntaxError> {
        self.advance()?;
        if self.cur.kind == Tok::Star && !self.cur.newline_before {
            self.advance()?;
            let value = self.parse_assign(depth + 1, allow_in)?;
            return Ok(Expr::Yield {
                delegate: true,
                value: Some(Box::new(value)),
            });
        }
        let operandless = self.cur.newline_before
            || matches!(
                self.cur.kind,
                Tok::RParen
                    | Tok::RBrack
                    | Tok::RBrace
                    | Tok::Comma
                    | Tok::Semi
                    | Tok::Colon
                    | Tok::Eof
            );
        if operandless {
            return Ok(Expr::Yield {
                delegate: false,
                value: None,
            });
        }
        let value = self.parse_assign(depth + 1, allow_in)?;
        Ok(Expr::Yield {
            delegate: false,
            value: Some(Box::new(value)),
        })
    }

    /// Parses the operator and right side of an assignment to `left`.
    #[inline(never)]
    fn finish_assign(
        &mut self,
        depth: u32,
        allow_in: bool,
        op: AssignOp,
        left: Expr,
    ) -> Result<Expr, SyntaxError> {
        self.advance()?;
        // ECMA-262 §13.15.1 static semantics: the left side must be a valid
        // assignment target. Plain `=` additionally accepts the array/object
        // cover forms as AssignmentPatterns; compound operators never do.
        if op == AssignOp::Assign {
            self.check_assign_target(&left)?;
        } else if matches!(
            op,
            AssignOp::LogicalAnd | AssignOp::LogicalOr | AssignOp::LogicalNullish
        ) {
            // Logical assignment requires a simple target. A sloppy call is
            // ~web-compat~, which is not simple, so `f() &&= 1` is a syntax
            // error. `=` and `+=` keep the runtime ReferenceError path.
            self.check_logical_target(&left)?;
        } else {
            self.check_simple_target(&left)?;
        }
        let right = self.parse_assign(depth + 1, allow_in)?;
        Ok(Expr::Assign {
            op,
            left: Box::new(left),
            right: Box::new(right),
        })
    }

    fn parse_cond(&mut self, depth: u32, allow_in: bool) -> Result<Expr, SyntaxError> {
        self.depth(depth)?;
        let test = self.parse_binary(depth + 1, allow_in, Tightness::LogicalOr)?;
        if !self.bump_if(Tok::Question)? {
            return Ok(test);
        }
        self.finish_cond(depth, allow_in, test)
    }

    #[inline(never)]
    fn finish_cond(&mut self, depth: u32, allow_in: bool, test: Expr) -> Result<Expr, SyntaxError> {
        let consequent = self.parse_assign(depth + 1, true)?;
        self.expect(Tok::Colon, "':'")?;
        let alternate = self.parse_assign(depth + 1, allow_in)?;
        Ok(Expr::Conditional {
            test: Box::new(test),
            consequent: Box::new(consequent),
            alternate: Box::new(alternate),
        })
    }

    /// Parses binary operators that bind at least as tightly as `weakest`.
    ///
    /// One loop serves every level of ECMA-262 §13.6 to §13.13, so an operand
    /// costs one stack frame however many levels it sits under.
    fn parse_binary(
        &mut self,
        depth: u32,
        allow_in: bool,
        weakest: Tightness,
    ) -> Result<Expr, SyntaxError> {
        self.depth(depth)?;
        let outer = self.take_chain();
        // `PrivateIdentifier in ShiftExpression` is its own production of
        // RelationalExpression. A private name is not a primary, so it cannot
        // be the right operand (`#f in #f in this` is a syntax error;
        // `#f in this in this` is not).
        let mut left = if weakest <= Tightness::Relational
            && allow_in
            && matches!(self.cur.kind, Tok::PrivateIdent(_))
        {
            self.parse_private_in(depth, allow_in)?
        } else {
            self.parse_pow(depth + 1)?
        };
        while let Some((binding, op)) = binary_operator(&self.cur.kind, allow_in) {
            if binding < weakest {
                break;
            }
            self.allow_arrow = false;
            self.advance()?;
            let right = self.parse_binary(depth + 1, allow_in, binding.tighter())?;
            check_logical_mix(op, &left, &right).map_err(|message| self.err(message))?;
            self.grow_chain()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        self.chain = self.chain.max(outer);
        Ok(left)
    }

    #[inline(never)]
    fn parse_private_in(&mut self, depth: u32, allow_in: bool) -> Result<Expr, SyntaxError> {
        let Tok::PrivateIdent(name) = self.cur.kind.clone() else {
            return Err(self.err("private name is only valid on the left of 'in'"));
        };
        self.advance()?;
        if !matches!(self.cur.kind, Tok::Kw(Kw::In)) {
            return Err(self.err("private name is only valid on the left of 'in'"));
        }
        self.allow_arrow = false;
        self.advance()?;
        let right = self.parse_binary(depth + 1, allow_in, Tightness::Shift)?;
        self.grow_chain()?;
        Ok(Expr::Binary {
            op: BinOp::In,
            left: Box::new(Expr::PrivateName(name)),
            right: Box::new(right),
        })
    }

    fn parse_pow(&mut self, depth: u32) -> Result<Expr, SyntaxError> {
        self.depth(depth)?;
        let left = self.parse_unary(depth + 1)?;
        if self.cur.kind == Tok::StarStar {
            // ECMA-262 §13.8.1: the exponentiation grammar admits only an
            // UpdateExpression on the left — a unary `-x ** 2` / `delete x ** 2`
            // is an early error rather than a precedence reading.
            if matches!(left, Expr::Unary { .. }) {
                return Err(self.err("unary expression is not allowed on the left of '**'"));
            }
            self.allow_arrow = false;
            self.advance()?;
            let right = self.parse_pow(depth + 1)?;
            return Ok(Expr::Binary {
                op: BinOp::Pow,
                left: Box::new(left),
                right: Box::new(right),
            });
        }
        Ok(left)
    }

    fn parse_unary(&mut self, depth: u32) -> Result<Expr, SyntaxError> {
        self.depth(depth)?;
        if self.at_prefix_operator() {
            return self.parse_prefix(depth);
        }
        if self.at_kw(Kw::New) {
            return self.parse_new(depth + 1);
        }
        let primary = self.parse_primary(depth + 1)?;
        self.parse_postfix(depth + 1, primary, false)
    }

    /// Whether the current token starts a `UnaryExpression`,
    /// `UpdateExpression` or `AwaitExpression` with a prefix operator.
    fn at_prefix_operator(&self) -> bool {
        matches!(self.cur.kind, Tok::Inc | Tok::Dec)
            || unary_operator(&self.cur.kind).is_some()
            || self.await_operator_token()
    }

    /// The `++`, `--`, unary and `await` forms.
    #[inline(never)]
    fn parse_prefix(&mut self, depth: u32) -> Result<Expr, SyntaxError> {
        // Prefix update expressions have no newline restriction — the
        // no-LineTerminator rule applies only to postfix ++/-- (ECMA-262
        // §13.4.1.1). Gating the prefix path on newline_before broke every
        //  that started its own line after ASI.
        if matches!(self.cur.kind, Tok::Inc | Tok::Dec) {
            let op = if self.cur.kind == Tok::Inc {
                UpdateOp::Inc
            } else {
                UpdateOp::Dec
            };
            self.allow_arrow = false;
            self.advance()?;
            let argument = self.parse_unary(depth + 1)?;
            self.check_simple_target(&argument)?;
            return Ok(Expr::Update {
                op,
                prefix: true,
                argument: Box::new(argument),
            });
        }
        if let Some(op) = unary_operator(&self.cur.kind) {
            self.allow_arrow = false;
            self.advance()?;
            let argument = self.parse_unary(depth + 1)?;
            // ECMA-262 §13.5.1.1: deleting a private reference is an early
            // error in all code — private elements are not configurable.
            if op == UnaryOp::Delete && expr_is_private_reference(&argument) {
                return Err(self.err("private elements cannot be deleted"));
            }
            return Ok(Expr::Unary {
                op,
                argument: Box::new(argument),
            });
        }
        self.allow_arrow = false;
        self.advance()?;
        let argument = self.parse_unary(depth + 1)?;
        Ok(Expr::Await(Box::new(argument)))
    }

    fn parse_import_call(&mut self, depth: u32) -> Result<Expr, SyntaxError> {
        self.depth(depth)?;
        self.allow_arrow = false;
        self.advance()?;
        if self.bump_if(Tok::Dot)? {
            if self.cur_is_exact("meta") {
                if !self.in_module {
                    return Err(self.err("import.meta is only valid in a module"));
                }
                self.advance()?;
                return Ok(Expr::ImportMeta);
            }
            if self.cur_is_exact("defer") {
                self.advance()?;
                return self.finish_import_call(depth, false, true);
            }
            if !self.cur_is_exact("source") {
                return Err(self.err("expected 'import.meta', 'import.source', or 'import.defer'"));
            }
            self.advance()?;
            return self.finish_import_call(depth, true, false);
        }
        self.finish_import_call(depth, false, false)
    }

    fn finish_import_call(
        &mut self,
        depth: u32,
        source_phase: bool,
        defer_phase: bool,
    ) -> Result<Expr, SyntaxError> {
        self.expect(Tok::LParen, "'('")?;
        if (source_phase || defer_phase) && self.cur.kind == Tok::RParen {
            return Err(self.err("import call requires a specifier"));
        }
        if self.cur.kind == Tok::Spread {
            return Err(self.err("import() does not accept a rest argument"));
        }
        let specifier = self.parse_assign(depth + 1, true)?;
        let options = if self.bump_if(Tok::Comma)? && self.cur.kind != Tok::RParen {
            if source_phase || defer_phase {
                return Err(self.err("this import call accepts one argument"));
            }
            Some(Box::new(self.parse_assign(depth + 1, true)?))
        } else {
            None
        };
        if self.bump_if(Tok::Comma)? && self.cur.kind != Tok::RParen {
            return Err(self.err("import() accepts at most two arguments"));
        }
        self.expect(Tok::RParen, "')'")?;
        Ok(Expr::ImportCall {
            specifier: Box::new(specifier),
            options,
            source_phase,
            defer_phase,
        })
    }

    fn parse_new(&mut self, depth: u32) -> Result<Expr, SyntaxError> {
        self.depth(depth)?;
        self.allow_arrow = false;
        self.advance()?;
        if self.bump_if(Tok::Dot)? {
            if self.cur_is_exact("target") {
                self.advance()?;
                // Member access and optional chaining continue off the
                // meta-property exactly as they do off any primary
                // (ECMA-262 §13.3 — `new.target?.a` is a valid chain).
                return self.parse_postfix(depth + 1, Expr::NewTarget, false);
            }
            return Err(self.err("expected 'new.target'"));
        }
        let callee_base = if self.at_kw(Kw::New) {
            self.parse_new(depth + 1)?
        } else {
            let primary = self.parse_primary(depth + 1)?;
            self.parse_postfix(depth + 1, primary, true)?
        };
        if import_call_rooted(&callee_base) {
            return Err(self.err("'import' cannot be constructed"));
        }
        let arguments = if self.cur.kind == Tok::LParen {
            self.parse_args(depth + 1)?
        } else {
            Vec::new()
        };
        let node = Expr::New {
            callee: Box::new(callee_base),
            arguments,
        };
        self.parse_postfix(depth + 1, node, false)
    }

    fn parse_postfix(
        &mut self,
        depth: u32,
        mut expr: Expr,
        stop_call: bool,
    ) -> Result<Expr, SyntaxError> {
        self.depth(depth)?;
        // A template literal can never tag through an optional chain — once
        // any `?.` link enters the chain the tail productions exclude
        // TemplateLiteral outright (ECMA-262 §13.3 early errors).
        let mut chain_optional = false;
        loop {
            expr = match self.cur.kind {
                Tok::QDot => {
                    chain_optional = true;
                    self.parse_optional_link(depth, expr)?
                }
                Tok::Dot => self.parse_named_member(expr, false)?,
                Tok::LBrack => self.parse_computed_member(depth, expr, false)?,
                Tok::LParen if !stop_call => self.parse_call(depth, expr, false)?,
                Tok::Inc | Tok::Dec if !self.cur.newline_before => {
                    self.parse_postfix_update(expr)?
                }
                Tok::Template { .. } if chain_optional => {
                    return Err(self.err("template literal cannot tag an optional chain"));
                }
                Tok::Template { .. } => self.parse_tagged_template(depth, expr)?,
                _ => return Ok(expr),
            };
        }
    }

    /// The link that follows `?.`: a call, a computed member or a name.
    #[inline(never)]
    fn parse_optional_link(&mut self, depth: u32, object: Expr) -> Result<Expr, SyntaxError> {
        // `advance` here consumes the `?.`; the member parsers below start on
        // the token that follows it.
        self.advance()?;
        match self.cur.kind {
            Tok::LParen => self.parse_call(depth, object, true),
            Tok::LBrack => self.parse_computed_member(depth, object, true),
            _ => self.finish_named_member(object, true),
        }
    }

    /// `.name` after `object`.
    #[inline(never)]
    fn parse_named_member(&mut self, object: Expr, optional: bool) -> Result<Expr, SyntaxError> {
        self.advance()?;
        self.finish_named_member(object, optional)
    }

    #[inline(never)]
    fn finish_named_member(&mut self, object: Expr, optional: bool) -> Result<Expr, SyntaxError> {
        let property = self.property_name()?;
        // SuperProperty is `super.IdentifierName` or `super[expr]`.
        // `super.#x` is not in the grammar (ECMA-262 §13.3.7).
        self.reject_super_private(&object, &property)?;
        self.grow_chain()?;
        Ok(Expr::Member {
            object: Box::new(object),
            property: Box::new(property),
            computed: false,
            optional,
        })
    }

    /// `[expression]` after `object`.
    #[inline(never)]
    fn parse_computed_member(
        &mut self,
        depth: u32,
        object: Expr,
        optional: bool,
    ) -> Result<Expr, SyntaxError> {
        self.advance()?;
        let property = self.parse_expression(depth + 1, true)?;
        self.expect(Tok::RBrack, "']'")?;
        self.grow_chain()?;
        Ok(Expr::Member {
            object: Box::new(object),
            property: Box::new(property),
            computed: true,
            optional,
        })
    }

    /// An argument list applied to `callee`.
    #[inline(never)]
    fn parse_call(
        &mut self,
        depth: u32,
        callee: Expr,
        optional: bool,
    ) -> Result<Expr, SyntaxError> {
        let arguments = self.parse_args(depth + 1)?;
        self.grow_chain()?;
        Ok(Expr::Call {
            callee: Box::new(callee),
            arguments,
            optional,
        })
    }

    /// Postfix `++` or `--` on `argument`.
    #[inline(never)]
    fn parse_postfix_update(&mut self, argument: Expr) -> Result<Expr, SyntaxError> {
        let op = if self.cur.kind == Tok::Inc {
            UpdateOp::Inc
        } else {
            UpdateOp::Dec
        };
        self.advance()?;
        self.check_simple_target(&argument)?;
        self.grow_chain()?;
        Ok(Expr::Update {
            op,
            prefix: false,
            argument: Box::new(argument),
        })
    }

    /// Spec: ECMA-262 §13.3.11 — a template literal directly after a member or
    /// call expression is a tagged-template call. No line terminator
    /// restriction applies.
    #[inline(never)]
    fn parse_tagged_template(&mut self, depth: u32, tag: Expr) -> Result<Expr, SyntaxError> {
        let Tok::Template { cooked, raw, tail } = self.cur.kind.clone() else {
            return Err(self.err("expected template literal"));
        };
        let parts = self.parse_template_parts(depth + 1, cooked, raw, tail)?;
        self.grow_chain()?;
        Ok(Expr::TaggedTemplate {
            tag: Box::new(tag),
            parts,
        })
    }

    fn property_name(&mut self) -> Result<Expr, SyntaxError> {
        if let Tok::PrivateIdent(name) = &self.cur.kind {
            let name = name.clone();
            self.advance()?;
            return Ok(Expr::PrivateName(name));
        }
        if let Tok::EscapedKw(name) = &self.cur.kind {
            let name = name.clone();
            self.advance()?;
            return Ok(Expr::String {
                value: name,
                legacy_octal_escape: false,
                units: None,
                escaped: false,
            });
        }
        if let Some(name) = self.ident_text() {
            self.advance()?;
            return Ok(Expr::String {
                value: name,
                legacy_octal_escape: false,
                units: None,
                escaped: false,
            });
        }
        if let Tok::Kw(kw) = self.cur.kind {
            let Some(name) = keyword_token_name(kw) else {
                return Err(self.err("expected property name"));
            };
            self.advance()?;
            return Ok(Expr::String {
                value: name.to_owned(),
                legacy_octal_escape: false,
                units: None,
                escaped: false,
            });
        }
        Err(self.err("expected property name"))
    }

    fn parse_args(&mut self, depth: u32) -> Result<Vec<Arg>, SyntaxError> {
        self.expect(Tok::LParen, "'('")?;
        let mut args = Vec::new();
        if self.bump_if(Tok::RParen)? {
            return Ok(args);
        }
        loop {
            if self.cur.kind == Tok::Spread {
                self.advance()?;
                args.push(Arg::Spread(self.parse_assign(depth + 1, true)?));
            } else {
                args.push(Arg::Expr(self.parse_assign(depth + 1, true)?));
            }
            if self.bump_if(Tok::Comma)? {
                if self.cur.kind == Tok::RParen {
                    break;
                }
                continue;
            }
            break;
        }
        self.expect(Tok::RParen, "')'")?;
        Ok(args)
    }

    fn parse_primary(&mut self, depth: u32) -> Result<Expr, SyntaxError> {
        self.depth(depth)?;
        // The bracketed forms are what source nests deepest, so a level of
        // them does not pay for the locals of every other primary.
        match self.cur.kind {
            Tok::LParen => self.parse_paren(depth + 1, None),
            Tok::LBrack => self.parse_array(depth + 1),
            Tok::LBrace => self.parse_object(depth + 1),
            Tok::Kw(Kw::Function) => self.parse_function_expression(depth),
            _ => self.parse_word_or_literal(depth),
        }
    }

    #[inline(never)]
    fn parse_function_expression(&mut self, depth: u32) -> Result<Expr, SyntaxError> {
        let start = self.cur.offset;
        self.advance()?;
        let is_generator = self.cur.kind == Tok::Star;
        if is_generator {
            self.advance()?;
        }
        Ok(Expr::Function(self.parse_function(
            depth + 1,
            true,
            false,
            false,
            false,
            is_generator,
            start,
        )?))
    }

    #[inline(never)]
    fn parse_word_or_literal(&mut self, depth: u32) -> Result<Expr, SyntaxError> {
        match self.cur.kind.clone() {
            // PrivateIdentifier is not a PrimaryExpression. `parse_binary`
            // accepts it only as the left operand of `in`.
            Tok::Kw(Kw::Import) => self.parse_import_call(depth),
            Tok::PrivateIdent(_) => Err(self.err("private name is only valid on the left of 'in'")),
            Tok::Ident(name) => {
                if name == "async" && self.cur_is_exact("async") {
                    let mark = self.mark();
                    // `async` is part of an AsyncArrowFunction's and
                    // AsyncFunctionExpression's production text, so the
                    // offset is captured before the token is consumed.
                    let async_start = self.cur.offset;
                    self.advance()?;
                    if self.at_kw(Kw::Function) && !self.cur.newline_before {
                        self.advance()?;
                        let is_generator = self.cur.kind == Tok::Star;
                        if is_generator {
                            self.advance()?;
                        }
                        return Ok(Expr::Function(self.parse_function(
                            depth + 1,
                            true,
                            false,
                            false,
                            true,
                            is_generator,
                            async_start,
                        )?));
                    }
                    if !self.cur.newline_before {
                        if let Some(param) = self.ident_text() {
                            let arrow_mark = self.mark();
                            self.advance()?;
                            if self.allow_arrow
                                && self.cur.kind == Tok::Arrow
                                && !self.cur.newline_before
                            {
                                self.advance()?;
                                return self.parse_arrow(
                                    depth + 1,
                                    vec![BindingElement {
                                        binding: Binding::Ident(param),
                                        default: None,
                                    }],
                                    None,
                                    true,
                                    async_start,
                                );
                            }
                            self.rewind(arrow_mark);
                        }
                        if self.allow_arrow
                            && self.cur.kind == Tok::LParen
                            && self.async_paren_is_arrow()?
                        {
                            return self.parse_paren(depth + 1, Some(async_start));
                        }
                    }
                    self.rewind(mark);
                }
                let owned = match &self.cur.kind {
                    Tok::Ident(name) => name.clone(),
                    _ => return Err(self.err("expected identifier")),
                };
                // `await` and `yield` are not IdentifierReference values in
                // async function and generator bodies respectively — their
                // use there is an early error even in sloppy mode, including
                // the arrow-parameter form handled just below (ECMA-262
                // §12.1.1, §13.1.1).
                if (self.in_module || self.in_async || self.in_static_block) && owned == "await" {
                    return Err(self
                        .err("'await' is not a valid identifier reference in an async function"));
                }
                if self.in_generator && owned == "yield" {
                    return Err(
                        self.err("'yield' is not a valid identifier reference in a generator")
                    );
                }
                let ident_start = self.cur.offset;
                self.advance()?;
                if self.allow_arrow && self.cur.kind == Tok::Arrow && !self.cur.newline_before {
                    self.advance()?;
                    return self.parse_arrow(
                        depth + 1,
                        vec![BindingElement {
                            binding: Binding::Ident(owned),
                            default: None,
                        }],
                        None,
                        false,
                        ident_start,
                    );
                }
                Ok(Expr::Ident(owned))
            }
            Tok::Kw(Kw::This) => {
                self.advance()?;
                Ok(Expr::This)
            }
            Tok::Kw(Kw::Super) => {
                self.advance()?;
                Ok(Expr::Super)
            }
            Tok::Kw(Kw::Null) => {
                self.advance()?;
                Ok(Expr::Null)
            }
            Tok::Kw(Kw::True) => {
                self.advance()?;
                Ok(Expr::Bool(true))
            }
            Tok::Kw(Kw::False) => {
                self.advance()?;
                Ok(Expr::Bool(false))
            }
            Tok::Kw(Kw::Class) => {
                let start = self.cur.offset;
                self.advance()?;
                Ok(Expr::Class(self.parse_class(
                    depth + 1,
                    true,
                    Vec::new(),
                    start,
                )?))
            }
            // ClassExpression : DecoratorList? class ClassTail
            Tok::At => {
                let start = self.cur.offset;
                let decorators = self.parse_decorators(depth + 1)?;
                if !self.at_kw(Kw::Class) {
                    return Err(self.err("decorators are only valid on classes"));
                }
                self.advance()?;
                Ok(Expr::Class(self.parse_class(
                    depth + 1,
                    true,
                    decorators,
                    start,
                )?))
            }
            Tok::Number { value, legacy } => {
                self.advance()?;
                Ok(Expr::Number { value, legacy })
            }
            Tok::BigInt(text) => {
                self.advance()?;
                Ok(Expr::BigInt(text))
            }
            Tok::String {
                value,
                legacy_octal_escape,
                units,
                escaped,
            } => {
                self.advance()?;
                Ok(Expr::String {
                    value,
                    legacy_octal_escape,
                    units,
                    escaped,
                })
            }
            Tok::Regex {
                pattern,
                flags,
                units,
            } => {
                self.advance()?;
                Ok(Expr::Regex {
                    pattern,
                    flags,
                    units,
                })
            }
            Tok::Template { cooked, raw, tail } => {
                self.parse_template(depth + 1, cooked, raw, tail)
            }
            Tok::EscapedKw(name) if escaped_kw_ident_valid(&name) => {
                // Escape-written contextual keywords carry the same sloppy
                // identifier validity as their plain spellings (ECMA-262
                // §12.1.1 — only true reserved words are barred); inside
                // generators `yield` is genuinely reserved, so neither
                // spelling may be a reference there.
                let owned = name.clone();
                if self.in_generator && owned == "yield" {
                    return Err(
                        self.err("'yield' is not a valid identifier reference in a generator")
                    );
                }
                if (self.in_module || self.in_async || self.in_static_block) && owned == "await" {
                    return Err(self
                        .err("'await' is not a valid identifier reference in an async function"));
                }
                let ident_start = self.cur.offset;
                self.advance()?;
                if self.allow_arrow && self.cur.kind == Tok::Arrow && !self.cur.newline_before {
                    self.advance()?;
                    return self.parse_arrow(
                        depth + 1,
                        vec![BindingElement {
                            binding: Binding::Ident(owned),
                            default: None,
                        }],
                        None,
                        false,
                        ident_start,
                    );
                }
                Ok(Expr::Ident(owned))
            }
            Tok::Kw(kw) if sloppy_keyword_name(kw).is_some() => {
                let name = sloppy_keyword_name(kw).unwrap_or("").to_owned();
                // Inside generator and async bodies the keyword forms of
                // `yield` / `await` are never IdentifierReference values —
                // positions that cannot parse as yield/await expressions are
                // early errors rather than sloppy identifier references
                // (ECMA-262 §12.1.1).
                if self.in_generator && kw == Kw::Yield {
                    return Err(
                        self.err("'yield' is not a valid identifier reference in a generator")
                    );
                }
                let ident_start = self.cur.offset;
                self.advance()?;
                // A keyword-spelled sloppy identifier introduces a
                // single-parameter arrow exactly as an ordinary identifier
                // does (`yield => 1` is valid sloppy code outside generators).
                if self.allow_arrow && self.cur.kind == Tok::Arrow && !self.cur.newline_before {
                    self.advance()?;
                    return self.parse_arrow(
                        depth + 1,
                        vec![BindingElement {
                            binding: Binding::Ident(name),
                            default: None,
                        }],
                        None,
                        false,
                        ident_start,
                    );
                }
                Ok(Expr::Ident(name))
            }
            _ => Err(self.err("expected expression")),
        }
    }

    /// Scans a parenthesized `async` arrow head without committing to it. The
    /// delimiter scan is deliberately lexical: malformed input rewinds and is
    /// then reported by the ordinary expression parser.
    fn async_paren_is_arrow(&mut self) -> Result<bool, SyntaxError> {
        let mark = self.mark();
        let mut depth = 0_u32;
        let mut yes = false;
        loop {
            match self.cur.kind {
                Tok::LParen | Tok::LBrace | Tok::LBrack => {
                    depth = depth.saturating_add(1);
                }
                Tok::RParen | Tok::RBrace | Tok::RBrack => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        self.advance()?;
                        yes = self.cur.kind == Tok::Arrow && !self.cur.newline_before;
                        break;
                    }
                }
                Tok::Eof => break,
                _ => {}
            }
            self.advance()?;
        }
        self.rewind(mark);
        Ok(yes)
    }

    /// Parses a parenthesized expression or parameter-cover list.
    ///
    /// `async_start` is the offset of the `async` token when this is the head
    /// of an `AsyncArrowFunction`; the arrow's source text then begins there
    /// rather than at the `(`.
    fn parse_paren(&mut self, depth: u32, async_start: Option<usize>) -> Result<Expr, SyntaxError> {
        let is_async = async_start.is_some();
        let start = async_start.unwrap_or(self.cur.offset);
        self.expect(Tok::LParen, "'('")?;
        if self.bump_if(Tok::RParen)? {
            if self.allow_arrow && self.cur.kind == Tok::Arrow && !self.cur.newline_before {
                self.advance()?;
                return self.parse_arrow(depth + 1, Vec::new(), None, is_async, start);
            }
            return Err(self.err("empty parentheses are not an expression"));
        }
        let mut items = Vec::new();
        let mut rest = None;
        loop {
            if self.cur.kind == Tok::Spread {
                self.advance()?;
                let binding = self.parse_assign(depth + 1, true)?;
                if matches!(
                    binding,
                    Expr::Assign {
                        op: AssignOp::Assign,
                        ..
                    }
                ) {
                    return Err(self.err("rest parameter cannot have an initializer"));
                }
                rest = Some(Box::new(self.cover_binding(binding)?));
                if self.cur.kind == Tok::Comma {
                    return Err(self.err("rest parameter must not be followed by a comma"));
                }
                break;
            }
            items.push(self.parse_assign(depth + 1, true)?);
            if self.bump_if(Tok::Comma)? {
                if self.cur.kind == Tok::RParen {
                    break;
                }
                continue;
            }
            break;
        }
        self.expect(Tok::RParen, "')'")?;
        self.finish_paren(depth, items, rest, is_async, start)
    }

    /// Reads a parenthesized list as arrow parameters when `=>` follows, and
    /// as an expression otherwise.
    #[inline(never)]
    fn finish_paren(
        &mut self,
        depth: u32,
        items: Vec<Expr>,
        rest: Option<Box<Binding>>,
        is_async: bool,
        start: usize,
    ) -> Result<Expr, SyntaxError> {
        if self.allow_arrow && self.cur.kind == Tok::Arrow && !self.cur.newline_before {
            self.advance()?;
            let mut params = Vec::new();
            for item in items {
                params.push(self.cover_element(item)?);
            }
            return self.parse_arrow(depth + 1, params, rest, is_async, start);
        }
        if rest.is_some() {
            return Err(self.err("spread is not valid in a parenthesized expression"));
        }
        let inner = if items.len() == 1 {
            match items.into_iter().next() {
                Some(expr) => expr,
                None => return Err(self.err("empty parentheses are not an expression")),
            }
        } else {
            Expr::Sequence(items)
        };
        Ok(Expr::Paren(Box::new(inner)))
    }

    fn parse_arrow(
        &mut self,
        depth: u32,
        params: Vec<BindingElement>,
        rest: Option<Box<Binding>>,
        is_async: bool,
        start: usize,
    ) -> Result<Expr, SyntaxError> {
        if is_async && async_params_are_invalid(&params, rest.as_deref()) {
            return Err(self.err("'await' is not valid in async arrow parameters"));
        }
        let outer_async = self.in_async;
        self.in_async = is_async;
        let outer_module_top = self.module_top;
        self.module_top = false;
        let outer_static = self.in_static_block;
        self.in_static_block = false;
        let outer_labels_arrow = std::mem::take(&mut self.active_labels);
        let saved_no_decl = self.no_lexical_decl;
        let saved_no_fn = self.no_fn_decl;
        let parsed = (|| {
            if self.cur.kind == Tok::LBrace {
                self.advance()?;
                // An arrow function is an expression, so its closing brace
                // ends a value rather than a statement.
                if let Some(top) = self.brace_stack.last_mut() {
                    *top = true;
                }
                // Spec: ECMA-262 §15.3 — FunctionBody is a StatementList, not a
                // single-statement context.
                self.no_lexical_decl = false;
                self.no_fn_decl = false;
                let stmts = self.parse_stmt_list(depth + 1, false)?;
                self.expect(Tok::RBrace, "'}'")?;
                let strict = has_use_strict(&stmts);
                Ok((stmts, None, strict))
            } else {
                let expr = self.parse_assign(depth + 1, true)?;
                Ok((Vec::new(), Some(Box::new(expr)), false))
            }
        })();
        self.no_lexical_decl = saved_no_decl;
        self.no_fn_decl = saved_no_fn;
        self.in_static_block = outer_static;
        self.in_async = outer_async;
        self.module_top = outer_module_top;
        self.active_labels = outer_labels_arrow;
        let (mut body, expression, strict) = parsed?;
        // The arrow's [[SourceText]] ends at its block's closing brace or at
        // the last token of its expression body (ECMA-262 §20.2.3.5 —
        // `ArrowFunction` / `AsyncArrowFunction`).
        let source = self.source_slice(start, self.last_end);
        if strict && params_are_non_simple(&params, rest.as_deref()) {
            return Err(
                self.err("strict directive is not allowed in an arrow with non-simple parameters")
            );
        }
        if strict {
            propagate_strict(&mut body);
            enforce_strict_list(&body)?;
            for param in &params {
                enforce_strict_binding(&param.binding)?;
            }
            if let Some(rest) = rest.as_deref() {
                enforce_strict_binding(rest)?;
            }
        }
        // Arrow formal parameters are UniqueFormalParameters even when the body
        // is non-strict and every parameter is simple (ECMA-262 §14.2.1).
        reject_duplicate_or_strict_params(&params, rest.as_deref())?;
        reject_formals_body_duplicates(&params, rest.as_deref(), &body)?;
        Ok(Expr::Arrow(Func {
            name: None,
            params,
            rest,
            body,
            expression,
            arrow: true,
            is_async,
            is_generator: false,
            strict,
            mentions_arguments: true,
            source,
        }))
    }

    fn parse_array(&mut self, depth: u32) -> Result<Expr, SyntaxError> {
        self.expect(Tok::LBrack, "'['")?;
        let mut elements = Vec::new();
        let mut trailing_comma = false;
        loop {
            if self.bump_if(Tok::RBrack)? {
                break;
            }
            if self.bump_if(Tok::Comma)? {
                elements.push(None);
                trailing_comma = true;
                continue;
            }
            trailing_comma = false;
            if self.cur.kind == Tok::Spread {
                self.advance()?;
                elements.push(Some(Expr::Spread(Box::new(
                    self.parse_assign(depth + 1, true)?,
                ))));
            } else {
                elements.push(Some(self.parse_assign(depth + 1, true)?));
            }
            if self.bump_if(Tok::Comma)? {
                trailing_comma = true;
                continue;
            }
            self.expect(Tok::RBrack, "']'")?;
            break;
        }
        Ok(Expr::Array {
            elements,
            trailing_comma,
        })
    }

    fn parse_object(&mut self, depth: u32) -> Result<Expr, SyntaxError> {
        self.expect(Tok::LBrace, "'{'")?;
        let mut props = Vec::new();
        let mut trailing_comma = false;
        if self.bump_if(Tok::RBrace)? {
            return Ok(Expr::Object {
                props,
                trailing_comma,
            });
        }
        loop {
            if self.cur.kind == Tok::Spread {
                self.advance()?;
                props.push(ObjProp::Spread(self.parse_assign(depth + 1, true)?));
            } else {
                props.push(self.parse_obj_prop(depth + 1)?);
            }
            if self.bump_if(Tok::Comma)? {
                if self.cur.kind == Tok::RBrace {
                    trailing_comma = true;
                    break;
                }
                continue;
            }
            break;
        }
        self.expect(Tok::RBrace, "'}'")?;
        Ok(Expr::Object {
            props,
            trailing_comma,
        })
    }

    fn parse_obj_lit_key(&mut self, depth: u32) -> Result<(PropKey, Option<String>), SyntaxError> {
        let (key, name) = self.parse_prop_key(depth)?;
        // Spec: ECMA-262 §14.3.1 static semantics — PrivateBoundNames of an
        // object-literal property definition must be empty: private element
        // names only exist within class bodies, so any `#name` key here is an
        // early syntax error.
        if matches!(key, PropKey::Private(_)) {
            return Err(self.err("private names are not valid property names in object literals"));
        }
        Ok((key, name))
    }

    fn parse_obj_prop(&mut self, depth: u32) -> Result<ObjProp, SyntaxError> {
        // First token of the property definition: `async`, `*`, `get`, `set`,
        // or the key itself. A method's [[SourceText]] starts here.
        let start = self.cur.offset;
        if let Some(method) = self.parse_obj_modified_method(depth, start)? {
            return Ok(method);
        }
        let head = self.obj_prop_head(start);
        let (key, method_name) = self.parse_obj_lit_key(depth)?;
        if self.bump_if(Tok::Colon)? {
            let value = self.parse_assign(depth + 1, true)?;
            return Ok(ObjProp::Value {
                key,
                value,
                shorthand: false,
            });
        }
        self.finish_obj_prop(depth, head, key, method_name)
    }

    /// The `async` and `*` method forms, or `None` when the property is
    /// spelled without a modifier.
    #[inline(never)]
    fn parse_obj_modified_method(
        &mut self,
        depth: u32,
        start: usize,
    ) -> Result<Option<ObjProp>, SyntaxError> {
        if self.cur_is_exact("async") {
            let mark = self.mark();
            self.advance()?;
            if !self.cur.newline_before
                && !matches!(
                    self.cur.kind,
                    Tok::Colon | Tok::Comma | Tok::RBrace | Tok::LParen | Tok::Eq
                )
            {
                // `async *name()` — an async generator method reads the star
                // before its key, exactly as the class-element grammar does.
                if self.cur.kind == Tok::Star {
                    self.advance()?;
                    let (gen_key, gen_name) = self.parse_obj_lit_key(depth)?;
                    if self.cur.kind == Tok::LParen {
                        let func =
                            self.parse_method_body(depth + 1, gen_name, true, true, start)?;
                        return Ok(Some(ObjProp::Method {
                            key: gen_key,
                            func,
                            kind: MethodKind::Method,
                        }));
                    }
                    return Err(self.err("async generator method must be a method"));
                }
                let (async_key, async_name) = self.parse_obj_lit_key(depth)?;
                if self.cur.kind == Tok::LParen {
                    let func = self.parse_method_body(depth + 1, async_name, true, false, start)?;
                    return Ok(Some(ObjProp::Method {
                        key: async_key,
                        func,
                        kind: MethodKind::Method,
                    }));
                }
            }
            self.rewind(mark);
        }
        if self.cur.kind == Tok::Star {
            self.advance()?;
            let (gen_key, gen_name) = self.parse_obj_lit_key(depth)?;
            if self.cur.kind == Tok::LParen {
                let func = self.parse_method_body(depth + 1, gen_name, false, true, start)?;
                return Ok(Some(ObjProp::Method {
                    key: gen_key,
                    func,
                    kind: MethodKind::Method,
                }));
            }
            return Err(self.err("generator method must be a method"));
        }
        Ok(None)
    }

    /// What the key token allows after it, read before the key is consumed.
    fn obj_prop_head(&self, start: usize) -> PropHead {
        // An escaped-keyword key can never be shorthand: shorthand properties
        // are identifier references, where escaped reserved words are invalid
        // (ECMA-262 §12.1.1). Flag it so the shorthand fallback rejects.
        let escaped_key = matches!(self.cur.kind, Tok::EscapedKw(_));
        // A hard-reserved keyword is never an IdentifierReference, in either
        // mode — it can still key a property (`{ default: 1 }`) but never
        // stand as shorthand (`{ default }`).
        let hard_reserved_key =
            matches!(self.cur.kind, Tok::Kw(kw) if sloppy_keyword_name(kw).is_none());
        // `get`/`set` are contextual terminals: capture whether the key token
        // is spelled exactly before parse_prop_key consumes it — an escaped
        // spelling makes the accessor shape a syntax error (ECMA-262 §5.1.5).
        let getset_exact = (self.cur_is("get") && self.cur_is_exact("get"))
            || (self.cur_is("set") && self.cur_is_exact("set"));
        PropHead {
            start,
            escaped_key,
            hard_reserved_key,
            getset_exact,
        }
    }

    /// Every property that does not continue with `:`.
    #[inline(never)]
    fn finish_obj_prop(
        &mut self,
        depth: u32,
        head: PropHead,
        key: PropKey,
        method_name: Option<String>,
    ) -> Result<ObjProp, SyntaxError> {
        let PropHead {
            start,
            escaped_key,
            hard_reserved_key,
            getset_exact,
        } = head;
        if self.cur.kind == Tok::LParen {
            let func = self.parse_method_body(depth + 1, method_name, false, false, start)?;
            return Ok(ObjProp::Method {
                key,
                func,
                kind: MethodKind::Method,
            });
        }
        if let PropKey::Ident(name) = &key {
            if (name == "get" || name == "set")
                && getset_exact
                && self.cur.kind != Tok::Colon
                && self.cur.kind != Tok::Comma
                && self.cur.kind != Tok::RBrace
            {
                let kind = if name == "get" {
                    MethodKind::Getter
                } else {
                    MethodKind::Setter
                };
                let (real_key, method_name) = self.parse_obj_lit_key(depth)?;
                let func = self.parse_method_body(depth + 1, method_name, false, false, start)?;
                // ECMA-262 §14.3.8/§14.3.9 early errors: getters take no
                // formal parameters (even defaulted) and setters exactly one.
                if kind == MethodKind::Getter && !func.params.is_empty() {
                    return Err(self.err("getter must not have any formal parameters"));
                }
                if kind == MethodKind::Setter && func.params.len() != 1 {
                    return Err(self.err("setter must have exactly one formal parameter"));
                }
                return Ok(ObjProp::Method {
                    key: real_key,
                    func,
                    kind,
                });
            }
        }
        if let PropKey::Ident(name) = key {
            if escaped_key {
                return Err(self.err("escaped reserved word is not a valid shorthand property"));
            }
            if hard_reserved_key {
                return Err(self.err(format!("'{name}' is not a valid shorthand property")));
            }
            // Shorthand properties are identifier references — the same
            // await/yield reservations apply as in expression position
            // (ECMA-262 §12.1.1, §15.7.14).
            if (self.in_module || self.in_async || self.in_static_block) && name == "await" {
                return Err(self.err("'await' is not a valid shorthand property here"));
            }
            if self.in_generator && name == "yield" {
                return Err(self.err("'yield' is not a valid shorthand property in a generator"));
            }
            // Cover grammar (ECMA-262 §13.15.5): `{a = init}` is not valid in
            // an object literal but IS the destructuring shorthand with a
            // default. Parse it as an assignment-shaped value; the compiler
            // rejects it in genuine literal positions and splits it when the
            // object is reinterpreted as an assignment pattern.
            if self.cur.kind == Tok::Eq {
                self.advance()?;
                let right = self.parse_assign(depth + 1, true)?;
                return Ok(ObjProp::Value {
                    key: PropKey::Ident(name.clone()),
                    value: Expr::Assign {
                        left: Box::new(Expr::Ident(name.clone())),
                        op: AssignOp::Assign,
                        right: Box::new(right),
                    },
                    shorthand: true,
                });
            }
            return Ok(ObjProp::Value {
                key: PropKey::Ident(name.clone()),
                value: Expr::Ident(name),
                shorthand: true,
            });
        }
        Err(self.err("expected ':' after property name"))
    }

    fn parse_prop_key(&mut self, depth: u32) -> Result<(PropKey, Option<String>), SyntaxError> {
        if self.bump_if(Tok::LBrack)? {
            let expr = self.parse_expression(depth + 1, true)?;
            self.expect(Tok::RBrack, "']'")?;
            return Ok((PropKey::Computed(expr), None));
        }
        match self.cur.kind.clone() {
            Tok::Ident(name) => {
                self.advance()?;
                Ok((PropKey::Ident(name.clone()), Some(name)))
            }
            Tok::String {
                value,
                legacy_octal_escape: _,
                units: _,
                escaped: _,
            } => {
                self.advance()?;
                Ok((PropKey::String(value), None))
            }
            Tok::Number { value, legacy: _ } => {
                self.advance()?;
                Ok((PropKey::Number(value), None))
            }
            Tok::BigInt(text) => {
                // Spec: ECMA-262 §12.9.4 — a BigInt literal is a valid
                // LiteralPropertyName; its key is the decimal string value.
                // Radix-prefixed forms canonicalize through the digit text;
                // decimal digits are already canonical (leading zeros are
                // impossible in a well-formed BigIntLiteral).
                self.advance()?;
                let key = bigint_key_text(&text);
                Ok((PropKey::String(key), None))
            }
            Tok::Kw(kw) => {
                let Some(name) = keyword_token_name(kw) else {
                    return Err(self.err("expected property name"));
                };
                self.advance()?;
                Ok((PropKey::Ident(name.to_owned()), Some(name.to_owned())))
            }
            Tok::EscapedKw(name) => {
                let name = name.clone();
                self.advance()?;
                Ok((PropKey::Ident(name.clone()), Some(name)))
            }
            Tok::PrivateIdent(name) => {
                let name = name.clone();
                // Spec: ECMA-262 §15.7.1 — `#constructor` is never a valid
                // private element name.
                if name == "constructor" {
                    return Err(self.err("#constructor is not a valid private name"));
                }
                self.advance()?;
                // Private methods take the `#`-prefixed spelling as their
                // function name (ECMA-262 §9.2.11 SetFunctionName — the key
                // of a private element is the Private Name itself).
                Ok((PropKey::Private(name.clone()), Some(format!("#{name}"))))
            }
            _ => Err(self.err("expected property name")),
        }
    }

    fn parse_template(
        &mut self,
        depth: u32,
        first: Option<String>,
        first_raw: String,
        tail: bool,
    ) -> Result<Expr, SyntaxError> {
        let parts = self.parse_template_parts(depth, first, first_raw, tail)?;
        // Untagged templates cannot contain an invalid escape. Tagged
        // templates keep the cooked value as `undefined` (ECMA-262 §12.9.6).
        if parts
            .iter()
            .any(|part| matches!(part, TemplatePart::Text { cooked: None, .. }))
        {
            return Err(self.err("invalid escape in template literal"));
        }
        Ok(Expr::Template(parts))
    }

    fn parse_template_parts(
        &mut self,
        depth: u32,
        first: Option<String>,
        first_raw: String,
        mut tail: bool,
    ) -> Result<Vec<TemplatePart>, SyntaxError> {
        // `cur` is still the chunk that produced `first`.
        self.advance()?;
        let mut parts = vec![TemplatePart::Text {
            cooked: first,
            raw: first_raw,
        }];
        while !tail {
            let expr = self.parse_expression(depth + 1, true)?;
            if self.cur.kind != Tok::RBrace {
                return Err(self.err("expected '}' in template"));
            }
            self.lex.resume_template();
            self.cur = self.lex.read(false)?;
            let Tok::Template {
                cooked,
                raw,
                tail: next_tail,
            } = self.cur.kind.clone()
            else {
                return Err(self.err("expected template continuation"));
            };
            self.advance()?;
            parts.push(TemplatePart::Expr(expr));
            parts.push(TemplatePart::Text { cooked, raw });
            tail = next_tail;
        }
        Ok(parts)
    }

    fn parse_function(
        &mut self,
        depth: u32,
        expression: bool,
        strict_inherit: bool,
        method: bool,
        is_async: bool,
        is_generator: bool,
        start: usize,
    ) -> Result<Func, SyntaxError> {
        let outer_async = self.in_async;
        // The static-block await reservation does not cross the function
        // boundary — parameters included, since they belong to the
        // function's own scope (ECMA-262 §15.7.14 early errors are
        // non-recursive into function bodies). A function *declaration's*
        // own name still binds in the enclosing scope though, so the flag
        // only clears after it has been read.
        let outer_static_fn = self.in_static_block;
        let name = if method {
            None
        } else if expression {
            if self.ident_text().is_some() && self.cur.kind != Tok::LParen {
                // Spec: ECMA-262 §14.1/§14.4/§14.7 — a function expression's
                // binding identifier takes the [Yield]/[Await] parameters of
                // the expression's own production, never the enclosing
                // context's: BindingIdentifier[~Yield, ~Await] for plain
                // expressions but [+Yield] for generator expressions and
                // [+Await] for async ones, since the name binds inside the
                // expression's own scope.
                let outer_gen_name = self.in_generator;
                let outer_async_name = self.in_async;
                let outer_static_name = self.in_static_block;
                self.in_generator = is_generator;
                self.in_async = is_async;
                self.in_static_block = false;
                let taken = self.take_name(strict_inherit, false);
                self.in_generator = outer_gen_name;
                self.in_async = outer_async_name;
                self.in_static_block = outer_static_name;
                Some(taken?)
            } else {
                None
            }
        } else {
            Some(self.take_name(strict_inherit, false)?)
        };
        self.in_static_block = false;
        self.in_async = false;
        let outer_module_top = self.module_top;
        self.module_top = false;
        let outer_generator_params = self.in_generator;
        self.in_generator = false;
        let outer_labels = std::mem::take(&mut self.active_labels);
        // The current token is still the `(`, so everything the parameters
        // and the body hold is read after this point.
        let mentions_before = self.arguments_mentions;
        self.expect(Tok::LParen, "'('")?;
        let params_result = self.parse_params(depth + 1);
        self.in_generator = outer_generator_params;
        let (params, rest) = params_result?;
        if is_async && async_params_are_invalid(&params, rest.as_deref()) {
            self.in_async = outer_async;
            self.module_top = outer_module_top;
            return Err(self.err("'await' is not valid in async function parameters"));
        }
        if is_generator && generator_params_are_invalid(&params, rest.as_deref()) {
            self.in_async = outer_async;
            self.module_top = outer_module_top;
            return Err(self.err("'yield' is not valid in generator function parameters"));
        }
        self.expect(Tok::RParen, "')'")?;
        self.expect(Tok::LBrace, "'{'")?;
        // A function *expression* or method is a value, so `/` after its
        // closing brace divides; a declaration ends at statement position,
        // where `/` opens a RegularExpressionLiteral (ECMA-262 §12.9.5).
        if let Some(top) = self.brace_stack.last_mut() {
            *top = expression || method;
        }
        self.in_async = is_async;
        let outer_generator = self.in_generator;
        self.in_generator = is_generator;
        // Spec: ECMA-262 §15.2 — FunctionBody is a fresh StatementList.
        let saved_no_decl = self.no_lexical_decl;
        let saved_no_fn = self.no_fn_decl;
        self.no_lexical_decl = false;
        self.no_fn_decl = false;
        let body_result = self.parse_stmt_list(depth + 1, false);
        self.no_lexical_decl = saved_no_decl;
        self.no_fn_decl = saved_no_fn;
        self.in_async = outer_async;
        self.module_top = outer_module_top;
        self.in_generator = outer_generator;
        self.in_static_block = outer_static_fn;
        self.active_labels = outer_labels;
        let mut body = body_result?;
        self.expect(Tok::RBrace, "'}'")?;
        // `last_end` is now the offset just past the closing brace, so the
        // slice covers the whole production without trailing trivia.
        let source = self.source_slice(start, self.last_end);
        let directive = has_use_strict(&body);
        if directive && params_are_non_simple(&params, rest.as_deref()) {
            return Err(self
                .err("strict directive is not allowed in a function with non-simple parameters"));
        }
        let strict = strict_inherit || directive;
        if strict {
            // Strictness is lexical: every nested function inherits it, and
            // the inherited flag must be ON the nested nodes before the
            // enforcement walk reads it — otherwise an inner sloppy-looking
            // body escapes every strict early error (ECMA-262 §10.2.1 —
            // strict mode code includes all code nested inside it).
            propagate_strict(&mut body);
            enforce_strict_list(&body)?;
            // ECMA-262 §14.1.2 static semantics: a strict function may not
            // be named nor bind a parameter named `eval` or `arguments` —
            // along with the strict-reserved names already enforced for
            // every other binding position.
            if let Some(name) = &name {
                reject_strict_binding_name(name)?;
            }
            for param in &params {
                enforce_strict_binding(&param.binding)?;
            }
            if let Some(rest) = rest.as_deref() {
                enforce_strict_binding(rest)?;
            }
            reject_duplicate_or_strict_params(&params, rest.as_deref())?;
        } else if method || params_are_non_simple(&params, rest.as_deref()) {
            // ECMA-262 §14.3.1: method definitions use UniqueFormalParameters,
            // so duplicate formals are early errors even in sloppy mode —
            // unlike plain function declarations and expressions.
            reject_duplicate_or_strict_params(&params, rest.as_deref())?;
        }
        reject_formals_body_duplicates(&params, rest.as_deref(), &body)?;
        Ok(Func {
            name,
            params,
            rest,
            body,
            expression: None,
            arrow: false,
            is_async,
            is_generator,
            strict,
            mentions_arguments: self.arguments_mentions != mentions_before,
            source,
        })
    }

    fn parse_method_body(
        &mut self,
        depth: u32,
        name: Option<String>,
        is_async: bool,
        is_generator: bool,
        start: usize,
    ) -> Result<Func, SyntaxError> {
        let mut func =
            self.parse_function(depth, true, false, true, is_async, is_generator, start)?;
        func.name = name;
        // Object-literal methods inherit the surrounding strictness like any
        // function — only class bodies impose strict mode, and that arrives
        // through propagate_strict_class rather than here.
        Ok(func)
    }

    fn parse_params(
        &mut self,
        depth: u32,
    ) -> Result<(Vec<BindingElement>, Option<Box<Binding>>), SyntaxError> {
        let mut params = Vec::new();
        let mut rest = None;
        if self.cur.kind == Tok::RParen {
            return Ok((params, rest));
        }
        loop {
            if self.cur.kind == Tok::Spread {
                self.advance()?;
                rest = Some(Box::new(self.parse_binding(depth + 1, true)?));
                if self.cur.kind == Tok::Comma {
                    return Err(self.err("rest parameter must not be followed by a comma"));
                }
                break;
            }
            let binding = self.parse_binding(depth + 1, true)?;
            let default = if self.bump_if(Tok::Eq)? {
                Some(self.parse_assign(depth + 1, true)?)
            } else {
                None
            };
            params.push(BindingElement { binding, default });
            if !self.bump_if(Tok::Comma)? {
                break;
            }
            if self.cur.kind == Tok::RParen {
                break;
            }
        }
        Ok((params, rest))
    }

    fn parse_binding(&mut self, depth: u32, lexical: bool) -> Result<Binding, SyntaxError> {
        self.depth(depth)?;
        if self.bump_if(Tok::LBrack)? {
            let mut elements = Vec::new();
            let mut rest = None;
            loop {
                if self.bump_if(Tok::RBrack)? {
                    break;
                }
                if self.bump_if(Tok::Comma)? {
                    elements.push(None);
                    continue;
                }
                if self.cur.kind == Tok::Spread {
                    self.advance()?;
                    rest = Some(Box::new(self.parse_binding(depth + 1, lexical)?));
                    // Spec: ECMA-262 §14.3.3 — a BindingRestElement is always
                    // final in the pattern; even a bare trailing comma after
                    // it is a syntax error (unlike array literals, where the
                    // spread element may carry one).
                    self.expect(Tok::RBrack, "']'")?;
                    break;
                }
                let binding = self.parse_binding(depth + 1, lexical)?;
                let default = if self.bump_if(Tok::Eq)? {
                    Some(self.parse_assign(depth + 1, true)?)
                } else {
                    None
                };
                elements.push(Some(BindingElement { binding, default }));
                if self.bump_if(Tok::Comma)? {
                    continue;
                }
                self.expect(Tok::RBrack, "']'")?;
                break;
            }
            return Ok(Binding::Array { elements, rest });
        }
        if self.bump_if(Tok::LBrace)? {
            let mut props = Vec::new();
            let mut rest = None;
            if !self.bump_if(Tok::RBrace)? {
                loop {
                    if self.cur.kind == Tok::Spread {
                        self.advance()?;
                        rest = Some(Box::new(self.parse_binding(depth + 1, lexical)?));
                        // The rest element is final in the pattern — even a
                        // bare trailing comma after it is a syntax error,
                        // matching the array-side rule (ECMA-262 §14.3.3).
                        // It consumes the closing brace itself, so the pattern
                        // completes here rather than at the loop's tail.
                        self.expect(Tok::RBrace, "'}'")?;
                        return Ok(Binding::Object { props, rest });
                    }
                    let (key, shorthand) = if self.cur.kind == Tok::LBrack
                        || matches!(
                            self.cur.kind,
                            Tok::String { .. } | Tok::Number { .. } | Tok::BigInt(_)
                        ) {
                        let (key, _) = self.parse_prop_key(depth)?;
                        self.expect(Tok::Colon, "':'")?;
                        (key, None)
                    } else {
                        // ECMA-262 §14.3.3 — the KEY half of a pattern
                        // property is a PropertyName, where reserved words
                        // are fine (`{ default: d }`); only the shorthand
                        // form doubles as a binding identifier and must
                        // satisfy the binding-name rules (`{ default }` is
                        // a syntax error).
                        let key_text = match &self.cur.kind {
                            Tok::Ident(name) => Some(name.clone()),
                            Tok::Kw(kw) => keyword_token_name(*kw).map(str::to_owned),
                            Tok::EscapedKw(name) => Some(name.clone()),
                            _ => None,
                        };
                        let Some(name) = key_text else {
                            return Err(self.err("expected identifier"));
                        };
                        // An escape-written reserved word is never a valid
                        // binding, even escape-spelled (ECMA-262 §12.1.1);
                        // the soft future-reserved names stay valid in
                        // sloppy mode exactly as ident_text treats them.
                        let hard_reserved = matches!(self.cur.kind, Tok::Kw(kw) if sloppy_keyword_name(kw).is_none())
                            || matches!(&self.cur.kind, Tok::EscapedKw(name)
                                if !matches!(name.as_str(), "let" | "yield" | "static"
                                    | "implements" | "interface" | "package" | "private"
                                    | "protected" | "public"));
                        self.advance()?;
                        if self.bump_if(Tok::Colon)? {
                            (PropKey::Ident(name), None)
                        } else {
                            if hard_reserved {
                                return Err(self.err(format!("'{name}' is reserved")));
                            }
                            if lexical && name == "let" {
                                return Err(self.err("'let' is not a valid lexical binding name"));
                            }
                            if (self.in_module || self.in_async || self.in_static_block)
                                && name == "await"
                            {
                                return Err(self.err(
                                    "'await' is not a valid binding name in an async function",
                                ));
                            }
                            if self.in_generator && name == "yield" {
                                return Err(
                                    self.err("'yield' is not a valid binding name in a generator")
                                );
                            }
                            (PropKey::Ident(name.clone()), Some(name))
                        }
                    };
                    let binding = if let Some(name) = shorthand {
                        Binding::Ident(name)
                    } else {
                        self.parse_binding(depth + 1, lexical)?
                    };
                    let default = if self.bump_if(Tok::Eq)? {
                        Some(self.parse_assign(depth + 1, true)?)
                    } else {
                        None
                    };
                    props.push(BindingProp {
                        key,
                        binding,
                        default,
                    });
                    if self.bump_if(Tok::Comma)? {
                        if self.cur.kind == Tok::RBrace {
                            break;
                        }
                        continue;
                    }
                    break;
                }
                self.expect(Tok::RBrace, "'}'")?;
            }
            return Ok(Binding::Object { props, rest });
        }
        Ok(Binding::Ident(self.take_name(false, lexical)?))
    }

    /// AssignmentTargetType of a LeftHandSideExpression (ECMA-262 §13.15.1)
    /// as the AssignmentPattern cover grammar reinterprets it: array and
    /// object literals are validated as patterns, parenthesized forms only
    /// keep a simple reference, everything else must be a simple target.
    fn check_assign_target(&self, expr: &Expr) -> Result<(), SyntaxError> {
        match expr {
            Expr::Ident(_) => Ok(()),
            Expr::Member {
                optional: false, ..
            } => Ok(()),
            // ECMA-262 §13.15.5.2: a parenthesized expression is only ever a
            // simple target when it wraps one; parenthesized patterns are
            // early errors (`([a]) = b`).
            // `(f()) = 1` stays a runtime ReferenceError in sloppy code.
            // `(f()) += 1` does not: compound targets go through
            // `check_simple_target`, which rejects calls.
            Expr::Paren(inner) => self.check_eq_paren(inner),
            // Calls are simple targets in sloppy code; the runtime raises
            // for them, and strict handling is unchanged from the compiler.
            Expr::Call { .. } => Ok(()),
            Expr::Array {
                elements,
                trailing_comma,
            } => {
                for (index, element) in elements.iter().enumerate() {
                    let Some(element) = element else {
                        continue;
                    };
                    if let Expr::Spread(inner) = element {
                        if index + 1 != elements.len() || *trailing_comma {
                            return Err(self.err("rest element must be the final element"));
                        }
                        if matches!(
                            **inner,
                            Expr::Assign {
                                op: AssignOp::Assign,
                                ..
                            }
                        ) {
                            return Err(self.err("rest element cannot have an initializer"));
                        }
                        self.check_assign_target(inner)?;
                    } else {
                        self.check_assignment_element(element)?;
                    }
                }
                Ok(())
            }
            Expr::Object {
                props,
                trailing_comma,
            } => {
                for (index, prop) in props.iter().enumerate() {
                    match prop {
                        ObjProp::Spread(inner) => {
                            if index + 1 != props.len() || *trailing_comma {
                                return Err(self.err("rest property must be the final property"));
                            }
                            if matches!(inner, Expr::Assign { .. }) {
                                return Err(self.err("rest property cannot have an initializer"));
                            }
                            self.check_assign_target(inner)?;
                        }
                        ObjProp::Value { value, .. } => self.check_assignment_element(value)?,
                        ObjProp::Method { .. } => {
                            return Err(self.err("method is not a valid assignment target"));
                        }
                    }
                }
                Ok(())
            }
            _ => Err(self.err("invalid assignment target")),
        }
    }

    /// Logical assignment targets must be simple. A call is ~web-compat~, not
    /// simple, including through parentheses (`(f()) &&= 1`).
    fn check_logical_target(&self, expr: &Expr) -> Result<(), SyntaxError> {
        match expr {
            Expr::Ident(_) => Ok(()),
            Expr::Member {
                optional: false, ..
            } => Ok(()),
            Expr::Paren(inner) => self.check_logical_target(inner),
            _ => Err(self.err("invalid assignment target")),
        }
    }

    /// IsValidSimpleAssignmentTarget for non-`=` operators: no patterns are
    /// ever allowed, but a parenthesized reference survives (§13.15.1).
    fn check_simple_target(&self, expr: &Expr) -> Result<(), SyntaxError> {
        match expr {
            Expr::Ident(_) => Ok(()),
            Expr::Member {
                optional: false, ..
            } => Ok(()),
            Expr::Paren(inner) => self.check_simple_target(inner),
            // Sloppy call targets are a runtime ReferenceError (Annex B web
            // compat). Strict mode rejects them when the strict pass runs
            // and again in the compiler.
            Expr::Call { .. } => Ok(()),
            _ => Err(self.err("invalid assignment target")),
        }
    }

    fn check_eq_paren(&self, expr: &Expr) -> Result<(), SyntaxError> {
        match expr {
            Expr::Paren(inner) => self.check_eq_paren(inner),
            Expr::Call { .. } => Ok(()),
            other => self.check_simple_target(other),
        }
    }

    /// A single AssignmentElement: optional initializer around a target.
    fn check_assignment_element(&self, expr: &Expr) -> Result<(), SyntaxError> {
        if let Expr::Assign {
            op: AssignOp::Assign,
            left,
            ..
        } = expr
        {
            return self.check_assign_target(left);
        }
        self.check_assign_target(expr)
    }

    fn cover_binding(&mut self, expr: Expr) -> Result<Binding, SyntaxError> {
        match expr {
            Expr::Ident(name) => Ok(Binding::Ident(name)),
            Expr::Assign {
                op: AssignOp::Assign,
                left,
                right,
            } => {
                let binding = self.cover_binding(*left)?;
                // Default lives on BindingElement, so encode it as a single-element trick:
                // caller lift_defaults unwraps Assign. Here we only handle patterns.
                let _ = right;
                Ok(binding)
            }
            Expr::Array {
                elements: items,
                trailing_comma,
            } => {
                let mut elements = Vec::new();
                let mut rest = None;
                for item in items {
                    let Some(item) = item else {
                        elements.push(None);
                        continue;
                    };
                    if let Expr::Spread(inner) = item {
                        // ECMA-262 §14.3.3: the rest element is final and
                        // carries no initializer — both shapes parse as
                        // ordinary expressions under the cover grammar, so
                        // the reinterpretation rejects them here.
                        if rest.is_some() {
                            return Err(self.err("multiple rest elements in a binding pattern"));
                        }
                        if matches!(
                            *inner,
                            Expr::Assign {
                                op: AssignOp::Assign,
                                ..
                            }
                        ) {
                            return Err(self.err("rest element cannot have an initializer"));
                        }
                        rest = Some(Box::new(self.cover_binding(*inner)?));
                    } else {
                        if rest.is_some() {
                            return Err(self.err("rest element must be the final element"));
                        }
                        elements.push(Some(self.cover_element(item)?));
                    }
                }
                if rest.is_some() && trailing_comma {
                    // `[...x,]` parses as an array literal with a trailing
                    // comma, but AssignmentRestElement must be final
                    // (ECMA-262 §13.15.5.2).
                    return Err(self.err("rest element must be the final element"));
                }
                Ok(Binding::Array { elements, rest })
            }
            Expr::Object {
                props,
                trailing_comma,
            } => {
                let mut out = Vec::new();
                let mut rest = None;
                for prop in props {
                    match prop {
                        ObjProp::Spread(expr) => {
                            if rest.is_some() {
                                return Err(self.err("multiple rest elements in a binding pattern"));
                            }
                            if matches!(
                                expr,
                                Expr::Assign {
                                    op: AssignOp::Assign,
                                    ..
                                }
                            ) {
                                return Err(self.err("rest element cannot have an initializer"));
                            }
                            rest = Some(Box::new(self.cover_binding(expr)?));
                        }
                        ObjProp::Value { key, value, .. } => {
                            let element = self.cover_element(value)?;
                            out.push(BindingProp {
                                key,
                                binding: element.binding,
                                default: element.default,
                            });
                        }
                        ObjProp::Method { .. } => {
                            return Err(self.err("method is not a binding pattern"));
                        }
                    }
                }
                if rest.is_some() && trailing_comma {
                    // `{...x,}` is an object literal, not an
                    // ObjectAssignmentPattern (ECMA-262 §13.15.5.2).
                    return Err(self.err("rest element must be the final property"));
                }
                Ok(Binding::Object { props: out, rest })
            }
            Expr::Paren(inner) => self.cover_binding(*inner),
            _ => Err(self.err("invalid binding pattern")),
        }
    }

    fn cover_element(&mut self, expr: Expr) -> Result<BindingElement, SyntaxError> {
        if let Expr::Assign {
            op: AssignOp::Assign,
            left,
            right,
        } = expr
        {
            return Ok(BindingElement {
                binding: self.cover_binding(*left)?,
                default: Some(*right),
            });
        }
        Ok(BindingElement {
            binding: self.cover_binding(expr)?,
            default: None,
        })
    }

    /// `DecoratorList` (proposal-decorators): every `@`-prefixed decorator
    /// expression in source order. The grammar restricts each decorator to a
    /// member-access chain rooted at an identifier reference or a
    /// parenthesized expression, optionally ending in one call:
    ///
    /// `Decorator : @ DecoratorMemberExpression | @ DecoratorParenthesizedExpression | @ DecoratorCallExpression`
    fn parse_decorators(&mut self, depth: u32) -> Result<Vec<Expr>, SyntaxError> {
        let mut decorators = Vec::new();
        while self.cur.kind == Tok::At {
            self.advance()?;
            let mut expr = if self.bump_if(Tok::LParen)? {
                let inner = self.parse_expression(depth + 1, true)?;
                self.expect(Tok::RParen, "')'")?;
                Expr::Paren(Box::new(inner))
            } else {
                Expr::Ident(self.take_name(false, false)?)
            };
            while self.bump_if(Tok::Dot)? {
                let property = self.property_name()?;
                expr = Expr::Member {
                    object: Box::new(expr),
                    property: Box::new(property),
                    computed: false,
                    optional: false,
                };
            }
            if self.cur.kind == Tok::LParen {
                let arguments = self.parse_args(depth + 1)?;
                expr = Expr::Call {
                    callee: Box::new(expr),
                    arguments,
                    optional: false,
                };
            }
            decorators.push(expr);
        }
        Ok(decorators)
    }

    fn parse_class(
        &mut self,
        depth: u32,
        expression: bool,
        decorators: Vec<Expr>,
        start: usize,
    ) -> Result<Class, SyntaxError> {
        let name = if expression {
            if self.ident_text().is_some()
                && !self.at_kw(Kw::Extends)
                && self.cur.kind != Tok::LBrace
            {
                Some(self.take_name(true, true)?)
            } else {
                None
            }
        } else {
            Some(self.take_name(true, true)?)
        };
        let super_class = if self.eat_kw(Kw::Extends)? {
            let heritage = self.parse_lhs(depth + 1)?;
            // Heritage grammar is a LeftHandSideExpression, which never
            // derives an arrow — the parenthesized-erase forms stay valid
            // because Paren nodes preserve the covering (ECMA-262 §15.7.1 —
            // `extends () => {}` does not parse, `extends (x => x)` does not
            // either since the parens only group expressions, and arrow is
            // not an expression the LHS grammar produces at all).
            if matches!(heritage, Expr::Arrow(_)) {
                return Err(self.err("class heritage must be a left-hand-side expression"));
            }
            Some(Box::new(heritage))
        } else {
            None
        };
        self.expect(Tok::LBrace, "'{'")?;
        // As with function bodies, a class *expression* is a value while a
        // class declaration leaves the parser at statement position.
        if let Some(top) = self.brace_stack.last_mut() {
            *top = expression;
        }
        let mut elements = Vec::new();
        let mut seen_constructor = false;
        while self.cur.kind != Tok::RBrace && self.cur.kind != Tok::Eof {
            // ClassElement : DecoratorList? MethodDefinition | DecoratorList? FieldDefinition ;
            // A decorator list always precedes an element: bare `;` between
            // decorated elements is an error, and the static-block
            // production has no decorators at all (proposal-decorators).
            let element_decorators = self.parse_decorators(depth + 1)?;
            if self.bump_if(Tok::Semi)? {
                if !element_decorators.is_empty() {
                    return Err(self.err("decorator must be followed by a class element"));
                }
                continue;
            }
            let is_static = if self.at_kw(Kw::Static) {
                let mark = self.mark();
                self.advance()?;
                // `=` joins the terminator set: a bare field literally
                // named `static` initializes like any other property key
                // (ECMA-262 §15.7 — the static modifier only applies ahead
                // of a method or block, never a field declarator).
                if self.cur.kind == Tok::LParen
                    || self.cur.kind == Tok::Eq
                    || self.cur.kind == Tok::Semi
                    || self.cur.kind == Tok::RBrace
                {
                    self.rewind(mark);
                    false
                } else if self.cur.kind == Tok::LBrace {
                    if !element_decorators.is_empty() {
                        return Err(self.err("a static block cannot be decorated"));
                    }
                    // Class static initialization block (ECMA-262 §15.7.14):
                    // a statement list evaluated once at class definition
                    // time with `this` bound to the constructor.
                    self.advance()?;
                    // The block body parses with fresh yield/await grammar
                    // parameters: neither enclosing async nor generator
                    // context reaches inside, but `await` stays reserved as
                    // an identifier through the early-error rules.
                    let outer_async = self.in_async;
                    let outer_generator = self.in_generator;
                    let outer_static = self.in_static_block;
                    let saved_no_decl = self.no_lexical_decl;
                    let saved_no_fn = self.no_fn_decl;
                    self.in_async = false;
                    self.in_generator = false;
                    self.in_static_block = true;
                    self.no_lexical_decl = false;
                    self.no_fn_decl = false;
                    // Static-block function declarations are block-level
                    // bindings, so the statement loop needs the same
                    // Annex-B-position lookahead bare blocks use — the
                    // generic statement-list path deliberately leaves it off
                    // because function-body and script top-level functions
                    // are var-scoped instead (ECMA-262 §15.7.14, §14.2).
                    let body_result = (|this: &mut Self| {
                        let mut stmts = Vec::new();
                        while this.cur.kind != Tok::RBrace && this.cur.kind != Tok::Eof {
                            let annex = this.at_function_decl()?;
                            stmts.push(this.parse_stmt(depth + 1, annex)?);
                        }
                        Ok(stmts)
                    })(self);
                    self.no_lexical_decl = saved_no_decl;
                    self.no_fn_decl = saved_no_fn;
                    self.in_async = outer_async;
                    self.in_generator = outer_generator;
                    self.in_static_block = outer_static;
                    let body: Vec<Stmt> = body_result?;
                    self.expect(Tok::RBrace, "'}'")?;
                    elements.push(ClassElement::StaticBlock { body });
                    continue;
                } else {
                    true
                }
            } else {
                false
            };
            // First token of the `MethodDefinition` production: the `static`
            // modifier is a `ClassElement` prefix, not part of the method's
            // [[SourceText]], while `*`, `async`, `get`, and `set` are.
            let method_start = self.cur.offset;
            let method_generator = if self.cur.kind == Tok::Star {
                self.advance()?;
                true
            } else {
                false
            };
            // `accessor` is a field prefix only with no line terminator before
            // the name. `accessor\n x` is a field named `accessor`
            // (proposal-decorators FieldDefinition). An escaped spelling is
            // an ordinary identifier, same as `get`/`set`.
            let auto = if !method_generator && self.cur_is_exact("accessor") {
                let mark = self.mark();
                self.advance()?;
                let starts_name = !self.cur.newline_before
                    && !matches!(
                        self.cur.kind,
                        Tok::LParen | Tok::Eq | Tok::Semi | Tok::RBrace | Tok::Star | Tok::Comma
                    );
                if starts_name {
                    true
                } else {
                    self.rewind(mark);
                    false
                }
            } else {
                false
            };
            let (key, name_hint, kind, method_async, async_generator) =
                self.parse_class_key(depth, is_static)?;
            let method_generator = method_generator || async_generator;
            // ECMA-262 §15.7.1: static elements literally named `prototype`
            // are an early error; computed spellings fail at evaluation when
            // the define conflicts with the constructor property.
            if is_static
                && matches!(
                    &key,
                    PropKey::Ident(text) | PropKey::String(text) if text == "prototype"
                )
            {
                return Err(self.err("static class elements may not be named 'prototype'"));
            }
            // ECMA-262 §15.7: the field/method decision is lexical. Getters
            // and setters are always methods; anything else whose next token
            // is not `(` is a field — the element terminates by semicolon,
            // `}`, or ASI at a newline. `foo\n()` stays a method because
            // MethodDefinition carries no newline restriction before the
            // parameter list, while `foo\n["x"]` is a bare field followed
            // by a computed-key element.
            let is_getset = matches!(kind, MethodKind::Getter | MethodKind::Setter);
            if auto && (is_getset || self.cur.kind == Tok::LParen) {
                return Err(self.err("an accessor field cannot be a method"));
            }
            if !is_getset && self.cur.kind != Tok::LParen {
                // ECMA-262 §15.7.1 early error: a field (instance or static)
                // literally named `constructor` is invalid.
                if matches!(
                    &key,
                    PropKey::Ident(text) | PropKey::String(text) if text == "constructor"
                ) {
                    return Err(self.err("class fields may not be named 'constructor'"));
                }
                let init = if self.bump_if(Tok::Eq)? {
                    Some(self.parse_assign(depth + 1, true)?)
                } else {
                    None
                };
                // Field termination is mandatory (§12.16 ASI rules): an
                // explicit semicolon, the closing brace, or a newline. Two
                // keys on one line — `class C { a b }` — are a syntax error.
                if self.cur.kind != Tok::Semi
                    && self.cur.kind != Tok::RBrace
                    && !self.cur.newline_before
                {
                    return Err(self.err("expected ';' after class field"));
                }
                elements.push(ClassElement::Field {
                    key,
                    init,
                    is_static,
                    decorators: element_decorators,
                    auto,
                });
            } else {
                // Constructor semantics before the body parse: instance
                // elements named `constructor` must be the one plain method
                // of the class — special methods (getters, setters,
                // generators, async forms) are early errors there, and a
                // second plain constructor duplicates the first
                // (ECMA-262 §15.7.1). Static elements named constructor are
                // ordinary methods and never enter this accounting.
                let instance_ctor = !is_static
                    && matches!(
                        &key,
                        PropKey::Ident(text) | PropKey::String(text) if text == "constructor"
                    );
                if instance_ctor {
                    if method_generator {
                        return Err(self.err("a generator constructor is not allowed"));
                    }
                    if matches!(kind, MethodKind::Getter | MethodKind::Setter) {
                        return Err(self.err("an accessor constructor is not allowed"));
                    }
                    if seen_constructor {
                        return Err(self.err("duplicate constructor in class body"));
                    }
                    seen_constructor = true;
                }
                let func = self.parse_method_body(
                    depth + 1,
                    name_hint,
                    method_async,
                    method_generator,
                    method_start,
                )?;
                // ECMA-262 §14.3.8/§14.3.9 early errors: getters take no
                // formal parameters (even defaulted) and setters exactly one.
                if kind == MethodKind::Getter && !func.params.is_empty() {
                    return Err(self.err("getter must not have any formal parameters"));
                }
                if kind == MethodKind::Setter && func.params.len() != 1 {
                    return Err(self.err("setter must have exactly one formal parameter"));
                }
                elements.push(ClassElement::Method {
                    key,
                    func,
                    kind,
                    is_static,
                    decorators: element_decorators,
                });
            }
        }
        self.expect(Tok::RBrace, "'}'")?;
        // The class's own text ends at its closing brace and is the
        // `[[SourceText]]` its constructor exposes (ECMA-262 §20.2.3.5).
        let source = self.source_slice(start, self.last_end);
        // ECMA-262 §15.7: class bodies are strict mode code regardless of
        // the surrounding context — propagate strictness into every element
        // and run the strict early-error pass here rather than relying on
        // the script-level pass, which only fires for strict scripts.
        let mut class = Class {
            name,
            super_class,
            decorators,
            elements,
            source,
        };
        propagate_strict_class(&mut class);
        enforce_class(&class)?;
        Ok(class)
    }

    fn parse_class_key(
        &mut self,
        depth: u32,
        is_static: bool,
    ) -> Result<(PropKey, Option<String>, MethodKind, bool, bool), SyntaxError> {
        if self.cur_is_exact("async") {
            let mark = self.mark();
            self.advance()?;
            if !self.cur.newline_before
                && !matches!(
                    self.cur.kind,
                    Tok::LParen | Tok::Eq | Tok::Semi | Tok::RBrace | Tok::Comma
                )
            {
                // `async *method` — the generator star follows async rather
                // than preceding it (ECMA-262 §15.7.3 AsyncGeneratorMethod).
                let async_generator = self.cur.kind == Tok::Star;
                if async_generator {
                    self.advance()?;
                }
                let (key, name) = self.parse_prop_key(depth)?;
                if self.cur.kind == Tok::LParen {
                    // Only the instance constructor carries the special-method
                    // early error — a static async method named `constructor`
                    // is an ordinary static method, exactly as a plain static
                    // one is (ECMA-262 §15.7.1: the static rules bar HasDirectSuper
                    // and `prototype` alone).
                    if !is_static
                        && matches!(&key, PropKey::Ident(text) | PropKey::String(text) if text == "constructor")
                    {
                        return Err(self.err("an async constructor is not allowed"));
                    }
                    return Ok((key, name, MethodKind::Method, true, async_generator));
                }
            }
            self.rewind(mark);
        }
        if self.cur_is_exact("get") || self.cur_is_exact("set") {
            let exact = (self.cur_is("get") && self.cur_is_exact("get"))
                || (self.cur_is("set") && self.cur_is_exact("set"));
            let mark = self.mark();
            let which = if self.cur_is_exact("get") {
                MethodKind::Getter
            } else {
                MethodKind::Setter
            };
            self.advance()?;
            // A star can never open a ClassElementName, so `get`/`set`
            // directly ahead of one is the element key itself — the field
            // then terminates by ASI at the newline and the generator
            // method parses as the following element (ECMA-262 §15.7 —
            // MethodDefinition's get/set productions require a name).
            if matches!(
                self.cur.kind,
                Tok::LParen | Tok::Eq | Tok::Semi | Tok::RBrace | Tok::Comma | Tok::Star
            ) {
                self.rewind(mark);
            } else if exact {
                let (key, name) = self.parse_prop_key(depth)?;
                return Ok((key, name, which, false, false));
            } else {
                // An escaped `get`/`set` is never the accessor terminal — it
                // is an ordinary identifier key, so `get x() {}` fails
                // to parse naturally while `get` alone is a valid field.
                self.rewind(mark);
            }
        }
        let (key, name) = self.parse_prop_key(depth)?;
        Ok((key, name, MethodKind::Method, false, false))
    }

    fn parse_lhs(&mut self, depth: u32) -> Result<Expr, SyntaxError> {
        let outer = self.take_chain();
        let expr = self.parse_unary(depth)?;
        self.chain = self.chain.max(outer);
        Ok(expr)
    }
}

fn assign_op(tok: &Tok) -> Option<AssignOp> {
    Some(match tok {
        Tok::Eq => AssignOp::Assign,
        Tok::PlusEq => AssignOp::Add,
        Tok::MinusEq => AssignOp::Sub,
        Tok::StarEq => AssignOp::Mul,
        Tok::SlashEq => AssignOp::Div,
        Tok::PercentEq => AssignOp::Rem,
        Tok::StarStarEq => AssignOp::Pow,
        Tok::ShlEq => AssignOp::Shl,
        Tok::ShrEq => AssignOp::Shr,
        Tok::UShrEq => AssignOp::UShr,
        Tok::AmpEq => AssignOp::BitAnd,
        Tok::PipeEq => AssignOp::BitOr,
        Tok::CaretEq => AssignOp::BitXor,
        Tok::AndAndEq => AssignOp::LogicalAnd,
        Tok::OrOrEq => AssignOp::LogicalOr,
        Tok::QqEq => AssignOp::LogicalNullish,
        _ => return None,
    })
}

/// Facts about a property's first token that decide what may follow its key.
struct PropHead {
    start: usize,
    escaped_key: bool,
    hard_reserved_key: bool,
    getset_exact: bool,
}

/// The prefix operator `tok` spells, apart from `++`, `--` and `await`.
fn unary_operator(tok: &Tok) -> Option<UnaryOp> {
    Some(match tok {
        Tok::Plus => UnaryOp::Plus,
        Tok::Minus => UnaryOp::Minus,
        Tok::Bang => UnaryOp::Not,
        Tok::Tilde => UnaryOp::BitNot,
        Tok::Kw(Kw::Typeof) => UnaryOp::Typeof,
        Tok::Kw(Kw::Void) => UnaryOp::Void,
        Tok::Kw(Kw::Delete) => UnaryOp::Delete,
        _ => return None,
    })
}

/// How tightly a binary operator binds, loosest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Tightness {
    LogicalOr,
    Nullish,
    LogicalAnd,
    BitOr,
    BitXor,
    BitAnd,
    Equality,
    Relational,
    Shift,
    Additive,
    Multiplicative,
    /// Tighter than every operator in the table: only an operand.
    Operand,
}

impl Tightness {
    /// What the right operand of a left-associative operator may bind.
    const fn tighter(self) -> Self {
        match self {
            Self::LogicalOr => Self::Nullish,
            Self::Nullish => Self::LogicalAnd,
            Self::LogicalAnd => Self::BitOr,
            Self::BitOr => Self::BitXor,
            Self::BitXor => Self::BitAnd,
            Self::BitAnd => Self::Equality,
            Self::Equality => Self::Relational,
            Self::Relational => Self::Shift,
            Self::Shift => Self::Additive,
            Self::Additive => Self::Multiplicative,
            Self::Multiplicative | Self::Operand => Self::Operand,
        }
    }
}

/// The binary operator `tok` spells, apart from `**`.
fn binary_operator(tok: &Tok, allow_in: bool) -> Option<(Tightness, BinOp)> {
    Some(match tok {
        Tok::OrOr => (Tightness::LogicalOr, BinOp::Or),
        Tok::Qq => (Tightness::Nullish, BinOp::Nullish),
        Tok::AndAnd => (Tightness::LogicalAnd, BinOp::And),
        Tok::Pipe => (Tightness::BitOr, BinOp::BitOr),
        Tok::Caret => (Tightness::BitXor, BinOp::BitXor),
        Tok::Amp => (Tightness::BitAnd, BinOp::BitAnd),
        Tok::EqEq => (Tightness::Equality, BinOp::Eq),
        Tok::Ne => (Tightness::Equality, BinOp::Ne),
        Tok::EqEqEq => (Tightness::Equality, BinOp::Seq),
        Tok::NeEq => (Tightness::Equality, BinOp::Sne),
        Tok::Lt => (Tightness::Relational, BinOp::Lt),
        Tok::Gt => (Tightness::Relational, BinOp::Gt),
        Tok::Lte => (Tightness::Relational, BinOp::Lte),
        Tok::Gte => (Tightness::Relational, BinOp::Gte),
        Tok::Kw(Kw::Instanceof) => (Tightness::Relational, BinOp::Instanceof),
        Tok::Kw(Kw::In) if allow_in => (Tightness::Relational, BinOp::In),
        Tok::Shl => (Tightness::Shift, BinOp::Shl),
        Tok::Shr => (Tightness::Shift, BinOp::Shr),
        Tok::UShr => (Tightness::Shift, BinOp::UShr),
        Tok::Plus => (Tightness::Additive, BinOp::Add),
        Tok::Minus => (Tightness::Additive, BinOp::Sub),
        Tok::Star => (Tightness::Multiplicative, BinOp::Mul),
        Tok::Slash => (Tightness::Multiplicative, BinOp::Div),
        Tok::Percent => (Tightness::Multiplicative, BinOp::Rem),
        _ => return None,
    })
}

fn check_logical_mix(op: BinOp, left: &Expr, right: &Expr) -> Result<(), String> {
    let left_op = bare_logical(left);
    let right_op = bare_logical(right);
    let bad = match op {
        BinOp::Nullish => {
            matches!(left_op, Some(BinOp::And | BinOp::Or))
                || matches!(right_op, Some(BinOp::And | BinOp::Or))
        }
        BinOp::And | BinOp::Or => {
            left_op == Some(BinOp::Nullish) || right_op == Some(BinOp::Nullish)
        }
        _ => false,
    };
    if bad {
        return Err("cannot mix '??' with '&&' or '||' without parentheses".to_owned());
    }
    Ok(())
}

fn bare_logical(expr: &Expr) -> Option<BinOp> {
    match expr {
        Expr::Paren(_) => None,
        Expr::Binary { op, .. } => Some(*op),
        _ => None,
    }
}

/// Generator parameter lists reject `yield` in every position: the keyword
/// cannot start a yield expression because parameters evaluate before the
/// generator object is resumable, and it cannot be an identifier reference
/// or binding name either (ECMA-262 §14.4.1 static semantics).
fn generator_params_are_invalid(params: &[BindingElement], rest: Option<&Binding>) -> bool {
    params.iter().any(|param| {
        binding_has_yield(&param.binding)
            || param.default.as_ref().is_some_and(expr_has_yield_syntax)
    }) || rest.is_some_and(binding_has_yield)
}

fn binding_has_yield(binding: &Binding) -> bool {
    match binding {
        Binding::Ident(name) => name == "yield",
        Binding::Array { elements, rest } => {
            elements.iter().flatten().any(|element| {
                binding_has_yield(&element.binding)
                    || element.default.as_ref().is_some_and(expr_has_yield_syntax)
            }) || rest.as_deref().is_some_and(binding_has_yield)
        }
        Binding::Object { props, rest } => {
            props.iter().any(|prop| {
                binding_has_yield(&prop.binding)
                    || prop.default.as_ref().is_some_and(expr_has_yield_syntax)
            }) || rest.as_deref().is_some_and(binding_has_yield)
        }
    }
}

/// `new import('').prop` is still a `new` of an ImportCall. ImportCall is a
/// CallExpression, not a MemberExpression, so no postfix makes it constructible.
fn import_call_rooted(expr: &Expr) -> bool {
    match expr {
        Expr::ImportCall { .. } => true,
        Expr::Member { object, .. } | Expr::Call { callee: object, .. } => {
            import_call_rooted(object)
        }
        _ => false,
    }
}

fn expr_has_yield_syntax(expr: &Expr) -> bool {
    match expr {
        Expr::Yield { .. } => true,
        Expr::Ident(name) => name == "yield",
        Expr::Function(_) | Expr::Class(_) => false,
        Expr::Arrow(func) => generator_params_are_invalid(&func.params, func.rest.as_deref()),
        Expr::Array { elements, .. } => elements.iter().flatten().any(expr_has_yield_syntax),
        Expr::Object { props, .. } => props.iter().any(|prop| match prop {
            ObjProp::Value { value, .. } | ObjProp::Spread(value) => expr_has_yield_syntax(value),
            ObjProp::Method { .. } => false,
        }),
        Expr::Paren(inner) | Expr::Spread(inner) => expr_has_yield_syntax(inner),
        Expr::Await(inner) => expr_has_yield_syntax(inner),
        Expr::ImportCall {
            specifier, options, ..
        } => {
            expr_has_yield_syntax(specifier)
                || options.as_deref().is_some_and(expr_has_yield_syntax)
        }
        Expr::Unary { argument, .. } | Expr::Update { argument, .. } => {
            expr_has_yield_syntax(argument)
        }
        Expr::Binary { left, right, .. } | Expr::Assign { left, right, .. } => {
            expr_has_yield_syntax(left) || expr_has_yield_syntax(right)
        }
        Expr::Conditional {
            test,
            consequent,
            alternate,
        } => {
            expr_has_yield_syntax(test)
                || expr_has_yield_syntax(consequent)
                || expr_has_yield_syntax(alternate)
        }
        Expr::Call {
            callee, arguments, ..
        }
        | Expr::New { callee, arguments } => {
            expr_has_yield_syntax(callee)
                || arguments.iter().any(|arg| match arg {
                    Arg::Expr(expr) | Arg::Spread(expr) => expr_has_yield_syntax(expr),
                })
        }
        Expr::Member {
            object, property, ..
        } => expr_has_yield_syntax(object) || expr_has_yield_syntax(property),
        Expr::Sequence(items) => items.iter().any(expr_has_yield_syntax),
        Expr::Template(parts) => parts.iter().any(|part| match part {
            TemplatePart::Expr(expr) => expr_has_yield_syntax(expr),
            TemplatePart::Text { .. } => false,
        }),
        _ => false,
    }
}

fn async_params_are_invalid(params: &[BindingElement], rest: Option<&Binding>) -> bool {
    params.iter().any(|param| {
        binding_has_await(&param.binding)
            || param.default.as_ref().is_some_and(expr_has_await_syntax)
    }) || rest.is_some_and(binding_has_await)
}

fn binding_has_await(binding: &Binding) -> bool {
    match binding {
        Binding::Ident(name) => name == "await",
        Binding::Array { elements, rest } => {
            elements.iter().flatten().any(|element| {
                binding_has_await(&element.binding)
                    || element.default.as_ref().is_some_and(expr_has_await_syntax)
            }) || rest.as_deref().is_some_and(binding_has_await)
        }
        Binding::Object { props, rest } => {
            props.iter().any(|prop| {
                binding_has_await(&prop.binding)
                    || prop.default.as_ref().is_some_and(expr_has_await_syntax)
            }) || rest.as_deref().is_some_and(binding_has_await)
        }
    }
}

/// Finds `await` used as either an operator or an identifier in a parameter
/// initializer. Nested functions are a new `await` boundary and are therefore
/// not part of the outer parameter grammar.
fn expr_has_await_syntax(expr: &Expr) -> bool {
    match expr {
        Expr::Await(_) => true,
        Expr::Ident(name) => name == "await",
        Expr::Function(_) | Expr::Class(_) => false,
        Expr::Arrow(func) => async_params_are_invalid(&func.params, func.rest.as_deref()),
        Expr::Array { elements, .. } => elements.iter().flatten().any(expr_has_await_syntax),
        Expr::Object { props, .. } => props.iter().any(|prop| match prop {
            ObjProp::Value { value, .. } | ObjProp::Spread(value) => expr_has_await_syntax(value),
            ObjProp::Method { .. } => false,
        }),
        Expr::Paren(inner) | Expr::Spread(inner) => expr_has_await_syntax(inner),
        Expr::PrivateName(_) => false,
        Expr::Yield { value, .. } => value.as_deref().is_some_and(expr_has_await_syntax),
        Expr::ImportCall {
            specifier, options, ..
        } => {
            expr_has_await_syntax(specifier)
                || options.as_deref().is_some_and(expr_has_await_syntax)
        }
        Expr::Unary { argument, .. } | Expr::Update { argument, .. } => {
            expr_has_await_syntax(argument)
        }
        Expr::Binary { left, right, .. } | Expr::Assign { left, right, .. } => {
            expr_has_await_syntax(left) || expr_has_await_syntax(right)
        }
        Expr::Conditional {
            test,
            consequent,
            alternate,
        } => {
            expr_has_await_syntax(test)
                || expr_has_await_syntax(consequent)
                || expr_has_await_syntax(alternate)
        }
        Expr::Call {
            callee, arguments, ..
        }
        | Expr::New { callee, arguments } => {
            expr_has_await_syntax(callee)
                || arguments.iter().any(|arg| match arg {
                    Arg::Expr(expr) | Arg::Spread(expr) => expr_has_await_syntax(expr),
                })
        }
        Expr::Member {
            object, property, ..
        } => expr_has_await_syntax(object) || expr_has_await_syntax(property),
        Expr::Sequence(items) => items.iter().any(expr_has_await_syntax),
        Expr::Template(parts) => parts.iter().any(|part| match part {
            TemplatePart::Expr(expr) => expr_has_await_syntax(expr),
            TemplatePart::Text { .. } => false,
        }),
        Expr::TaggedTemplate { tag, parts } => {
            expr_has_await_syntax(tag)
                || parts.iter().any(|part| match part {
                    TemplatePart::Expr(expr) => expr_has_await_syntax(expr),
                    TemplatePart::Text { .. } => false,
                })
        }
        Expr::This
        | Expr::Super
        | Expr::NewTarget
        | Expr::ImportMeta
        | Expr::Null
        | Expr::Bool(_)
        | Expr::Number { .. }
        | Expr::BigInt(_)
        | Expr::String { .. }
        | Expr::Regex { .. } => false,
    }
}

/// Whether an escape-written reserved word is a valid sloppy-mode
/// identifier reference — the contextual-keyword set shared by binding,
/// reference, and label positions (ECMA-262 §12.1.1).
fn escaped_kw_ident_valid(name: &str) -> bool {
    matches!(
        name,
        "let"
            | "yield"
            | "static"
            | "implements"
            | "interface"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "await"
    )
}

fn sloppy_keyword_name(kw: Kw) -> Option<&'static str> {
    Some(match kw {
        Kw::Let => "let",
        Kw::Yield => "yield",
        Kw::Static => "static",
        Kw::Implements => "implements",
        Kw::Interface => "interface",
        Kw::Package => "package",
        Kw::Private => "private",
        Kw::Protected => "protected",
        Kw::Public => "public",
        _ => return None,
    })
}

fn keyword_token_name(kw: Kw) -> Option<&'static str> {
    // The sloppy set is consulted first in lazy order: `Option::or` evaluates
    // its argument eagerly, so routing through it would run the catch-all
    // `return None` of the strict keyword match before the sloppy hit could
    // ever surface.
    if let Some(name) = sloppy_keyword_name(kw) {
        return Some(name);
    }
    Some(match kw {
        Kw::Break => "break",
        Kw::Case => "case",
        Kw::Catch => "catch",
        Kw::Class => "class",
        Kw::Const => "const",
        Kw::Continue => "continue",
        Kw::Debugger => "debugger",
        Kw::Default => "default",
        Kw::Delete => "delete",
        Kw::Do => "do",
        Kw::Else => "else",
        Kw::Enum => "enum",
        Kw::Export => "export",
        Kw::Extends => "extends",
        Kw::False => "false",
        Kw::Finally => "finally",
        Kw::For => "for",
        Kw::Function => "function",
        Kw::If => "if",
        Kw::Import => "import",
        Kw::In => "in",
        Kw::Instanceof => "instanceof",
        Kw::New => "new",
        Kw::Null => "null",
        Kw::Return => "return",
        Kw::Super => "super",
        Kw::Switch => "switch",
        Kw::This => "this",
        Kw::Throw => "throw",
        Kw::True => "true",
        Kw::Try => "try",
        Kw::Typeof => "typeof",
        Kw::Var => "var",
        Kw::Void => "void",
        Kw::While => "while",
        Kw::With => "with",
        _ => return None,
    })
}

impl Parser<'_> {
    fn reject_super_private(&self, object: &Expr, property: &Expr) -> Result<(), SyntaxError> {
        if is_super_expr(object) && matches!(property, Expr::PrivateName(_)) {
            return Err(self.err("private names cannot be accessed on super"));
        }
        Ok(())
    }
}

fn is_super_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Super => true,
        Expr::Paren(inner) => is_super_expr(inner),
        _ => false,
    }
}

/// True when the expression is a private member reference — `obj.#x` —
/// the only production the `delete` early error applies to (ECMA-262
/// §13.5.1.1). Parentheses do not shield it.
fn expr_is_private_reference(expr: &Expr) -> bool {
    match expr {
        Expr::Member { property, .. } => matches!(property.as_ref(), Expr::PrivateName(_)),
        Expr::Paren(inner) => expr_is_private_reference(inner),
        _ => false,
    }
}

fn propagate_strict(body: &mut [Stmt]) {
    for stmt in body {
        propagate_strict_stmt(stmt);
    }
}

fn propagate_strict_stmt(stmt: &mut Stmt) {
    match stmt {
        Stmt::Block(body) => propagate_strict(body),
        Stmt::If {
            test,
            consequent,
            alternate,
        } => {
            propagate_strict_expr(test);
            propagate_strict_stmt(consequent);
            if let Some(alt) = alternate {
                propagate_strict_stmt(alt);
            }
        }
        Stmt::While { test, body } | Stmt::Do { body, test } => {
            propagate_strict_expr(test);
            propagate_strict_stmt(body);
        }
        Stmt::For {
            init,
            test,
            update,
            body,
        } => {
            if let Some(ForInit::Expr(expr)) = init {
                propagate_strict_expr(expr);
            }
            if let Some(ForInit::Decl { decls, .. }) = init {
                for decl in decls {
                    if let Some(expr) = &mut decl.init {
                        propagate_strict_expr(expr);
                    }
                }
            }
            if let Some(expr) = test {
                propagate_strict_expr(expr);
            }
            if let Some(expr) = update {
                propagate_strict_expr(expr);
            }
            propagate_strict_stmt(body);
        }
        Stmt::ForIn { left, right, body }
        | Stmt::ForOf {
            left, right, body, ..
        } => {
            if let ForLeft::Expr(expr) = left {
                propagate_strict_expr(expr);
            }
            propagate_strict_expr(right);
            propagate_strict_stmt(body);
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            propagate_strict(block);
            if let Some(catch) = handler {
                propagate_strict(&mut catch.body);
            }
            if let Some(fin) = finalizer {
                propagate_strict(fin);
            }
        }
        Stmt::Function { func, .. } => propagate_strict_func(func),
        Stmt::Class(class) => propagate_strict_class(class),
        Stmt::Switch {
            discriminant,
            cases,
        } => {
            propagate_strict_expr(discriminant);
            for case in cases {
                if let Some(test) = &mut case.test {
                    propagate_strict_expr(test);
                }
                propagate_strict(&mut case.body);
            }
        }
        Stmt::Label { body, .. } => propagate_strict_stmt(body),
        Stmt::With { object, body } => {
            propagate_strict_expr(object);
            propagate_strict_stmt(body);
        }
        Stmt::Module(item) => propagate_module_item(item),
        Stmt::Expr(expr) | Stmt::Throw(expr) | Stmt::Return(Some(expr)) => {
            propagate_strict_expr(expr)
        }
        Stmt::Var { decls, .. } => {
            for decl in decls {
                if let Some(init) = &mut decl.init {
                    propagate_strict_expr(init);
                }
            }
        }
        Stmt::Empty | Stmt::Debugger | Stmt::Break(_) | Stmt::Continue(_) | Stmt::Return(None) => {}
    }
}

fn propagate_strict_func(func: &mut Func) {
    func.strict = true;
    propagate_strict(&mut func.body);
    if let Some(expr) = &mut func.expression {
        propagate_strict_expr(expr);
    }
}

fn propagate_strict_class(class: &mut Class) {
    if let Some(expr) = &mut class.super_class {
        propagate_strict_expr(expr);
    }
    for element in &mut class.elements {
        match element {
            ClassElement::Method { func, .. } => propagate_strict_func(func),
            ClassElement::Field { init, .. } => {
                if let Some(init) = init {
                    propagate_strict_expr(init);
                }
            }
            ClassElement::StaticBlock { body } => propagate_strict(body),
        }
    }
}

fn propagate_strict_expr(expr: &mut Expr) {
    match expr {
        Expr::PrivateName(_) => {}
        Expr::Array { elements, .. } => {
            for item in elements.iter_mut().flatten() {
                propagate_strict_expr(item);
            }
        }
        Expr::Object { props, .. } => {
            for prop in props {
                match prop {
                    ObjProp::Value { value, .. } | ObjProp::Spread(value) => {
                        propagate_strict_expr(value)
                    }
                    ObjProp::Method { func, .. } => propagate_strict_func(func),
                }
            }
        }
        Expr::Yield { value, .. } => {
            if let Some(inner) = value.as_deref_mut() {
                propagate_strict_expr(inner);
            }
        }
        Expr::ImportCall {
            specifier, options, ..
        } => {
            propagate_strict_expr(specifier);
            if let Some(options) = options {
                propagate_strict_expr(options);
            }
        }
        Expr::Await(inner)
        | Expr::Paren(inner)
        | Expr::Spread(inner)
        | Expr::Unary {
            argument: inner, ..
        }
        | Expr::Update {
            argument: inner, ..
        } => {
            propagate_strict_expr(inner);
        }
        Expr::Function(func) | Expr::Arrow(func) => propagate_strict_func(func),
        Expr::Class(class) => propagate_strict_class(class),
        Expr::Binary { left, right, .. } | Expr::Assign { left, right, .. } => {
            propagate_strict_expr(left);
            propagate_strict_expr(right);
        }
        Expr::Conditional {
            test,
            consequent,
            alternate,
        } => {
            propagate_strict_expr(test);
            propagate_strict_expr(consequent);
            propagate_strict_expr(alternate);
        }
        Expr::Call {
            callee, arguments, ..
        }
        | Expr::New { callee, arguments } => {
            propagate_strict_expr(callee);
            for arg in arguments {
                match arg {
                    Arg::Expr(inner) | Arg::Spread(inner) => propagate_strict_expr(inner),
                }
            }
        }
        Expr::Member {
            object, property, ..
        } => {
            propagate_strict_expr(object);
            propagate_strict_expr(property);
        }
        Expr::Sequence(items) => {
            for item in items {
                propagate_strict_expr(item);
            }
        }
        Expr::Template(parts) => {
            for part in parts {
                if let TemplatePart::Expr(inner) = part {
                    propagate_strict_expr(inner);
                }
            }
        }
        Expr::TaggedTemplate { tag, parts } => {
            propagate_strict_expr(tag);
            for part in parts {
                if let TemplatePart::Expr(inner) = part {
                    propagate_strict_expr(inner);
                }
            }
        }
        Expr::Ident(_)
        | Expr::This
        | Expr::Super
        | Expr::NewTarget
        | Expr::ImportMeta
        | Expr::Null
        | Expr::Bool(_)
        | Expr::Number { .. }
        | Expr::BigInt(_)
        | Expr::String { .. }
        | Expr::Regex { .. } => {}
    }
}

fn has_use_strict(body: &[Stmt]) -> bool {
    for stmt in body {
        match stmt {
            Stmt::Expr(Expr::String { value, escaped, .. })
                if value == "use strict" && !escaped =>
            {
                return true;
            }
            Stmt::Expr(Expr::String { .. }) => {}
            _ => return false,
        }
    }
    false
}

fn params_are_non_simple(params: &[BindingElement], rest: Option<&Binding>) -> bool {
    rest.is_some()
        || params
            .iter()
            .any(|param| param.default.is_some() || !matches!(param.binding, Binding::Ident(_)))
}

fn reject_duplicate_or_strict_params(
    params: &[BindingElement],
    rest: Option<&Binding>,
) -> Result<(), SyntaxError> {
    // Reached only when the function is strict-directive or carries
    // non-simple formals — exactly the configurations where duplicates are
    // early errors (ECMA-262 §14.1.2). Strict formals additionally forbid
    // binding `eval` or `arguments` (§14.1.1), which sloppy simple formals
    // may still use.
    let mut names: Vec<String> = Vec::new();
    for param in params {
        collect_binding(&param.binding, &mut names)?;
    }
    if let Some(rest) = rest {
        collect_binding(rest, &mut names)?;
    }
    let mut seen: Vec<&str> = Vec::new();
    for name in &names {
        if seen.iter().any(|found| *found == name) {
            return Err(SyntaxError {
                message: format!("duplicate formal parameter '{name}'"),
                line: 0,
                column: 0,
            });
        }
        seen.push(name.as_str());
    }
    Ok(())
}

/// Implements the early error that function formal parameter names are disjoint
/// from the body's directly lexically declared names (ECMA-262 §14.1.2,
/// applied to async functions by §14.6 and arrows by §14.2).
fn collect_binding_idents<'a>(binding: &'a Binding, out: &mut Vec<&'a String>) {
    match binding {
        Binding::Ident(name) => out.push(name),
        Binding::Array { elements, rest } => {
            for element in elements.iter().flatten() {
                collect_binding_idents(&element.binding, out);
            }
            if let Some(rest) = rest {
                collect_binding_idents(rest, out);
            }
        }
        Binding::Object { props, rest } => {
            for prop in props {
                collect_binding_idents(&prop.binding, out);
            }
            if let Some(rest) = rest {
                collect_binding_idents(rest, out);
            }
        }
    }
}

fn reject_formals_body_duplicates(
    params: &[BindingElement],
    rest: Option<&Binding>,
    body: &[Stmt],
) -> Result<(), SyntaxError> {
    let mut formals = Vec::new();
    for param in params {
        binding_names(&param.binding, &mut formals);
    }
    if let Some(rest) = rest {
        binding_names(rest, &mut formals);
    }
    for stmt in body {
        match stmt {
            Stmt::Var { kind, decls } if !matches!(kind, VarKind::Var) => {
                for decl in decls {
                    let mut names = Vec::new();
                    binding_names(&decl.binding, &mut names);
                    for name in names {
                        if formals.iter().any(|formal| formal == &name) {
                            return Err(SyntaxError {
                                message: format!(
                                    "formal parameter '{name}' duplicates a lexical declaration"
                                ),
                                line: 1,
                                column: 1,
                            });
                        }
                    }
                }
            }
            Stmt::Class(class) => {
                if let Some(name) = &class.name {
                    if formals.iter().any(|formal| formal == name) {
                        return Err(SyntaxError {
                            message: format!(
                                "formal parameter '{name}' duplicates a lexical declaration"
                            ),
                            line: 1,
                            column: 1,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Implements the Block early error: no element of the StatementList's
/// `LexicallyDeclaredNames` may occur in its `VarDeclaredNames`
/// (ECMA-262 §14.2.1). Function-body top level is a different production and
/// keeps its Annex B allowance for `var` rebinding a function declaration.
fn check_block_declarations(body: &[Stmt]) -> Result<(), SyntaxError> {
    let mut lexical = Vec::new();
    for stmt in body {
        match stmt {
            Stmt::Var { kind, decls } if !matches!(kind, VarKind::Var) => {
                for decl in decls {
                    binding_names(&decl.binding, &mut lexical);
                }
            }
            Stmt::Function { func, .. } => {
                lexical.extend(func.name.iter().cloned());
            }
            Stmt::Class(class) => {
                lexical.extend(class.name.iter().cloned());
            }
            _ => {}
        }
    }
    if lexical.is_empty() {
        return Ok(());
    }
    let mut vars = Vec::new();
    collect_var_names(body, &mut vars);
    for name in &vars {
        if lexical.iter().any(|have| have == name) {
            return Err(SyntaxError {
                message: format!(
                    "var declaration '{name}' redeclares a lexically declared name in this block"
                ),
                line: 1,
                column: 1,
            });
        }
    }
    Ok(())
}

/// `VarDeclaredNames` of a StatementList: every `var` binding reachable
/// without crossing a function or class boundary (ECMA-262 §8.2.8).
fn collect_var_names(body: &[Stmt], names: &mut Vec<String>) {
    for stmt in body {
        match stmt {
            Stmt::Var {
                kind: VarKind::Var,
                decls,
            } => {
                for decl in decls {
                    binding_names(&decl.binding, names);
                }
            }
            Stmt::Var { .. }
            | Stmt::Expr(_)
            | Stmt::Empty
            | Stmt::Continue(_)
            | Stmt::Break(_)
            | Stmt::Return(_)
            | Stmt::Throw(_)
            | Stmt::Debugger
            | Stmt::Function { .. }
            | Stmt::Class(_)
            | Stmt::Module(_) => {}
            Stmt::Block(body) => collect_var_names(body, names),
            Stmt::If {
                consequent,
                alternate,
                ..
            } => {
                collect_var_names(core::slice::from_ref(consequent.as_ref()), names);
                if let Some(alternate) = alternate {
                    collect_var_names(core::slice::from_ref(alternate.as_ref()), names);
                }
            }
            Stmt::While { body, .. } | Stmt::Do { body, .. } | Stmt::With { body, .. } => {
                collect_var_names(core::slice::from_ref(body.as_ref()), names);
            }
            Stmt::For { init, body, .. } => {
                if let Some(ForInit::Decl { kind, decls }) = init
                    && matches!(kind, VarKind::Var)
                {
                    for decl in decls {
                        binding_names(&decl.binding, names);
                    }
                }
                collect_var_names(core::slice::from_ref(body.as_ref()), names);
            }
            Stmt::ForIn { left, body, .. } | Stmt::ForOf { left, body, .. } => {
                if let ForLeft::Decl {
                    kind: VarKind::Var,
                    binding,
                    ..
                } = left
                {
                    binding_names(binding, names);
                }
                collect_var_names(core::slice::from_ref(body.as_ref()), names);
            }
            Stmt::Try {
                block,
                handler,
                finalizer,
            } => {
                collect_var_names(block, names);
                if let Some(handler) = handler {
                    collect_var_names(&handler.body, names);
                }
                if let Some(finalizer) = finalizer {
                    collect_var_names(finalizer, names);
                }
            }
            Stmt::Switch { cases, .. } => {
                for case in cases {
                    collect_var_names(&case.body, names);
                }
            }
            Stmt::Label { body, .. } => {
                collect_var_names(core::slice::from_ref(body.as_ref()), names);
            }
        }
    }
}

fn binding_names(binding: &Binding, names: &mut Vec<String>) {
    match binding {
        Binding::Ident(name) => names.push(name.clone()),
        Binding::Array { elements, rest } => {
            for element in elements.iter().flatten() {
                binding_names(&element.binding, names);
            }
            if let Some(rest) = rest {
                binding_names(rest, names);
            }
        }
        Binding::Object { props, rest } => {
            for prop in props {
                binding_names(&prop.binding, names);
            }
            if let Some(rest) = rest {
                binding_names(rest, names);
            }
        }
    }
}

fn collect_binding(binding: &Binding, names: &mut Vec<String>) -> Result<(), SyntaxError> {
    match binding {
        Binding::Ident(name) => {
            if names.iter().any(|have| have == name) {
                return Err(SyntaxError {
                    message: format!("duplicate binding '{name}'"),
                    line: 1,
                    column: 1,
                });
            }
            names.push(name.clone());
            Ok(())
        }
        Binding::Array { elements, rest } => {
            for element in elements.iter().flatten() {
                collect_binding(&element.binding, names)?;
            }
            if let Some(rest) = rest {
                collect_binding(rest, names)?;
            }
            Ok(())
        }
        Binding::Object { props, rest } => {
            for prop in props {
                collect_binding(&prop.binding, names)?;
            }
            if let Some(rest) = rest {
                collect_binding(rest, names)?;
            }
            Ok(())
        }
    }
}

fn enforce_strict_list(body: &[Stmt]) -> Result<(), SyntaxError> {
    for stmt in body {
        enforce_strict_stmt(stmt)?;
    }
    Ok(())
}

fn enforce_strict_stmt(stmt: &Stmt) -> Result<(), SyntaxError> {
    match stmt {
        Stmt::Empty | Stmt::Debugger | Stmt::Break(_) | Stmt::Continue(_) => Ok(()),
        Stmt::Block(body) => enforce_strict_list(body),
        Stmt::Expr(expr) | Stmt::Throw(expr) | Stmt::Return(Some(expr)) => {
            enforce_strict_expr(expr)
        }
        Stmt::Return(None) => Ok(()),
        Stmt::Var { decls, .. } => {
            for decl in decls {
                enforce_strict_binding(&decl.binding)?;
                if let Some(init) = &decl.init {
                    enforce_strict_expr(init)?;
                }
            }
            Ok(())
        }
        Stmt::If {
            test,
            consequent,
            alternate,
        } => {
            enforce_strict_expr(test)?;
            enforce_strict_stmt(consequent)?;
            if let Some(alt) = alternate {
                enforce_strict_stmt(alt)?;
            }
            Ok(())
        }
        Stmt::While { test, body } | Stmt::Do { body, test } => {
            enforce_strict_expr(test)?;
            enforce_strict_stmt(body)
        }
        Stmt::For {
            init,
            test,
            update,
            body,
        } => {
            if let Some(ForInit::Expr(expr)) = init {
                enforce_strict_expr(expr)?;
            }
            if let Some(ForInit::Decl { decls, .. }) = init {
                for decl in decls {
                    enforce_strict_binding(&decl.binding)?;
                    if let Some(init) = &decl.init {
                        enforce_strict_expr(init)?;
                    }
                }
            }
            if let Some(test) = test {
                enforce_strict_expr(test)?;
            }
            if let Some(update) = update {
                enforce_strict_expr(update)?;
            }
            enforce_strict_stmt(body)
        }
        Stmt::ForIn { left, right, body }
        | Stmt::ForOf {
            left, right, body, ..
        } => {
            match left {
                ForLeft::Expr(expr) => enforce_strict_expr(expr)?,
                ForLeft::Decl { init: Some(_), .. } => {
                    return Err(SyntaxError {
                        message: "for-in initializer is not allowed in strict mode".to_owned(),
                        line: 1,
                        column: 1,
                    });
                }
                ForLeft::Decl { binding, .. } => enforce_strict_binding(binding)?,
            }
            enforce_strict_expr(right)?;
            enforce_strict_stmt(body)
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            enforce_strict_list(block)?;
            if let Some(catch) = handler {
                if let Some(param) = &catch.param {
                    enforce_strict_binding(param)?;
                }
                enforce_strict_list(&catch.body)?;
            }
            if let Some(fin) = finalizer {
                enforce_strict_list(fin)?;
            }
            Ok(())
        }
        Stmt::Function { func, .. } => enforce_func(func),
        Stmt::Class(class) => enforce_class(class),
        Stmt::Switch {
            discriminant,
            cases,
        } => {
            enforce_strict_expr(discriminant)?;
            for case in cases {
                if let Some(test) = &case.test {
                    enforce_strict_expr(test)?;
                }
                enforce_strict_list(&case.body)?;
            }
            Ok(())
        }
        Stmt::Label { name, body } => {
            // A label is an Identifier rather than a binding, so the strict
            // bar covers the strict-reserved words but not `eval`/`arguments`
            // (ECMA-262 §12.1.1 with §14.13.1 — `yield: x` parses in sloppy
            // mode and is an early error in strict).
            if matches!(
                name.as_str(),
                "implements"
                    | "interface"
                    | "let"
                    | "package"
                    | "private"
                    | "protected"
                    | "public"
                    | "static"
                    | "yield"
            ) {
                return Err(SyntaxError {
                    message: format!("'{name}' is not a valid label in strict mode"),
                    line: 0,
                    column: 0,
                });
            }
            enforce_strict_stmt(body)
        }
        Stmt::With { .. } => Err(SyntaxError {
            message: "'with' is not allowed in strict mode".to_owned(),
            line: 1,
            column: 1,
        }),
        Stmt::Module(item) => enforce_module_item(item),
    }
}

fn propagate_module_item(item: &mut ModuleItem) {
    match item {
        ModuleItem::Import { .. }
        | ModuleItem::ExportNames { .. }
        | ModuleItem::ExportAll { .. } => {}
        ModuleItem::ExportDecl(stmt) => propagate_strict_stmt(stmt),
        ModuleItem::ExportDefault { decl, expr } => {
            if let Some(stmt) = decl {
                propagate_strict_stmt(stmt);
            }
            if let Some(expr) = expr {
                propagate_strict_expr(expr);
            }
        }
    }
}

fn enforce_module_item(item: &ModuleItem) -> Result<(), SyntaxError> {
    match item {
        ModuleItem::Import { .. }
        | ModuleItem::ExportNames { .. }
        | ModuleItem::ExportAll { .. } => Ok(()),
        ModuleItem::ExportDecl(stmt) => enforce_strict_stmt(stmt),
        ModuleItem::ExportDefault { decl, expr } => {
            if let Some(stmt) = decl {
                enforce_strict_stmt(stmt)?;
            }
            if let Some(expr) = expr {
                enforce_strict_expr(expr)?;
            }
            Ok(())
        }
    }
}

fn enforce_func(func: &Func) -> Result<(), SyntaxError> {
    enforce_func_impl(func, true)
}

/// `check_name` is false for method definitions: a method's name is a
/// property name, never a binding, so strict reserved words stay valid
/// (ECMA-262 §15.3/§15.4 — `class C { implements() {} }` is legal even
/// though method bodies are strict mode code).
fn enforce_func_impl(func: &Func, check_name: bool) -> Result<(), SyntaxError> {
    if func.strict {
        if check_name {
            if let Some(name) = &func.name {
                reject_strict_binding_name(name)?;
            }
        }
        reject_duplicate_or_strict_params(&func.params, func.rest.as_deref())?;
        for param in &func.params {
            enforce_strict_binding(&param.binding)?;
            if let Some(default) = &param.default {
                enforce_strict_expr(default)?;
            }
            enforce_strict_binding_defaults(&param.binding)?;
        }
        if let Some(rest) = &func.rest {
            enforce_strict_binding(rest)?;
        }
        enforce_strict_list(&func.body)?;
        if let Some(expr) = &func.expression {
            enforce_strict_expr(expr)?;
        }
    }
    Ok(())
}

fn enforce_strict_binding_defaults(binding: &Binding) -> Result<(), SyntaxError> {
    match binding {
        Binding::Ident(_) => Ok(()),
        Binding::Array { elements, rest } => {
            for element in elements.iter().flatten() {
                if let Some(default) = &element.default {
                    enforce_strict_expr(default)?;
                }
                enforce_strict_binding_defaults(&element.binding)?;
            }
            if let Some(rest) = rest {
                enforce_strict_binding_defaults(rest)?;
            }
            Ok(())
        }
        Binding::Object { props, rest } => {
            for prop in props {
                if let Some(default) = &prop.default {
                    enforce_strict_expr(default)?;
                }
                enforce_strict_binding_defaults(&prop.binding)?;
            }
            if let Some(rest) = rest {
                enforce_strict_binding_defaults(rest)?;
            }
            Ok(())
        }
    }
}

fn enforce_strict_binding(binding: &Binding) -> Result<(), SyntaxError> {
    let mut names = Vec::new();
    binding_names(binding, &mut names);
    for name in names {
        reject_strict_binding_name(&name)?;
    }
    Ok(())
}

fn reject_strict_binding_name(name: &str) -> Result<(), SyntaxError> {
    let strict_reserved = matches!(
        name,
        "implements"
            | "interface"
            | "let"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "static"
            | "yield"
    );
    if strict_reserved || name == "eval" || name == "arguments" {
        return Err(SyntaxError {
            message: format!("'{name}' is not a valid binding name in strict mode"),
            line: 1,
            column: 1,
        });
    }
    Ok(())
}

fn enforce_class(class: &Class) -> Result<(), SyntaxError> {
    if let Some(super_class) = &class.super_class {
        enforce_strict_expr(super_class)?;
    }
    for element in &class.elements {
        match element {
            ClassElement::Method { func, .. } => enforce_func_impl(func, false)?,
            ClassElement::Field { init, .. } => {
                if let Some(init) = init {
                    enforce_strict_expr(init)?;
                }
            }
            ClassElement::StaticBlock { body } => {
                for stmt in body {
                    enforce_strict_stmt(stmt)?;
                }
            }
        }
    }
    Ok(())
}

fn enforce_strict_expr(expr: &Expr) -> Result<(), SyntaxError> {
    match expr {
        Expr::PrivateName(_) => Ok(()),
        Expr::Number { legacy, .. } if *legacy != NumericLegacy::None => Err(SyntaxError {
            message: "legacy octal numeric literal is not allowed in strict mode".to_owned(),
            line: 1,
            column: 1,
        }),
        Expr::String {
            legacy_octal_escape: true,
            ..
        } => Err(SyntaxError {
            message: "legacy octal escape is not allowed in strict mode".to_owned(),
            line: 1,
            column: 1,
        }),
        Expr::Unary {
            op: UnaryOp::Delete,
            argument,
        } if is_bare_ident(argument) => Err(SyntaxError {
            message: "cannot delete an unqualified identifier in strict mode".to_owned(),
            line: 1,
            column: 1,
        }),
        Expr::Assign { left, .. } if is_eval_or_arguments(left) => Err(SyntaxError {
            message: "cannot assign to 'eval' or 'arguments' in strict mode".to_owned(),
            line: 1,
            column: 1,
        }),
        Expr::Update { argument, .. } if is_eval_or_arguments(argument) => Err(SyntaxError {
            message: "cannot update 'eval' or 'arguments' in strict mode".to_owned(),
            line: 1,
            column: 1,
        }),
        // ECMA-262 §12.1.1 — strict-mode reserved names cannot appear as
        // identifier references at all; `eval`/`arguments` stay readable and
        // are restricted only at write positions above.
        Expr::Ident(name)
            if matches!(
                name.as_str(),
                "implements"
                    | "interface"
                    | "let"
                    | "package"
                    | "private"
                    | "protected"
                    | "public"
                    | "static"
                    | "yield"
            ) =>
        {
            Err(SyntaxError {
                message: format!("'{name}' is not a valid identifier in strict mode"),
                line: 1,
                column: 1,
            })
        }
        Expr::Ident(_)
        | Expr::This
        | Expr::Super
        | Expr::NewTarget
        | Expr::ImportMeta
        | Expr::Null
        | Expr::Bool(_)
        | Expr::Number { .. }
        | Expr::BigInt(_)
        | Expr::String { .. }
        | Expr::Regex { .. } => Ok(()),
        Expr::Array { elements, .. } => {
            for item in elements.iter().flatten() {
                enforce_strict_expr(item)?;
            }
            Ok(())
        }
        Expr::Object { props, .. } => {
            for prop in props {
                match prop {
                    ObjProp::Value { value, .. } | ObjProp::Spread(value) => {
                        enforce_strict_expr(value)?;
                    }
                    ObjProp::Method { func, .. } => enforce_func_impl(func, false)?,
                }
            }
            Ok(())
        }
        Expr::ImportCall {
            specifier, options, ..
        } => {
            enforce_strict_expr(specifier)?;
            if let Some(options) = options {
                enforce_strict_expr(options)?;
            }
            Ok(())
        }
        Expr::Await(inner) | Expr::Paren(inner) | Expr::Spread(inner) => enforce_strict_expr(inner),
        Expr::Yield { value, .. } => {
            if let Some(inner) = value.as_deref() {
                enforce_strict_expr(inner)?;
            }
            Ok(())
        }
        Expr::Function(func) | Expr::Arrow(func) => enforce_func(func),
        Expr::Class(class) => enforce_class(class),
        Expr::Unary { argument, .. } | Expr::Update { argument, .. } => {
            enforce_strict_expr(argument)
        }
        Expr::Binary { left, right, .. } | Expr::Assign { left, right, .. } => {
            enforce_strict_expr(left)?;
            enforce_strict_expr(right)
        }
        Expr::Conditional {
            test,
            consequent,
            alternate,
        } => {
            enforce_strict_expr(test)?;
            enforce_strict_expr(consequent)?;
            enforce_strict_expr(alternate)
        }
        Expr::Call {
            callee, arguments, ..
        }
        | Expr::New { callee, arguments } => {
            enforce_strict_expr(callee)?;
            for arg in arguments {
                match arg {
                    Arg::Expr(expr) | Arg::Spread(expr) => enforce_strict_expr(expr)?,
                }
            }
            Ok(())
        }
        Expr::Member {
            object, property, ..
        } => {
            enforce_strict_expr(object)?;
            enforce_strict_expr(property)
        }
        Expr::Sequence(items) => {
            for item in items {
                enforce_strict_expr(item)?;
            }
            Ok(())
        }
        Expr::Template(parts) => {
            for part in parts {
                if let TemplatePart::Expr(expr) = part {
                    enforce_strict_expr(expr)?;
                }
            }
            Ok(())
        }
        Expr::TaggedTemplate { tag, parts } => {
            enforce_strict_expr(tag)?;
            for part in parts {
                if let TemplatePart::Expr(expr) = part {
                    enforce_strict_expr(expr)?;
                }
            }
            Ok(())
        }
    }
}

fn is_bare_ident(expr: &Expr) -> bool {
    match expr {
        Expr::Ident(_) => true,
        Expr::Paren(inner) => is_bare_ident(inner),
        _ => false,
    }
}

fn is_eval_or_arguments(expr: &Expr) -> bool {
    match expr {
        Expr::Ident(name) => name == "eval" || name == "arguments",
        Expr::Paren(inner) => is_eval_or_arguments(inner),
        _ => false,
    }
}

/// Canonical decimal text of a BigInt literal body (radix prefix included
/// for non-decimal forms).  Conversion is exact digit arithmetic — decimal
/// digits pass through, while `0x`/`0o`/`0b` forms expand through repeated
/// multiply-add in base 10.
fn bigint_key_text(text: &str) -> String {
    let (radix, digits) =
        if let Some(rest) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
            (16u32, rest)
        } else if let Some(rest) = text.strip_prefix("0o").or_else(|| text.strip_prefix("0O")) {
            (8u32, rest)
        } else if let Some(rest) = text.strip_prefix("0b").or_else(|| text.strip_prefix("0B")) {
            (2u32, rest)
        } else {
            (10u32, text)
        };
    if radix == 10 {
        return digits.to_owned();
    }
    let mut acc: Vec<u8> = vec![0];
    for ch in digits.chars() {
        let digit = u32::from(hex_val_pub(ch));
        let mut carry = digit;
        for slot in &mut acc {
            let v = u32::from(*slot) * radix + carry;
            *slot = (v % 10) as u8;
            carry = v / 10;
        }
        while carry > 0 {
            acc.push((carry % 10) as u8);
            carry /= 10;
        }
    }
    while acc.len() > 1 && *acc.last().unwrap_or(&0) == 0 {
        acc.pop();
    }
    acc.iter().rev().map(|d| (b'0' + d) as char).collect()
}

fn hex_val_pub(ch: char) -> u8 {
    match ch {
        '0'..='9' => ch as u8 - b'0',
        'a'..='f' => ch as u8 - b'a' + 10,
        'A'..='F' => ch as u8 - b'A' + 10,
        _ => 0,
    }
}
