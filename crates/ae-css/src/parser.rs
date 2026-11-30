//! CSS Syntax Level 3 parser: stylesheets, rules, declaration blocks, component values,
//! and the `An+B` microsyntax.
//!
//! Spec: W3C CSS Syntax Module Level 3 §5 (Parsing) & §6 (The `An+B` Microsyntax).

use crate::tokenizer::{Token, serialize_tokens, tokenize};

/// Kind of simple block delimiter.
///
/// Spec: W3C CSS Syntax Module Level 3 §5.4.8.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlockKind {
    /// `{ ... }`
    Curly,
    /// `[ ... ]`
    Square,
    /// `( ... )`
    Paren,
}

/// A CSS Syntax Level 3 component value.
///
/// Spec: W3C CSS Syntax Module Level 3 §5.4.7.
#[derive(Debug, Clone, PartialEq)]
pub enum ComponentValue {
    /// Any preserved token (other than block/function openers).
    PreservedToken(Token),
    /// A balanced `{ ... }`, `[ ... ]`, or `( ... )` simple block.
    SimpleBlock {
        /// Delimiter kind.
        kind: BlockKind,
        /// Component values inside the block.
        value: Vec<ComponentValue>,
    },
    /// A function call `name( ... )`.
    Function {
        /// Function name (without the opening `(`).
        name: String,
        /// Argument component values inside the parentheses.
        value: Vec<ComponentValue>,
    },
}

/// An unparsed qualified rule (`prelude { block }`).
///
/// Spec: W3C CSS Syntax Module Level 3 §5.4.3.
#[derive(Debug, Clone, PartialEq)]
pub struct RawQualifiedRule {
    /// Component values preceding `{`.
    pub prelude: Vec<ComponentValue>,
    /// Component values inside `{ ... }`.
    pub block: Vec<ComponentValue>,
}

/// An unparsed at-rule (`@name prelude;` or `@name prelude { block }`).
///
/// Spec: W3C CSS Syntax Module Level 3 §5.4.2.
#[derive(Debug, Clone, PartialEq)]
pub struct RawAtRule {
    /// At-rule name (without leading `@`).
    pub name: String,
    /// Component values between `@name` and `;` or `{`.
    pub prelude: Vec<ComponentValue>,
    /// Present for block at-rules, `None` for statement at-rules ending in `;`.
    pub block: Option<Vec<ComponentValue>>,
}

/// An unparsed rule (either qualified rule or at-rule).
#[derive(Debug, Clone, PartialEq)]
pub enum RawRule {
    /// Qualified rule.
    Qualified(RawQualifiedRule),
    /// At-rule.
    At(RawAtRule),
}

/// A parsed CSS declaration (`name: value [!important]`).
///
/// Spec: W3C CSS Syntax Module Level 3 §5.4.5.
#[derive(Debug, Clone, PartialEq)]
pub struct RawDeclaration {
    /// Property name (custom properties keep exact case; standard properties preserve source case
    /// and are matched ASCII case-insensitively during cascade).
    pub name: String,
    /// Trimmed component values for the declaration value (excluding `!important`).
    pub value: Vec<ComponentValue>,
    /// `true` if terminated with `!important`.
    pub important: bool,
}

/// An item parsed from a style block body (declarations and nested rules).
///
/// Spec: W3C CSS Syntax Module Level 3 §5.4.6 & CSS Nesting Module Level 1.
#[derive(Debug, Clone, PartialEq)]
pub enum StyleBlockItem {
    /// A property declaration.
    Declaration(RawDeclaration),
    /// A nested qualified rule or nested at-rule.
    Rule(RawRule),
}

/// Parsed `An+B` microsyntax value (e.g. `2n+1`, `odd`, `-n+3`).
///
/// Spec: W3C CSS Syntax Module Level 3 §6.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AnPlusB {
    /// Step coefficient `A`.
    pub a: i32,
    /// Offset `B`.
    pub b: i32,
}

impl AnPlusB {
    /// `2n+1` (`odd`).
    pub const ODD: Self = Self { a: 2, b: 1 };
    /// `2n` (`even`).
    pub const EVEN: Self = Self { a: 2, b: 0 };

    /// Creates a new `An+B` descriptor.
    #[must_use]
    pub const fn new(a: i32, b: i32) -> Self {
        Self { a, b }
    }

    /// Returns `true` if a 1-based sibling index matches `An+B` for some integer `n >= 0`.
    ///
    /// Spec: W3C CSS Syntax Module Level 3 §6.
    #[must_use]
    pub fn matches(self, index_1_based: usize) -> bool {
        let Ok(index) = i64::try_from(index_1_based) else {
            return false;
        };
        if index < 1 {
            return false;
        }
        let a = i64::from(self.a);
        let b = i64::from(self.b);
        if a == 0 {
            return index == b;
        }
        let diff = index - b;
        if diff % a != 0 {
            return false;
        }
        diff / a >= 0
    }
}

/// Cursor over a slice of [`Token`]s implementing CSS Syntax Level 3 §5 algorithms.
/// Maximum component-value nesting depth. Input beyond this budget is recovered as flat
/// tokens instead of recursing; the value matches the order of magnitude used by shipping
/// engines for parser hardening while remaining far above any legitimate stylesheet.
pub const MAX_NESTING_DEPTH: u32 = 128;

struct TokenParser<'a> {
    tokens: &'a [Token],
    pos: usize,
    depth: u32,
    depth_capped: bool,
}

impl<'a> TokenParser<'a> {
    const fn new(tokens: &'a [Token]) -> Self {
        Self {
            tokens,
            pos: 0,
            depth: 0,
            depth_capped: false,
        }
    }

    fn peek(&self) -> &'a Token {
        self.tokens.get(self.pos).unwrap_or(&Token::Eof)
    }

    fn consume(&mut self) -> &'a Token {
        let tok = self.peek();
        if self.pos < self.tokens.len() && !matches!(tok, Token::Eof) {
            self.pos += 1;
        }
        tok
    }

    fn is_eof(&self) -> bool {
        matches!(self.peek(), Token::Eof)
    }

    /// Spec: W3C CSS Syntax Module Level 3 §5.4.1 (Consume a list of rules).
    fn consume_rule_list(&mut self, top_level: bool) -> Vec<RawRule> {
        let mut rules = Vec::new();
        loop {
            match self.peek() {
                Token::Whitespace => {
                    self.consume();
                }
                Token::Eof => break,
                Token::Cdo | Token::Cdc => {
                    if top_level {
                        self.consume();
                    } else if let Some(rule) = self.consume_qualified_rule() {
                        rules.push(RawRule::Qualified(rule));
                    }
                }
                Token::AtKeyword(_) => {
                    rules.push(RawRule::At(self.consume_at_rule()));
                }
                _ => {
                    if let Some(rule) = self.consume_qualified_rule() {
                        rules.push(RawRule::Qualified(rule));
                    }
                }
            }
        }
        rules
    }

    /// Spec: W3C CSS Syntax Module Level 3 §5.4.2 (Consume an at-rule).
    fn consume_at_rule(&mut self) -> RawAtRule {
        let name = match self.consume() {
            Token::AtKeyword(n) => n.clone(),
            _ => String::new(),
        };
        let mut prelude = Vec::new();
        let mut block = None;
        loop {
            match self.peek() {
                Token::Semicolon => {
                    self.consume();
                    break;
                }
                Token::Eof => break,
                Token::OpenCurly => {
                    block = Some(self.consume_simple_block_contents(BlockKind::Curly));
                    break;
                }
                _ => {
                    prelude.push(self.consume_component_value());
                }
            }
        }
        RawAtRule {
            name,
            prelude: trim_whitespace_values(&prelude),
            block,
        }
    }

    /// Spec: W3C CSS Syntax Module Level 3 §5.4.3 (Consume a qualified rule).
    fn consume_qualified_rule(&mut self) -> Option<RawQualifiedRule> {
        let mut prelude = Vec::new();
        loop {
            match self.peek() {
                Token::Eof => return None,
                Token::OpenCurly => {
                    let block = self.consume_simple_block_contents(BlockKind::Curly);
                    return Some(RawQualifiedRule {
                        prelude: trim_whitespace_values(&prelude),
                        block,
                    });
                }
                _ => {
                    prelude.push(self.consume_component_value());
                }
            }
        }
    }

    /// Spec: W3C CSS Syntax Module Level 3 §5.4.7 (Consume a component value).
    ///
    /// Nesting deeper than [`MAX_NESTING_DEPTH`] is deterministic error recovery rather than
    /// unbounded recursion: the offending opener is consumed as a flat preserved token, so a
    /// hostile stylesheet degrades to shallow content instead of aborting the process.
    fn consume_component_value(&mut self) -> ComponentValue {
        if self.depth >= MAX_NESTING_DEPTH {
            self.depth_capped = true;
            return ComponentValue::PreservedToken(self.consume().clone());
        }
        match self.peek() {
            Token::OpenCurly => ComponentValue::SimpleBlock {
                kind: BlockKind::Curly,
                value: self.consume_simple_block_contents(BlockKind::Curly),
            },
            Token::OpenSquare => ComponentValue::SimpleBlock {
                kind: BlockKind::Square,
                value: self.consume_simple_block_contents(BlockKind::Square),
            },
            Token::OpenParen => ComponentValue::SimpleBlock {
                kind: BlockKind::Paren,
                value: self.consume_simple_block_contents(BlockKind::Paren),
            },
            Token::Function(_) => self.consume_function(),
            _ => ComponentValue::PreservedToken(self.consume().clone()),
        }
    }

    /// Spec: W3C CSS Syntax Module Level 3 §5.4.8 (Consume a simple block).
    fn consume_simple_block_contents(&mut self, kind: BlockKind) -> Vec<ComponentValue> {
        // Consume the opening delimiter.
        self.consume();
        self.depth = self.depth.saturating_add(1);
        let mut values = Vec::new();
        loop {
            let is_end = match (kind, self.peek()) {
                (BlockKind::Curly, Token::CloseCurly)
                | (BlockKind::Square, Token::CloseSquare)
                | (BlockKind::Paren, Token::CloseParen) => true,
                (_, Token::Eof) => {
                    self.depth = self.depth.saturating_sub(1);
                    return values;
                }
                _ => false,
            };
            if is_end {
                self.consume();
                self.depth = self.depth.saturating_sub(1);
                return values;
            }
            values.push(self.consume_component_value());
        }
    }

    /// Spec: W3C CSS Syntax Module Level 3 §5.4.9 (Consume a function).
    fn consume_function(&mut self) -> ComponentValue {
        let name = match self.consume() {
            Token::Function(n) => n.clone(),
            _ => String::new(),
        };
        let mut values = Vec::new();
        self.depth = self.depth.saturating_add(1);
        loop {
            match self.peek() {
                Token::CloseParen => {
                    self.consume();
                    break;
                }
                Token::Eof => break,
                _ => values.push(self.consume_component_value()),
            }
        }
        self.depth = self.depth.saturating_sub(1);
        ComponentValue::Function {
            name,
            value: values,
        }
    }
}

/// Parses a stylesheet into raw rules, additionally reporting whether the deterministic
/// nesting-depth budget was hit anywhere in the input. The boolean lets downstream object
/// models surface meaningful diagnostics instead of silently degrading hostile input.
///
/// Spec: W3C CSS Syntax Module Level 3 §5.3.3.
#[must_use]
pub fn parse_stylesheet_rules_with_meta(input: &str) -> (Vec<RawRule>, bool) {
    let tokens = tokenize(input);
    let mut parser = TokenParser::new(&tokens);
    let rules = parser.consume_rule_list(true);
    (rules, parser.depth_capped)
}

/// Parses a top-level CSS stylesheet into a list of raw rules.
///
/// Spec: W3C CSS Syntax Module Level 3 §5.3.3.
#[must_use]
pub fn parse_stylesheet_rules(input: &str) -> Vec<RawRule> {
    parse_stylesheet_rules_with_meta(input).0
}

/// Parses a list of CSS rules from a token slice (non-top-level).
///
/// Spec: W3C CSS Syntax Module Level 3 §5.3.4.
#[must_use]
pub fn parse_rule_list_from_tokens(tokens: &[Token]) -> Vec<RawRule> {
    let mut parser = TokenParser::new(tokens);
    parser.consume_rule_list(false)
}

/// Parses a list of component values from raw CSS source text.
///
/// Spec: W3C CSS Syntax Module Level 3 §5.3.8.
#[must_use]
pub fn parse_component_values_str(input: &str) -> Vec<ComponentValue> {
    let tokens = tokenize(input);
    parse_component_values(&tokens)
}

/// Parses a list of component values from a token slice.
///
/// Spec: W3C CSS Syntax Module Level 3 §5.3.8.
#[must_use]
pub fn parse_component_values(tokens: &[Token]) -> Vec<ComponentValue> {
    let mut parser = TokenParser::new(tokens);
    let mut out = Vec::new();
    while !parser.is_eof() {
        out.push(parser.consume_component_value());
    }
    out
}

/// Parses a list of rules from a block's component values (e.g. inside `@media` or `@layer`).
///
/// Spec: W3C CSS Syntax Module Level 3 §5.4.1.
#[must_use]
pub fn parse_rules_from_values(values: &[ComponentValue]) -> Vec<RawRule> {
    let mut rules = Vec::new();
    let mut i = 0;
    while i < values.len() {
        match &values[i] {
            ComponentValue::PreservedToken(Token::Whitespace | Token::Semicolon) => {
                i += 1;
            }
            ComponentValue::PreservedToken(Token::AtKeyword(name)) => {
                let name = name.clone();
                i += 1;
                let mut prelude = Vec::new();
                let mut block = None;
                while i < values.len() {
                    match &values[i] {
                        ComponentValue::PreservedToken(Token::Semicolon) => {
                            i += 1;
                            break;
                        }
                        ComponentValue::SimpleBlock {
                            kind: BlockKind::Curly,
                            value,
                        } => {
                            block = Some(value.clone());
                            i += 1;
                            break;
                        }
                        other => {
                            prelude.push(other.clone());
                            i += 1;
                        }
                    }
                }
                rules.push(RawRule::At(RawAtRule {
                    name,
                    prelude: trim_whitespace_values(&prelude),
                    block,
                }));
            }
            _ => {
                let mut prelude = Vec::new();
                let mut found_block = None;
                while i < values.len() {
                    if let ComponentValue::SimpleBlock {
                        kind: BlockKind::Curly,
                        value,
                    } = &values[i]
                    {
                        found_block = Some(value.clone());
                        i += 1;
                        break;
                    }
                    prelude.push(values[i].clone());
                    i += 1;
                }
                if let Some(block) = found_block {
                    rules.push(RawRule::Qualified(RawQualifiedRule {
                        prelude: trim_whitespace_values(&prelude),
                        block,
                    }));
                }
            }
        }
    }
    rules
}

/// Parses the contents of a style rule block into declarations and nested rules.
///
/// Implements CSS Syntax Level 3 §5.4.6 + CSS Nesting Level 1 disambiguation:
/// - `@...` starts a nested at-rule.
/// - `--custom: ...` always parses as a custom property declaration until `;` or EOF (preserving
///   any `{}` blocks inside the custom property value).
/// - Standard declarations parse until `;` or EOF, UNLESS a top-level `{}` block appears before
///   any `;`, in which case the sequence is parsed as a nested qualified rule (correctly handling
///   selectors with colons like `a:hover { color: red; }` and `&:focus { ... }`).
///
/// Spec: W3C CSS Syntax Module Level 3 §5.4.6 & CSS Nesting Module Level 1 §3.
#[must_use]
pub fn parse_style_block_contents(values: &[ComponentValue]) -> Vec<StyleBlockItem> {
    let mut items = Vec::new();
    let mut i = 0;

    while i < values.len() {
        match &values[i] {
            ComponentValue::PreservedToken(Token::Whitespace | Token::Semicolon) => {
                i += 1;
            }
            ComponentValue::PreservedToken(Token::AtKeyword(name)) => {
                let name = name.clone();
                i += 1;
                let mut prelude = Vec::new();
                let mut block = None;
                while i < values.len() {
                    match &values[i] {
                        ComponentValue::PreservedToken(Token::Semicolon) => {
                            i += 1;
                            break;
                        }
                        ComponentValue::SimpleBlock {
                            kind: BlockKind::Curly,
                            value,
                        } => {
                            block = Some(value.clone());
                            i += 1;
                            break;
                        }
                        other => {
                            prelude.push(other.clone());
                            i += 1;
                        }
                    }
                }
                items.push(StyleBlockItem::Rule(RawRule::At(RawAtRule {
                    name,
                    prelude: trim_whitespace_values(&prelude),
                    block,
                })));
            }
            _ => {
                // Check if this starts a custom property declaration (`--name: ...`).
                if is_custom_property_start(values, i) {
                    let end = find_next_semicolon(values, i);
                    if let Some(decl) = parse_declaration_slice(&values[i..end]) {
                        items.push(StyleBlockItem::Declaration(decl));
                    }
                    i = (end + 1).min(values.len());
                    continue;
                }

                // Scan ahead to find whether a `;` or a `{}` block comes first.
                let mut scan = i;
                let mut hit_curly = false;
                while scan < values.len() {
                    match &values[scan] {
                        ComponentValue::PreservedToken(Token::Semicolon) => break,
                        ComponentValue::SimpleBlock {
                            kind: BlockKind::Curly,
                            ..
                        } => {
                            hit_curly = true;
                            break;
                        }
                        _ => scan += 1,
                    }
                }

                if hit_curly {
                    // Nested qualified rule: prelude is `values[i..scan]`, block is `values[scan]`.
                    let prelude = trim_whitespace_values(&values[i..scan]);
                    if let ComponentValue::SimpleBlock {
                        kind: BlockKind::Curly,
                        value: block,
                    } = &values[scan]
                    {
                        items.push(StyleBlockItem::Rule(RawRule::Qualified(RawQualifiedRule {
                            prelude,
                            block: block.clone(),
                        })));
                    }
                    i = scan + 1;
                } else {
                    // Declaration (or invalid syntax skipped cleanly up to `;`).
                    if let Some(decl) = parse_declaration_slice(&values[i..scan]) {
                        items.push(StyleBlockItem::Declaration(decl));
                    }
                    i = (scan + 1).min(values.len());
                }
            }
        }
    }

    items
}

/// Parses a declaration list (e.g. inline `style="..."`, `@font-face`, `@property`).
///
/// Spec: W3C CSS Syntax Module Level 3 §5.3.6 & §5.4.4.
#[must_use]
pub fn parse_declaration_list(input: &str) -> Vec<RawDeclaration> {
    let values = parse_component_values_str(input);
    parse_declaration_list_from_values(&values)
}

/// Parses a declaration list from pre-parsed component values.
///
/// Spec: W3C CSS Syntax Module Level 3 §5.4.4.
#[must_use]
pub fn parse_declaration_list_from_values(values: &[ComponentValue]) -> Vec<RawDeclaration> {
    let mut decls = Vec::new();
    let mut i = 0;
    while i < values.len() {
        if matches!(
            values[i],
            ComponentValue::PreservedToken(Token::Whitespace | Token::Semicolon)
        ) {
            i += 1;
            continue;
        }
        let end = find_next_semicolon(values, i);
        if let Some(decl) = parse_declaration_slice(&values[i..end]) {
            decls.push(decl);
        }
        i = (end + 1).min(values.len());
    }
    decls
}

fn is_custom_property_start(values: &[ComponentValue], start: usize) -> bool {
    let Some(ComponentValue::PreservedToken(Token::Ident(name))) = values.get(start) else {
        return false;
    };
    if !name.starts_with("--") {
        return false;
    }
    let mut j = start + 1;
    while matches!(
        values.get(j),
        Some(ComponentValue::PreservedToken(Token::Whitespace))
    ) {
        j += 1;
    }
    matches!(
        values.get(j),
        Some(ComponentValue::PreservedToken(Token::Colon))
    )
}

fn find_next_semicolon(values: &[ComponentValue], start: usize) -> usize {
    let mut j = start;
    while j < values.len() {
        if matches!(values[j], ComponentValue::PreservedToken(Token::Semicolon)) {
            return j;
        }
        j += 1;
    }
    values.len()
}

/// Parses a single declaration from a slice of component values (`name : value [!important]`).
///
/// Spec: W3C CSS Syntax Module Level 3 §5.4.5 (Consume a declaration).
#[must_use]
pub fn parse_declaration_slice(slice: &[ComponentValue]) -> Option<RawDeclaration> {
    let mut i = 0;
    while matches!(
        slice.get(i),
        Some(ComponentValue::PreservedToken(Token::Whitespace))
    ) {
        i += 1;
    }
    let name = match slice.get(i)? {
        ComponentValue::PreservedToken(Token::Ident(n)) => n.clone(),
        _ => return None,
    };
    i += 1;
    while matches!(
        slice.get(i),
        Some(ComponentValue::PreservedToken(Token::Whitespace))
    ) {
        i += 1;
    }
    if !matches!(
        slice.get(i),
        Some(ComponentValue::PreservedToken(Token::Colon))
    ) {
        return None;
    }
    i += 1;

    let mut value: Vec<ComponentValue> = slice[i..].to_vec();
    let is_custom = name.starts_with("--");
    let important = strip_trailing_important(&mut value);

    // Non-custom declarations trim leading/trailing whitespace; custom properties preserve
    // internal tokens cleanly (trimming only outer whitespace when non-empty).
    if is_custom {
        // Spec CSS Custom Properties §2: strip trailing whitespace before `!important` already
        // happened; strip leading whitespace right after `:`.
        let first_non_ws = value
            .iter()
            .position(|cv| !matches!(cv, ComponentValue::PreservedToken(Token::Whitespace)));
        if let Some(pos) = first_non_ws {
            value.drain(0..pos);
        }
    } else {
        value = trim_whitespace_values(&value);
    }

    // Standard declarations must not contain bad-string or bad-url tokens at top level.
    if !is_custom && contains_bad_token(&value) {
        return None;
    }

    Some(RawDeclaration {
        name,
        value,
        important,
    })
}

fn contains_bad_token(values: &[ComponentValue]) -> bool {
    values.iter().any(|cv| match cv {
        ComponentValue::PreservedToken(Token::BadString | Token::BadUrl) => true,
        ComponentValue::SimpleBlock { value, .. } | ComponentValue::Function { value, .. } => {
            contains_bad_token(value)
        }
        ComponentValue::PreservedToken(_) => false,
    })
}

/// Checks for trailing `!important` (ignoring surrounding whitespace) and strips it if found.
///
/// Spec: W3C CSS Syntax Module Level 3 §5.4.5.
fn strip_trailing_important(values: &mut Vec<ComponentValue>) -> bool {
    let mut end = values.len();
    while end > 0
        && matches!(
            values[end - 1],
            ComponentValue::PreservedToken(Token::Whitespace)
        )
    {
        end -= 1;
    }
    if end < 2 {
        return false;
    }
    let is_important_ident = matches!(
        &values[end - 1],
        ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("important")
    );
    if !is_important_ident {
        return false;
    }
    let mut bang_idx = end - 1;
    while bang_idx > 0
        && matches!(
            values[bang_idx - 1],
            ComponentValue::PreservedToken(Token::Whitespace)
        )
    {
        bang_idx -= 1;
    }
    if bang_idx > 0
        && matches!(
            values[bang_idx - 1],
            ComponentValue::PreservedToken(Token::Delim('!'))
        )
    {
        values.truncate(bang_idx - 1);
        while values
            .last()
            .is_some_and(|cv| matches!(cv, ComponentValue::PreservedToken(Token::Whitespace)))
        {
            values.pop();
        }
        return true;
    }
    false
}

/// Trims leading and trailing [`Token::Whitespace`] component values.
#[must_use]
pub fn trim_whitespace_values(values: &[ComponentValue]) -> Vec<ComponentValue> {
    trim_whitespace_slice(values).to_vec()
}

/// Trims leading and trailing whitespace from a slice of component values without allocating.
#[must_use]
pub fn trim_whitespace_slice(values: &[ComponentValue]) -> &[ComponentValue] {
    let start = values
        .iter()
        .position(|cv| !matches!(cv, ComponentValue::PreservedToken(Token::Whitespace)))
        .unwrap_or(values.len());
    let end = values
        .iter()
        .rposition(|cv| !matches!(cv, ComponentValue::PreservedToken(Token::Whitespace)))
        .map_or(start, |idx| idx + 1);
    &values[start..end]
}

/// Splits a component-value slice on top-level commas.
#[must_use]
pub fn split_top_level_commas(values: &[ComponentValue]) -> Vec<&[ComponentValue]> {
    let mut parts = Vec::new();
    let mut start = 0;
    for (idx, cv) in values.iter().enumerate() {
        if matches!(cv, ComponentValue::PreservedToken(Token::Comma)) {
            parts.push(&values[start..idx]);
            start = idx + 1;
        }
    }
    parts.push(&values[start..]);
    parts
}

/// Flattens component values back into a flat token vector.
#[must_use]
pub fn component_values_to_tokens(values: &[ComponentValue]) -> Vec<Token> {
    let mut out = Vec::new();
    append_component_values_as_tokens(values, &mut out);
    out
}

fn append_component_values_as_tokens(values: &[ComponentValue], out: &mut Vec<Token>) {
    for cv in values {
        match cv {
            ComponentValue::PreservedToken(tok) => out.push(tok.clone()),
            ComponentValue::SimpleBlock { kind, value } => {
                let (open, close) = match kind {
                    BlockKind::Curly => (Token::OpenCurly, Token::CloseCurly),
                    BlockKind::Square => (Token::OpenSquare, Token::CloseSquare),
                    BlockKind::Paren => (Token::OpenParen, Token::CloseParen),
                };
                out.push(open);
                append_component_values_as_tokens(value, out);
                out.push(close);
            }
            ComponentValue::Function { name, value } => {
                out.push(Token::Function(name.clone()));
                append_component_values_as_tokens(value, out);
                out.push(Token::CloseParen);
            }
        }
    }
}

/// Serializes component values back into CSS text.
#[must_use]
pub fn serialize_component_values(values: &[ComponentValue]) -> String {
    let tokens = component_values_to_tokens(values);
    serialize_tokens(&tokens)
}

/// Parses a CSS `An+B` microsyntax expression from a component-value slice.
///
/// Spec: W3C CSS Syntax Module Level 3 §6.1.
#[must_use]
pub fn parse_an_plus_b(values: &[ComponentValue]) -> Option<AnPlusB> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return None;
    }

    // Collect only preserved tokens; any block/function invalidates An+B.
    let mut toks = Vec::with_capacity(trimmed.len());
    for cv in trimmed {
        match cv {
            ComponentValue::PreservedToken(tok) => toks.push(tok),
            ComponentValue::SimpleBlock { .. } | ComponentValue::Function { .. } => return None,
        }
    }

    parse_an_plus_b_tokens(&toks)
}

/// Parses an `An+B` expression directly from a CSS string.
///
/// Spec: W3C CSS Syntax Module Level 3 §6.1.
#[must_use]
pub fn parse_an_plus_b_str(input: &str) -> Option<AnPlusB> {
    let values = parse_component_values_str(input);
    parse_an_plus_b(&values)
}

fn parse_an_plus_b_tokens(toks: &[&Token]) -> Option<AnPlusB> {
    let first = *toks.first()?;
    let rest = &toks[1..];

    match first {
        Token::Ident(s) if s.eq_ignore_ascii_case("odd") => rest.is_empty().then_some(AnPlusB::ODD),
        Token::Ident(s) if s.eq_ignore_ascii_case("even") => {
            rest.is_empty().then_some(AnPlusB::EVEN)
        }
        Token::Number {
            int_value: Some(b), ..
        } => {
            if !rest.is_empty() {
                return None;
            }
            let b = i32::try_from(*b).ok()?;
            Some(AnPlusB::new(0, b))
        }
        Token::Dimension {
            int_value: Some(a),
            unit,
            ..
        } => {
            let a = i32::try_from(*a).ok()?;
            parse_after_n_unit(a, unit, rest)
        }
        Token::Delim('+') => {
            // Whitespace is forbidden immediately after `+` in `+n...` (CSS Syntax §6.1).
            let Some(Token::Ident(ident)) = rest.first() else {
                return None;
            };
            parse_after_n_unit(1, ident, &rest[1..])
        }
        Token::Ident(ident) => {
            let lower = ident.to_ascii_lowercase();
            if let Some(after_minus) = lower.strip_prefix('-') {
                parse_after_n_unit(-1, after_minus, rest)
            } else {
                parse_after_n_unit(1, &lower, rest)
            }
        }
        _ => None,
    }
}

fn parse_after_n_unit(a: i32, unit: &str, rest: &[&Token]) -> Option<AnPlusB> {
    let lower = unit.to_ascii_lowercase();
    if lower == "n" {
        let rest = skip_ws_refs(rest);
        if rest.is_empty() {
            return Some(AnPlusB::new(a, 0));
        }
        let b = parse_signed_b_offset(rest)?;
        return Some(AnPlusB::new(a, b));
    }
    if lower == "n-" {
        let rest = skip_ws_refs(rest);
        if rest.len() != 1 {
            return None;
        }
        let mag = extract_unsigned_int(rest[0])?;
        let b = mag.checked_neg()?;
        return Some(AnPlusB::new(a, b));
    }
    if let Some(digits) = lower.strip_prefix("n-") {
        if !rest.is_empty() || digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mag = digits.parse::<i32>().ok()?;
        let b = mag.checked_neg()?;
        return Some(AnPlusB::new(a, b));
    }
    None
}

fn parse_signed_b_offset(toks: &[&Token]) -> Option<i32> {
    match toks {
        [
            Token::Number {
                int_value: Some(v),
                has_sign: true,
                ..
            },
        ] => i32::try_from(*v).ok(),
        [Token::Delim('+'), rest @ ..] => {
            let rest = skip_ws_refs(rest);
            if rest.len() != 1 {
                return None;
            }
            extract_unsigned_int(rest[0])
        }
        [Token::Delim('-'), rest @ ..] => {
            let rest = skip_ws_refs(rest);
            if rest.len() != 1 {
                return None;
            }
            extract_unsigned_int(rest[0])?.checked_neg()
        }
        _ => None,
    }
}

fn extract_unsigned_int(tok: &Token) -> Option<i32> {
    match tok {
        Token::Number {
            int_value: Some(v),
            has_sign: false,
            ..
        } => i32::try_from(*v).ok(),
        _ => None,
    }
}

fn skip_ws_refs<'a>(mut toks: &'a [&'a Token]) -> &'a [&'a Token] {
    while let Some(Token::Whitespace) = toks.first() {
        toks = &toks[1..];
    }
    toks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stylesheet_with_error_recovery() {
        let css = r"
            @layer base;
            .valid { color: red; broken declaration without colon; font-size: 14px !important; }
            @media (min-width: 600px) { .nested { display: flex; } }
        ";
        let rules = parse_stylesheet_rules(css);
        assert_eq!(rules.len(), 3);
        assert!(matches!(&rules[0], RawRule::At(r) if r.name == "layer" && r.block.is_none()));
        if let RawRule::Qualified(q) = &rules[1] {
            let items = parse_style_block_contents(&q.block);
            assert_eq!(items.len(), 2);
            assert!(
                matches!(&items[0], StyleBlockItem::Declaration(d) if d.name == "color" && !d.important)
            );
            assert!(
                matches!(&items[1], StyleBlockItem::Declaration(d) if d.name == "font-size" && d.important)
            );
        } else {
            assert!(matches!(&rules[1], RawRule::Qualified(_)));
        }
    }

    #[test]
    fn distinguishes_nested_rules_with_colons_from_declarations() {
        let css = "div { color: blue; a:hover { color: red; } --custom: { a: 1 }; margin: 4px; }";
        let rules = parse_stylesheet_rules(css);
        assert_eq!(rules.len(), 1);
        if let RawRule::Qualified(q) = &rules[0] {
            let items = parse_style_block_contents(&q.block);
            assert_eq!(items.len(), 4);
            assert!(matches!(&items[0], StyleBlockItem::Declaration(d) if d.name == "color"));
            assert!(matches!(
                &items[1],
                StyleBlockItem::Rule(RawRule::Qualified(_))
            ));
            assert!(matches!(&items[2], StyleBlockItem::Declaration(d) if d.name == "--custom"));
            assert!(matches!(&items[3], StyleBlockItem::Declaration(d) if d.name == "margin"));
        } else {
            assert!(matches!(&rules[0], RawRule::Qualified(_)));
        }
    }

    #[test]
    fn parses_all_an_plus_b_forms() {
        assert_eq!(parse_an_plus_b_str("odd"), Some(AnPlusB::new(2, 1)));
        assert_eq!(parse_an_plus_b_str("EVEN"), Some(AnPlusB::new(2, 0)));
        assert_eq!(parse_an_plus_b_str("5"), Some(AnPlusB::new(0, 5)));
        assert_eq!(parse_an_plus_b_str("n"), Some(AnPlusB::new(1, 0)));
        assert_eq!(parse_an_plus_b_str("+n"), Some(AnPlusB::new(1, 0)));
        assert_eq!(parse_an_plus_b_str("-n"), Some(AnPlusB::new(-1, 0)));
        assert_eq!(parse_an_plus_b_str("2n+1"), Some(AnPlusB::new(2, 1)));
        assert_eq!(parse_an_plus_b_str("2n + 1"), Some(AnPlusB::new(2, 1)));
        assert_eq!(parse_an_plus_b_str("2n-1"), Some(AnPlusB::new(2, -1)));
        assert_eq!(parse_an_plus_b_str("2n - 1"), Some(AnPlusB::new(2, -1)));
        assert_eq!(parse_an_plus_b_str("-n+3"), Some(AnPlusB::new(-1, 3)));
        assert_eq!(parse_an_plus_b_str("-n-2"), Some(AnPlusB::new(-1, -2)));
        assert_eq!(parse_an_plus_b_str("+3n - 2"), Some(AnPlusB::new(3, -2)));
        assert_eq!(parse_an_plus_b_str("2n- 1"), Some(AnPlusB::new(2, -1)));
        assert_eq!(parse_an_plus_b_str("+ n"), None);
        assert_eq!(parse_an_plus_b_str("2.5n"), None);

        let odd = AnPlusB::ODD;
        assert!(odd.matches(1));
        assert!(!odd.matches(2));
        assert!(odd.matches(3));

        let first_three = AnPlusB::new(-1, 3);
        assert!(first_three.matches(1));
        assert!(first_three.matches(2));
        assert!(first_three.matches(3));
        assert!(!first_three.matches(4));
    }
}
