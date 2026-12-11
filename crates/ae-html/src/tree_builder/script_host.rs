//! Fixture-scoped scripting host for parser-inserted `<script>` execution.
//!
//! Spec: WHATWG HTML §13.2.6.4.8 (a `script` end tag prepares the element,
//! which may execute and write into the input stream) and §13.2.3.5 (the
//! insertion point).
//!
//! The host stands in for a JavaScript engine when running the html5lib
//! scripted tree-construction fixtures (`scripted*` / `scripted/`), which
//! mutate the document mid-parse. It implements exactly the document surface
//! those fixtures use — `document.write` with string-literal concatenation,
//! `getElementById` + `id` assignment, `getElementsByTagName` indexing +
//! `setAttribute`, `querySelector` for bare tag names, `documentElement`
//! removal, and `document.appendChild` — and rejects everything else loudly
//! with [`HostError::Unsupported`] so corpus gaps can never pass silently.
//!
//! Statements without a `document` effect (`var i = 1;`, `console.log(…)`,
//! bare string literals, `'…'+'…'` line-continuation idioms) are inert and
//! ignored, so the same host safely no-ops on the unscripted corpus.

use std::collections::HashMap;

use ae_base::NodeSlot;

use crate::dom::HtmlDocument;

/// Failure to execute a script through the fixture host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    /// The script uses a construct outside the fixture language. The message
    /// names the construct and its source span.
    Unsupported(String),
}

impl HostError {
    /// Human-readable detail for runner evidence.
    #[must_use]
    pub fn into_detail(self) -> String {
        match self {
            Self::Unsupported(detail) => detail,
        }
    }
}

/// Parser-time scripting host. Fresh state per script element; variables do
/// not cross script boundaries (no fixture requires it).
#[derive(Debug, Default)]
pub struct ScriptHost {
    vars: HashMap<String, HostValue>,
}

#[derive(Debug, Clone)]
enum HostValue {
    Str(String),
    Num(f64),
    Element(NodeSlot),
    Elements(Vec<NodeSlot>),
    Ignored,
}

impl ScriptHost {
    /// Creates an empty host.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Executes `script`, applying DOM reads/writes to `document` immediately
    /// and returning `document.write` output in order for insertion-point
    /// splicing by the caller.
    ///
    /// # Errors
    /// Returns [`HostError::Unsupported`] for any `document`-rooted construct
    /// outside the fixture language.
    pub fn execute(
        &mut self,
        script: &str,
        document: &mut HtmlDocument,
    ) -> Result<Vec<String>, HostError> {
        self.vars.clear();
        let mut writes = Vec::new();
        for statement in split_statements(script) {
            self.execute_statement(&statement, document, &mut writes)?;
        }
        Ok(writes)
    }

    fn execute_statement(
        &mut self,
        statement: &Statement,
        document: &mut HtmlDocument,
        writes: &mut Vec<String>,
    ) -> Result<(), HostError> {
        match statement {
            Statement::Write(expr) => {
                let value = self.evaluate(expr, document)?;
                writes.push(value.into_string().ok_or_else(|| {
                    HostError::Unsupported(format!(
                        "document.write of non-string value in `{}`",
                        statement.source()
                    ))
                })?);
                Ok(())
            }
            Statement::Declare(name, expr) => {
                let value = self.evaluate(expr, document)?;
                self.vars.insert(name.clone(), value);
                Ok(())
            }
            Statement::AssignId { id, value } => {
                let source = statement.source();
                let slot = self.evaluate_element(id, document, &source)?;
                let value = self.evaluate(value, document)?;
                let text = value.into_string().ok_or_else(|| {
                    HostError::Unsupported(format!(
                        "non-string id assignment in `{}`",
                        statement.source()
                    ))
                })?;
                if !document.set_attr(slot, "id", text) {
                    return Err(HostError::Unsupported(format!(
                        "id assignment failed in `{}`",
                        statement.source()
                    )));
                }
                Ok(())
            }
            Statement::SetAttribute {
                target,
                name,
                value,
            } => {
                let source = statement.source();
                let slot = self.evaluate_element(target, document, &source)?;
                let key = match name {
                    Expr::Str(text) => text.clone(),
                    _ => {
                        return Err(HostError::Unsupported(format!(
                            "non-literal attribute name in `{}`",
                            statement.source()
                        )));
                    }
                };
                let value = self.evaluate(value, document)?;
                let text = value.into_string().ok_or_else(|| {
                    HostError::Unsupported(format!(
                        "non-string setAttribute value in `{}`",
                        statement.source()
                    ))
                })?;
                if !document.set_attr(slot, &key, text) {
                    return Err(HostError::Unsupported(format!(
                        "setAttribute failed in `{}`",
                        statement.source()
                    )));
                }
                Ok(())
            }
            Statement::Remove(expr) => {
                let source = statement.source();
                let slot = self.evaluate_element(expr, document, &source)?;
                document.remove_from_parent(slot);
                Ok(())
            }
            Statement::AppendChild(expr) => {
                let source = statement.source();
                let slot = self.evaluate_element(expr, document, &source)?;
                let root = document.root();
                document.append_child(root, slot);
                Ok(())
            }
            Statement::Ignored => Ok(()),
            Statement::Unsupported(detail) => Err(HostError::Unsupported(detail.clone())),
        }
    }

    fn evaluate(
        &mut self,
        expr: &Expr,
        document: &mut HtmlDocument,
    ) -> Result<HostValue, HostError> {
        match expr {
            Expr::Str(text) => Ok(HostValue::Str(text.clone())),
            Expr::Num(value) => Ok(HostValue::Num(*value)),
            Expr::Var(name) => Ok(self.vars.get(name).cloned().unwrap_or(HostValue::Ignored)),
            Expr::Concat(left, right) => {
                let left = self.evaluate(left, document)?;
                let right = self.evaluate(right, document)?;
                match (left.into_string(), right.into_string()) {
                    (Some(a), Some(b)) => Ok(HostValue::Str(a + &b)),
                    _ => Err(HostError::Unsupported("non-string `+` operand".to_owned())),
                }
            }
            Expr::GetElementById(id) => {
                let id = self.string_of(id, document)?;
                find_by_id(document, &id)
                    .map(HostValue::Element)
                    .ok_or_else(|| {
                        HostError::Unsupported(format!("getElementById({id:?}) found nothing"))
                    })
            }
            Expr::GetElementsByTag(tag) => {
                let tag = self.string_of(tag, document)?;
                Ok(HostValue::Elements(find_by_tag(document, &tag)))
            }
            Expr::QuerySelector(selector) => {
                let selector = self.string_of(selector, document)?;
                query_selector(document, &selector)
                    .map(HostValue::Element)
                    .ok_or_else(|| {
                        HostError::Unsupported(format!(
                            "querySelector({selector:?}) is outside the tag-name subset"
                        ))
                    })
            }
            Expr::DocumentElement => document
                .document_element()
                .map(HostValue::Element)
                .ok_or_else(|| {
                    HostError::Unsupported("document.documentElement is absent".to_owned())
                }),
            Expr::Index(base, index) => {
                let base = self.evaluate(base, document)?;
                let index = self.evaluate(index, document)?;
                let position = match index {
                    HostValue::Num(value) => float_to_index(value).ok_or_else(|| {
                        HostError::Unsupported("non-numeric element index".to_owned())
                    })?,
                    _ => {
                        return Err(HostError::Unsupported(
                            "non-numeric element index".to_owned(),
                        ));
                    }
                };
                match base {
                    HostValue::Elements(items) => items
                        .get(position)
                        .copied()
                        .map(HostValue::Element)
                        .ok_or_else(|| {
                            HostError::Unsupported(format!("element index {position} out of range"))
                        }),
                    _ => Err(HostError::Unsupported(
                        "indexing a non-list value".to_owned(),
                    )),
                }
            }
            Expr::MemberId { base, name } => Err(HostError::Unsupported(format!(
                "member expression is outside the fixture language: `{base:?}.{name}`"
            ))),
            Expr::Call { callee, args } => Err(HostError::Unsupported(format!(
                "call is outside the fixture language: `{callee:?}({args:?})`"
            ))),
        }
    }

    fn evaluate_element(
        &mut self,
        expr: &Expr,
        document: &mut HtmlDocument,
        source: &str,
    ) -> Result<NodeSlot, HostError> {
        match self.evaluate(expr, document)? {
            HostValue::Element(slot) => Ok(slot),
            _ => Err(HostError::Unsupported(format!(
                "expected an element in `{source}`"
            ))),
        }
    }

    fn string_of(&mut self, expr: &Expr, document: &mut HtmlDocument) -> Result<String, HostError> {
        self.evaluate(expr, document)?
            .into_string()
            .ok_or_else(|| HostError::Unsupported("expected a string".to_owned()))
    }
}

impl HostValue {
    fn into_string(self) -> Option<String> {
        match self {
            Self::Str(text) => Some(text),
            Self::Num(value) => Some(value.to_string()),
            _ => None,
        }
    }
}

/// Converts a fixture index operand to `usize`, rejecting non-finite,
/// negative, and non-integral values loudly instead of wrapping.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn float_to_index(value: f64) -> Option<usize> {
    if value.is_finite() && (0.0..9_007_199_254_740_992.0).contains(&value) && value.fract() == 0.0
    {
        Some(value as usize)
    } else {
        None
    }
}

fn find_by_id(document: &HtmlDocument, id: &str) -> Option<NodeSlot> {
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if document
            .attr_value(slot, "id")
            .is_some_and(|value| value == id)
        {
            return Some(slot);
        }
        for child in document.children(slot).into_iter().rev() {
            stack.push(child);
        }
    }
    None
}

fn find_by_tag(document: &HtmlDocument, tag: &str) -> Vec<NodeSlot> {
    let mut out = Vec::new();
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if document.is_html_element(slot, tag) {
            out.push(slot);
        }
        for child in document.children(slot).into_iter().rev() {
            stack.push(child);
        }
    }
    out
}

/// Minimal selector support: a bare tag name selects the first matching HTML
/// element in document order. Anything else is out of scope.
fn query_selector(document: &HtmlDocument, selector: &str) -> Option<NodeSlot> {
    let name = selector.trim();
    if name.is_empty()
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        return None;
    }
    find_by_tag(document, &name.to_ascii_lowercase())
        .into_iter()
        .next()
}

// ---------------------------------------------------------------------------
// Statement and expression parsing for the fixture subset.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Statement {
    Write(Expr),
    Declare(String, Expr),
    AssignId {
        id: Expr,
        value: Expr,
    },
    SetAttribute {
        target: Expr,
        name: Expr,
        value: Expr,
    },
    Remove(Expr),
    AppendChild(Expr),
    Ignored,
    Unsupported(String),
}

impl Statement {
    fn source(&self) -> String {
        format!("{self:?}")
    }
}

#[derive(Debug, Clone)]
enum Expr {
    Str(String),
    Num(f64),
    Var(String),
    Concat(Box<Expr>, Box<Expr>),
    GetElementById(Box<Expr>),
    GetElementsByTag(Box<Expr>),
    QuerySelector(Box<Expr>),
    DocumentElement,
    Index(Box<Expr>, Box<Expr>),
    MemberId { base: Box<Expr>, name: String },
    Call { callee: Box<Expr>, args: Vec<Expr> },
}

fn split_statements(script: &str) -> Vec<Statement> {
    let mut out = Vec::new();
    for chunk in split_top_level(script, ';') {
        let text = chunk.trim();
        if text.is_empty() {
            continue;
        }
        out.push(parse_statement(text));
    }
    out
}

/// Splits on `separator` outside string literals and nested brackets.
fn split_top_level(input: &str, separator: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut start = 0usize;
    for (index, ch) in input.char_indices() {
        if let Some(mark) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == mark {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        if ch == separator && depth == 0 {
            parts.push(input[start..index].to_owned());
            start = index + ch.len_utf8();
        }
    }
    parts.push(input[start..].to_owned());
    parts
}

fn parse_statement(text: &str) -> Statement {
    let body = text.trim();
    let body = body.strip_prefix("var ").unwrap_or(body).trim();
    if let Some(rest) = strip_call(body, "document.write") {
        return match parse_args(rest) {
            Ok(mut args) if args.len() == 1 => {
                let Some(first) = args.pop() else {
                    return Statement::Unsupported(format!("document.write arity in `{body}`"));
                };
                Statement::Write(first)
            }
            _ => Statement::Unsupported(format!("document.write arity in `{body}`")),
        };
    }
    if let Some(rest) = strip_call(body, "document.appendChild") {
        return match parse_args(rest) {
            Ok(mut args) if args.len() == 1 => {
                let Some(first) = args.pop() else {
                    return Statement::Unsupported(format!(
                        "document.appendChild arity in `{body}`"
                    ));
                };
                Statement::AppendChild(first)
            }
            _ => Statement::Unsupported(format!("document.appendChild arity in `{body}`")),
        };
    }
    if let Some(call) = parse_member_call(body) {
        if call.method == "setAttribute" && call.args.len() == 2 {
            return Statement::SetAttribute {
                target: call.target,
                name: call.args[0].clone(),
                value: call.args[1].clone(),
            };
        }
        if call.method == "remove" && call.args.is_empty() {
            return Statement::Remove(call.target);
        }
    }
    if let Some((target, name, value)) = parse_assignment(body) {
        if name == "id" {
            return Statement::AssignId { id: target, value };
        }
        return Statement::Unsupported(format!("member assignment in `{body}`"));
    }
    if let Some((name, value)) = body.split_once('=').map(|(a, b)| (a.trim(), b.trim()))
        && is_ident(name)
        && !value.is_empty()
    {
        return match parse_expr(value) {
            Ok(expr) => Statement::Declare(name.to_owned(), expr),
            Err(()) if !value.contains("document") => Statement::Ignored,
            Err(()) => Statement::Unsupported(format!("declaration value in `{body}`")),
        };
    }
    if looks_document_rooted(body) {
        return Statement::Unsupported(format!("unrecognized document statement `{body}`"));
    }
    Statement::Ignored
}

struct MemberCall {
    target: Expr,
    method: String,
    args: Vec<Expr>,
}

fn parse_member_call(body: &str) -> Option<MemberCall> {
    let open = body.rfind('(')?;
    let close = body.rfind(')')?;
    if close < open {
        return None;
    }
    let head = body[..open].trim_end();
    let dot = head.rfind('.')?;
    let method = head[dot + 1..].trim();
    if !is_ident(method) {
        return None;
    }
    let target = parse_expr(head[..dot].trim()).ok()?;
    let args = parse_args(&body[open..=close]).ok()?;
    Some(MemberCall {
        target,
        method: method.to_owned(),
        args,
    })
}

fn parse_assignment(body: &str) -> Option<(Expr, String, Expr)> {
    let equals = assignment_equals(body)?;
    let left = body[..equals].trim_end();
    let right = body[equals + 1..].trim();
    let dot = left.rfind('.')?;
    let name = left[dot + 1..].trim();
    if !is_ident(name) {
        return None;
    }
    let target = parse_expr(left[..dot].trim()).ok()?;
    let value = parse_expr(right).ok()?;
    Some((target, name.to_owned(), value))
}

/// Position of a top-level `=` that is not `==`, `!=`, `<=`, or `>=`.
fn assignment_equals(body: &str) -> Option<usize> {
    let bytes = body.as_bytes();
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut depth = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(mark) = quote {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == mark {
                quote = None;
            }
            index += 1;
            continue;
        }
        match byte {
            b'\'' | b'"' => quote = Some(byte),
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            b'=' if depth == 0 => {
                let prev = index.checked_sub(1).and_then(|i| bytes.get(i));
                let next = bytes.get(index + 1);
                let compound = matches!(prev, Some(b'=' | b'!' | b'<' | b'>'))
                    || matches!(next, Some(b'=' | b'>'));
                if !compound {
                    return Some(index);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

fn strip_call<'a>(body: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = body.strip_prefix(prefix)?.trim_start();
    if !rest.starts_with('(') || !rest.ends_with(')') {
        return None;
    }
    Some(rest)
}

fn parse_args(text: &str) -> Result<Vec<Expr>, ()> {
    let inner = text
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .ok_or(())?;
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }
    split_top_level(inner, ',')
        .into_iter()
        .map(|part| parse_expr(part.trim()))
        .collect()
}

fn parse_expr(text: &str) -> Result<Expr, ()> {
    parse_additive(text.trim())
}

fn parse_additive(text: &str) -> Result<Expr, ()> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut start = 0usize;
    for (index, ch) in text.char_indices() {
        if let Some(mark) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == mark {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            '+' if depth == 0 => {
                parts.push(text[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(text[start..].trim());
    if parts.len() == 1 {
        parse_primary(parts[0])
    } else {
        let mut expr = parse_primary(parts[0])?;
        for part in &parts[1..] {
            expr = Expr::Concat(Box::new(expr), Box::new(parse_primary(part)?));
        }
        Ok(expr)
    }
}

fn parse_primary(text: &str) -> Result<Expr, ()> {
    let text = text.trim();
    if text.is_empty() {
        return Err(());
    }
    if let Some(inner) = string_literal(text) {
        return Ok(Expr::Str(inner));
    }
    if let Ok(number) = text.parse::<f64>() {
        return Ok(Expr::Num(number));
    }
    if text == "document.documentElement" {
        return Ok(Expr::DocumentElement);
    }
    if let Some(rest) = strip_call(text, "document.getElementById") {
        let args = parse_args(rest)?;
        if args.len() == 1 {
            let mut args = args;
            let Some(first) = args.pop() else {
                return Err(());
            };
            return Ok(Expr::GetElementById(Box::new(first)));
        }
        return Err(());
    }
    if let Some(rest) = strip_call(text, "document.getElementsByTagName") {
        let args = parse_args(rest)?;
        if args.len() == 1 {
            let mut args = args;
            let Some(first) = args.pop() else {
                return Err(());
            };
            return Ok(Expr::GetElementsByTag(Box::new(first)));
        }
        return Err(());
    }
    if let Some(rest) = strip_call(text, "document.querySelector") {
        let args = parse_args(rest)?;
        if args.len() == 1 {
            let mut args = args;
            let Some(first) = args.pop() else {
                return Err(());
            };
            return Ok(Expr::QuerySelector(Box::new(first)));
        }
        return Err(());
    }
    if let Some(dot) = text.rfind('.') {
        let (base, name) = (text[..dot].trim(), text[dot + 1..].trim());
        if is_ident(name)
            && !base.is_empty()
            && let Ok(target) = parse_primary(base)
        {
            return Ok(Expr::MemberId {
                base: Box::new(target),
                name: name.to_owned(),
            });
        }
    }
    if let Some(open) = text.find('[') {
        let close = text.rfind(']').ok_or(())?;
        let (base, index) = (text[..open].trim(), text[open + 1..close].trim());
        if !base.is_empty()
            && !index.is_empty()
            && let (Ok(target), Ok(position)) = (parse_primary(base), parse_expr(index))
        {
            return Ok(Expr::Index(Box::new(target), Box::new(position)));
        }
        return Err(());
    }
    if looks_document_rooted(text) {
        return Err(());
    }
    if is_ident(text) {
        return Ok(Expr::Var(text.to_owned()));
    }
    if let Some(call) = parse_member_call(text) {
        return Ok(Expr::Call {
            callee: Box::new(Expr::MemberId {
                base: Box::new(call.target),
                name: call.method,
            }),
            args: call.args,
        });
    }
    Err(())
}

fn string_literal(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    if bytes.len() < 2 {
        return None;
    }
    let mark = bytes[0];
    if !(mark == b'\'' || mark == b'"') || bytes[bytes.len() - 1] != mark {
        return None;
    }
    let mut out = String::with_capacity(bytes.len());
    let mut chars = text[1..bytes.len() - 1].chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            'b' => out.push('\u{0008}'),
            'f' => out.push('\u{000C}'),
            'v' => out.push('\u{000B}'),
            '0' => out.push('\0'),
            '\\' => out.push('\\'),
            '\'' => out.push('\''),
            '"' => out.push('"'),
            'u' => {
                let digits: String = chars.by_ref().take(4).collect();
                if digits.len() != 4 {
                    return None;
                }
                out.push(char::from_u32(u32::from_str_radix(&digits, 16).ok()?)?);
            }
            'x' => {
                let digits: String = chars.by_ref().take(2).collect();
                if digits.len() != 2 {
                    return None;
                }
                out.push(char::from_u32(u32::from_str_radix(&digits, 16).ok()?)?);
            }
            other => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    Some(out)
}

fn is_ident(text: &str) -> bool {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) if first == '_' || first == '$' || first.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|ch| ch == '_' || ch == '$' || ch.is_ascii_alphanumeric())
}

fn looks_document_rooted(text: &str) -> bool {
    text.contains("document.") || text.contains("document[")
}
