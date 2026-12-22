//! `XPath` 1.0 expression parser and evaluator over `ae-xml` trees.
//!
//! Spec: `XPath` 1.0 §1–§4, including all thirteen axes and the core function library.
#![allow(
    clippy::enum_variant_names,
    clippy::items_after_statements,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::float_cmp
)]
// These narrow allowances preserve exact XPath axis names, recursive spec helpers, XPath rounding,
// and exact IEEE-754 comparisons required by XPath 1.0.

use std::collections::BTreeMap;
use std::sync::Arc;

use ae_xml::{XmlDocument, XmlNodeKind};

use crate::docs::DocSet;
use crate::number::{DecimalFormat, default_decimal_format, format_number};
use crate::{ResultFragment, XSLT_NAMESPACE, XsltError};

/// `XPath` node identity, including attribute and namespace nodes which are not tree children.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum XNode {
    Tree {
        doc: u32,
        index: usize,
    },
    Attribute {
        doc: u32,
        owner: usize,
        index: usize,
    },
    Namespace {
        doc: u32,
        owner: usize,
        index: usize,
    },
}

impl XNode {
    /// Source-document tree node. Document 0 is the primary source.
    pub(crate) fn tree(index: usize) -> Self {
        Self::Tree { doc: 0, index }
    }

    pub(crate) fn at(doc: u32, index: usize) -> Self {
        Self::Tree { doc, index }
    }

    pub(crate) fn doc_id(self) -> u32 {
        match self {
            Self::Tree { doc, .. } | Self::Attribute { doc, .. } | Self::Namespace { doc, .. } => {
                doc
            }
        }
    }

    pub(crate) fn is_root(self) -> bool {
        matches!(self, Self::Tree { index: 0, .. })
    }

    /// Tree node in this node's document.
    pub(crate) fn child(self, index: usize) -> Self {
        Self::Tree {
            doc: self.doc_id(),
            index,
        }
    }

    pub(crate) fn attribute_in(self, owner: usize, index: usize) -> Self {
        Self::Attribute {
            doc: self.doc_id(),
            owner,
            index,
        }
    }

    pub(crate) fn namespace_in(self, owner: usize, index: usize) -> Self {
        Self::Namespace {
            doc: self.doc_id(),
            owner,
            index,
        }
    }
}

/// `XPath` 1.0 value.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum XPathValue {
    Nodes(Vec<XNode>),
    /// XSLT 1.0 result-tree fragment. This is not an `XPath` 1.0 object type, but `XPath`
    /// conversion rules used by XSLT define string, number, and boolean coercions for it.
    ResultTreeFragment(ResultFragment),
    String(String),
    Number(f64),
    Boolean(bool),
}

impl XPathValue {
    /// `XPath` boolean conversion.
    #[must_use]
    pub(crate) fn boolean(&self) -> bool {
        match self {
            Self::Nodes(nodes) => !nodes.is_empty(),
            Self::ResultTreeFragment(_) => true,
            Self::String(s) => !s.is_empty(),
            Self::Number(n) => *n != 0.0 && !n.is_nan(),
            Self::Boolean(b) => *b,
        }
    }
    /// `XPath` string conversion.
    ///
    /// A node-set uses the string-value of its first node in document order, read from
    /// that node's own document.
    #[must_use]
    pub(crate) fn string(&self, docs: &DocSet<'_>) -> String {
        match self {
            Self::Nodes(nodes) => nodes.first().map_or_else(String::new, |node| {
                string_value(&docs.get(node.doc_id()), *node)
            }),
            Self::ResultTreeFragment(fragment) => fragment.string_value(),
            Self::String(s) => s.clone(),
            Self::Number(n) => xpath_number_string(*n),
            Self::Boolean(b) => b.to_string(),
        }
    }
    /// `XPath` number conversion.
    ///
    /// Spec: `XPath` 1.0 §4.4 (`number()`).
    #[must_use]
    pub(crate) fn number(&self, docs: &DocSet<'_>) -> f64 {
        match self {
            Self::Number(n) => *n,
            Self::Boolean(b) => {
                if *b {
                    1.0
                } else {
                    0.0
                }
            }
            Self::String(s) => xpath_parse_number(s),
            Self::Nodes(_) | Self::ResultTreeFragment(_) => xpath_parse_number(&self.string(docs)),
        }
    }
}

/// Format an `XPath` IEEE-754 number using `XPath` 1.0 §4.2 display rules for ordinary finite values.
#[must_use]
pub(crate) fn xpath_number_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n == 0.0 {
        return "0".into();
    }
    if n == f64::INFINITY {
        return "Infinity".into();
    }
    if n == f64::NEG_INFINITY {
        return "-Infinity".into();
    }
    if n.fract() == 0.0 && n.abs() < 1e15 {
        return format!("{n:.0}");
    }
    n.to_string()
}

fn is_xml_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

fn trim_xml_whitespace(input: &str) -> &str {
    input.trim_matches(is_xml_whitespace)
}

/// Parses an `XPath` 1.0 string-to-number conversion per `XPath` 1.0 §4.4: optional XML whitespace,
/// optional leading `-`, digits with optional `.` fraction (at least one digit), and optional
/// trailing XML whitespace. Unlike Rust float syntax this excludes `+`, exponent notation, `NaN`,
/// and infinity literals.
pub(crate) fn xpath_parse_number(input: &str) -> f64 {
    let input = trim_xml_whitespace(input);
    let bytes = input.as_bytes();
    let mut pos = 0usize;
    if pos < bytes.len() && bytes[pos] == b'-' {
        pos += 1;
    }
    let int_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
        pos += 1;
    }
    let integer_digits = pos - int_start;
    let mut fractional_digits = 0usize;
    if pos < bytes.len() && bytes[pos] == b'.' {
        pos += 1;
        let frac_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        fractional_digits = pos - frac_start;
    }
    if pos != input.len() || integer_digits + fractional_digits == 0 {
        return f64::NAN;
    }
    input.parse().unwrap_or(f64::NAN)
}

fn normalize_xml_space(input: &str) -> String {
    let mut out = String::new();
    let mut in_space = true;
    for c in input.chars() {
        if is_xml_whitespace(c) {
            if !in_space {
                out.push(' ');
                in_space = true;
            }
        } else {
            out.push(c);
            in_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Spec: `XPath` 1.0 §4.4 `round`. Ties go toward +∞, and values in `[-0.5, 0)` become `-0.0`.
pub(crate) fn xpath_round(n: f64) -> f64 {
    if n.is_nan() || !n.is_finite() {
        return n;
    }
    if n == 0.0 {
        return n;
    }
    if (-0.5..0.0).contains(&n) {
        return -0.0;
    }
    (n + 0.5).floor()
}

const IMPLICIT_XML_NAMESPACE_INDEX: usize = usize::MAX;

pub(crate) fn namespace_node_parts(
    doc: &XmlDocument,
    owner: usize,
    index: usize,
) -> (Option<&str>, &str) {
    if index == IMPLICIT_XML_NAMESPACE_INDEX {
        return (Some("xml"), "http://www.w3.org/XML/1998/namespace");
    }
    doc.element(owner)
        .and_then(|e| e.namespace_declarations.get(index))
        .map_or((None, ""), |(prefix, uri)| {
            (prefix.as_deref(), uri.as_deref().unwrap_or(""))
        })
}

/// Resolves `key()` against the partitions of a document.
///
/// Spec: XSLT 1.0 §12.2. Keys belong to documents, not to the primary source alone; the
/// index is built lazily per document the first time that document is queried.
pub(crate) trait KeyLookup: core::fmt::Debug {
    /// Returns nodes in `context_doc` matching key `name_key` for any value in `values`.
    ///
    /// # Errors
    /// Returns an error for a recursive key evaluation or a failure in a key expression.
    fn lookup<'a, 'b>(
        &'b self,
        docs: &'a DocSet<'a>,
        context_doc: u32,
        name_key: &str,
        values: &[String],
        variables: &'b BTreeMap<String, XPathValue>,
    ) -> Result<Vec<XNode>, XsltError>;
}

/// Resolves a top-level variable or parameter that is not yet in the current bindings.
///
/// Spec: XSLT 1.0 §11.4. Top-level variables are in scope throughout the stylesheet,
/// including earlier declarations and templates invoked while another global is evaluated.
pub(crate) trait GlobalLookup: core::fmt::Debug {
    /// Returns the value of a top-level binding, or `None` when `name` is not a top-level binding.
    ///
    /// # Errors
    /// Returns an error for a circular dependency or a failure evaluating the binding.
    fn resolve(&self, name: &str) -> Result<Option<XPathValue>, XsltError>;
}

/// Runtime evaluation context.
///
/// `current` is the XSLT current node (XSLT 1.0 §12.4). It stays fixed while `node` changes
/// inside predicates. For a bare `XPath` expression the two start equal.
#[derive(Debug, Clone)]
pub(crate) struct XPathContext<'a, 'b> {
    pub docs: &'a DocSet<'a>,
    pub node: XNode,
    /// XSLT current node. Not the predicate context node.
    pub current: XNode,
    pub position: usize,
    pub size: usize,
    pub variables: &'b BTreeMap<String, XPathValue>,
    pub namespaces: &'b BTreeMap<String, String>,
    pub decimal_formats: &'b BTreeMap<String, DecimalFormat>,
    /// Key index for the transform, when evaluating inside a stylesheet. `XPath` alone has none.
    pub key_lookup: Option<&'b dyn KeyLookup>,
    /// Lazy top-level variable resolver used while a global binding is being instantiated.
    pub global_lookup: Option<&'b dyn GlobalLookup>,
    /// Href of the stylesheet module that contains the expression being evaluated.
    pub module_base: &'a str,
}

impl XPathContext<'_, '_> {
    fn doc(&self) -> Arc<XmlDocument> {
        self.docs.get(self.node.doc_id())
    }

    fn parent_of(&self, node: XNode) -> Option<XNode> {
        parent(&self.docs.get(node.doc_id()), node)
    }
}

/// Namespaces, decimal formats, and documents shared by one expression evaluation.
#[derive(Debug, Clone, Copy)]
pub(crate) struct EvalEnv<'a, 'b> {
    pub docs: &'a DocSet<'a>,
    pub namespaces: &'b BTreeMap<String, String>,
    pub decimal_formats: &'b BTreeMap<String, DecimalFormat>,
    pub key_lookup: Option<&'b dyn KeyLookup>,
    pub global_lookup: Option<&'b dyn GlobalLookup>,
    pub module_base: &'a str,
}

/// `XPath` parse and evaluation depth is bounded only by stack protection.
///
/// `XPath` 1.0 has no expression-depth feature limit. [`crate::STACK_PROTECTION_LIMIT`]
/// exists so a nest deeper than the process can recurse returns an error instead of
/// aborting. It is not a limit on realistic stylesheets.

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Expr {
    Literal(String),
    Number(f64),
    Variable(String),
    Call(String, Vec<Expr>),
    Unary(Box<Expr>),
    Binary(Box<Expr>, BinaryOp, Box<Expr>),
    Path {
        base: Option<Box<Expr>>,
        absolute: bool,
        steps: Vec<Step>,
    },
    /// Primary expression filtered as a whole node-set, not as a per-node location step.
    ///
    /// Spec: `XPath` 1.0 §3.3. Proximity position is document order.
    Filter {
        base: Box<Expr>,
        predicates: Vec<Expr>,
    },
}

impl Drop for Expr {
    fn drop(&mut self) {
        let mut stack = Vec::new();
        let take_children = |expr: &mut Self, stack: &mut Vec<Self>| match expr {
            Self::Call(_, args) => stack.append(args),
            Self::Unary(inner) => {
                stack.push(std::mem::replace(inner.as_mut(), Self::Number(0.0)));
            }
            Self::Binary(left, _, right) => {
                stack.push(std::mem::replace(left.as_mut(), Self::Number(0.0)));
                stack.push(std::mem::replace(right.as_mut(), Self::Number(0.0)));
            }
            Self::Path { base, steps, .. } => {
                if let Some(base) = base.take() {
                    stack.push(*base);
                }
                for step in steps {
                    stack.append(&mut step.predicates);
                }
            }
            Self::Filter { base, predicates } => {
                stack.push(std::mem::replace(base.as_mut(), Self::Number(0.0)));
                stack.append(predicates);
            }
            Self::Literal(_) | Self::Number(_) | Self::Variable(_) => {}
        };
        take_children(self, &mut stack);
        while let Some(mut node) = stack.pop() {
            take_children(&mut node, &mut stack);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BinaryOp {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Union,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Step {
    axis: Axis,
    test: NodeTest,
    predicates: Vec<Expr>,
}

/// All thirteen `XPath` 1.0 axes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Axis {
    Child,
    Descendant,
    Parent,
    Ancestor,
    FollowingSibling,
    PrecedingSibling,
    Following,
    Preceding,
    Attribute,
    Namespace,
    SelfAxis,
    DescendantOrSelf,
    AncestorOrSelf,
}

#[derive(Debug, Clone, PartialEq)]
enum NodeTest {
    AnyName,
    LocalOrQName(String),
    NamespaceWildcard(String),
    NodeType(NodeTypeTest, Option<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeTypeTest {
    Node,
    Text,
    Comment,
    ProcessingInstruction,
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Slash,
    DoubleSlash,
    LBracket,
    RBracket,
    LParen,
    RParen,
    At,
    DoubleColon,
    Comma,
    Dot,
    DoubleDot,
    Dollar,
    Literal(String),
    Number(f64),
    Name(String),
    Star,
    Op(&'static str),
    End,
}

fn lex(input: &str) -> Result<Vec<Tok>, XsltError> {
    let b = input.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let rest = &input[i..];
        let tok = if rest.starts_with("//") {
            i += 2;
            Tok::DoubleSlash
        } else if rest.starts_with("::") {
            i += 2;
            Tok::DoubleColon
        } else if rest.starts_with("..") {
            i += 2;
            Tok::DoubleDot
        } else if rest.starts_with("!=") {
            i += 2;
            Tok::Op("!=")
        } else if rest.starts_with("<=") {
            i += 2;
            Tok::Op("<=")
        } else if rest.starts_with(">=") {
            i += 2;
            Tok::Op(">=")
        } else {
            match b[i] {
                b'/' => {
                    i += 1;
                    Tok::Slash
                }
                b'[' => {
                    i += 1;
                    Tok::LBracket
                }
                b']' => {
                    i += 1;
                    Tok::RBracket
                }
                b'(' => {
                    i += 1;
                    Tok::LParen
                }
                b')' => {
                    i += 1;
                    Tok::RParen
                }
                b'@' => {
                    i += 1;
                    Tok::At
                }
                b',' => {
                    i += 1;
                    Tok::Comma
                }
                b'.' if rest[1..].chars().next().is_none_or(|c| !c.is_ascii_digit()) => {
                    i += 1;
                    Tok::Dot
                }
                b'$' => {
                    i += 1;
                    Tok::Dollar
                }
                b'*' => {
                    i += 1;
                    Tok::Star
                }
                b'+' => {
                    i += 1;
                    Tok::Op("+")
                }
                b'-' => {
                    i += 1;
                    Tok::Op("-")
                }
                b'=' => {
                    i += 1;
                    Tok::Op("=")
                }
                b'<' => {
                    i += 1;
                    Tok::Op("<")
                }
                b'>' => {
                    i += 1;
                    Tok::Op(">")
                }
                b'|' => {
                    i += 1;
                    Tok::Op("|")
                }
                b'\'' | b'"' => {
                    let quote = b[i];
                    i += 1;
                    let start = i;
                    while i < b.len() && b[i] != quote {
                        i += 1;
                    }
                    if i == b.len() {
                        return Err(XsltError::new("unterminated XPath literal"));
                    }
                    let s = input[start..i].to_owned();
                    i += 1;
                    Tok::Literal(s)
                }
                b'0'..=b'9' | b'.' => {
                    let start = i;
                    while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
                        i += 1;
                    }
                    let raw = &input[start..i];
                    let n = raw
                        .parse::<f64>()
                        .map_err(|_| XsltError::new(format!("invalid XPath number {raw:?}")))?;
                    Tok::Number(n)
                }
                _ => {
                    let start = i;
                    while i < b.len() {
                        let c = input[i..].chars().next().unwrap_or('\0');
                        if !(c == '_' || c == '-' || c == ':' || c.is_alphanumeric()) {
                            break;
                        }
                        if c == ':' && input[i..].starts_with("::") {
                            break;
                        }
                        i += c.len_utf8();
                    }
                    if i == start {
                        return Err(XsltError::new(format!(
                            "unexpected XPath character at byte {i}"
                        )));
                    }
                    Tok::Name(input[start..i].to_owned())
                }
            }
        };
        out.push(tok);
    }
    out.push(Tok::End);
    Ok(out)
}

struct Parser {
    tokens: Vec<Tok>,
    pos: usize,
    depth: usize,
}
impl Parser {
    fn with_depth<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, XsltError>,
    ) -> Result<T, XsltError> {
        if self.depth >= crate::STACK_PROTECTION_LIMIT || ae_base::stack::exhausted() {
            return Err(XsltError::new("XPath stack protection limit exceeded"));
        }
        self.depth += 1;
        let result = f(self);
        self.depth -= 1;
        result
    }
    fn peek(&self) -> &Tok {
        self.tokens.get(self.pos).unwrap_or(&Tok::End)
    }
    fn next(&mut self) -> Tok {
        let t = self.peek().clone();
        if self.pos < self.tokens.len() {
            self.pos += 1;
        }
        t
    }
    fn eat(&mut self, tok: &Tok) -> bool {
        if self.peek() == tok {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, tok: &Tok, what: &str) -> Result<(), XsltError> {
        if self.eat(tok) {
            Ok(())
        } else {
            Err(XsltError::new(format!(
                "expected {what}, got {:?}",
                self.peek()
            )))
        }
    }
    fn name(&mut self) -> Result<String, XsltError> {
        match self.next() {
            Tok::Name(n) => Ok(n),
            other => Err(XsltError::new(format!(
                "expected XPath name, got {other:?}"
            ))),
        }
    }

    fn parse(&mut self) -> Result<Expr, XsltError> {
        let e = self.or_expr()?;
        if !matches!(self.peek(), Tok::End) {
            return Err(XsltError::new(format!(
                "trailing XPath input {:?}",
                self.peek()
            )));
        }
        Ok(e)
    }
    fn peek_binary_op(&self) -> Option<(u8, BinaryOp)> {
        match self.peek() {
            Tok::Name(n) if n == "or" => Some((1, BinaryOp::Or)),
            Tok::Name(n) if n == "and" => Some((2, BinaryOp::And)),
            Tok::Op("=") => Some((3, BinaryOp::Eq)),
            Tok::Op("!=") => Some((3, BinaryOp::Ne)),
            Tok::Op("<") => Some((4, BinaryOp::Lt)),
            Tok::Op("<=") => Some((4, BinaryOp::Le)),
            Tok::Op(">") => Some((4, BinaryOp::Gt)),
            Tok::Op(">=") => Some((4, BinaryOp::Ge)),
            Tok::Op("+") => Some((5, BinaryOp::Add)),
            Tok::Op("-") => Some((5, BinaryOp::Sub)),
            Tok::Star => Some((6, BinaryOp::Mul)),
            Tok::Name(n) if n == "div" => Some((6, BinaryOp::Div)),
            Tok::Name(n) if n == "mod" => Some((6, BinaryOp::Mod)),
            _ => None,
        }
    }
    fn or_expr(&mut self) -> Result<Expr, XsltError> {
        self.binary_expr(1)
    }
    fn binary_expr(&mut self, min_prec: u8) -> Result<Expr, XsltError> {
        let mut lhs = self.unary_expr()?;
        while let Some((prec, op)) = self.peek_binary_op() {
            if prec < min_prec {
                break;
            }
            self.next();
            let rhs = self.binary_expr(prec + 1)?;
            lhs = Expr::Binary(Box::new(lhs), op, Box::new(rhs));
        }
        Ok(lhs)
    }
    fn unary_expr(&mut self) -> Result<Expr, XsltError> {
        if self.eat(&Tok::Op("-")) {
            self.with_depth(|p| Ok(Expr::Unary(Box::new(p.unary_expr()?))))
        } else {
            self.union_expr()
        }
    }
    fn union_expr(&mut self) -> Result<Expr, XsltError> {
        let mut x = self.path_expr()?;
        while self.eat(&Tok::Op("|")) {
            x = Expr::Binary(Box::new(x), BinaryOp::Union, Box::new(self.path_expr()?));
        }
        Ok(x)
    }

    fn path_expr(&mut self) -> Result<Expr, XsltError> {
        if self.eat(&Tok::Slash) {
            let steps = self.step_sequence(Vec::new())?;
            return Ok(Expr::Path {
                base: None,
                absolute: true,
                steps,
            });
        }
        if self.eat(&Tok::DoubleSlash) {
            let steps = self.step_sequence(vec![Step {
                axis: Axis::DescendantOrSelf,
                test: NodeTest::NodeType(NodeTypeTest::Node, None),
                predicates: Vec::new(),
            }])?;
            return Ok(Expr::Path {
                base: None,
                absolute: true,
                steps,
            });
        }
        let starts_primary = matches!(
            self.peek(),
            Tok::Literal(_) | Tok::Number(_) | Tok::Dollar | Tok::LParen
        ) || matches!((self.peek(), self.tokens.get(self.pos + 1)), (Tok::Name(n), Some(Tok::LParen)) if !matches!(n.as_str(), "node"|"text"|"comment"|"processing-instruction"));
        if starts_primary {
            let base = self.filter_expr()?;
            if self.eat(&Tok::Slash) {
                let steps = self.step_sequence(Vec::new())?;
                return Ok(Expr::Path {
                    base: Some(Box::new(base)),
                    absolute: false,
                    steps,
                });
            }
            if self.eat(&Tok::DoubleSlash) {
                let mut steps = vec![Step {
                    axis: Axis::DescendantOrSelf,
                    test: NodeTest::NodeType(NodeTypeTest::Node, None),
                    predicates: Vec::new(),
                }];
                steps = self.step_sequence(steps)?;
                return Ok(Expr::Path {
                    base: Some(Box::new(base)),
                    absolute: false,
                    steps,
                });
            }
            return Ok(base);
        }
        let steps = self.step_sequence(Vec::new())?;
        Ok(Expr::Path {
            base: None,
            absolute: false,
            steps,
        })
    }

    fn filter_expr(&mut self) -> Result<Expr, XsltError> {
        let base = self.primary_expr()?;
        if !matches!(self.peek(), Tok::LBracket) {
            return Ok(base);
        }
        let mut predicates = Vec::new();
        while self.eat(&Tok::LBracket) {
            predicates.push(self.with_depth(Self::or_expr)?);
            self.expect(&Tok::RBracket, "]")?;
        }
        // Spec: XPath 1.0 §3.3. A filter applies to the whole node-set. It is not `self::node()[p]`,
        // which would keep every node (each is position 1 on its own self axis).
        Ok(Expr::Filter {
            base: Box::new(base),
            predicates,
        })
    }

    fn primary_expr(&mut self) -> Result<Expr, XsltError> {
        match self.next() {
            Tok::Literal(s) => Ok(Expr::Literal(s)),
            Tok::Number(n) => Ok(Expr::Number(n)),
            Tok::Dollar => Ok(Expr::Variable(self.name()?)),
            Tok::LParen => self.with_depth(|p| {
                let e = p.or_expr()?;
                p.expect(&Tok::RParen, ")")?;
                Ok(e)
            }),
            Tok::Name(name) if matches!(self.peek(), Tok::LParen) => {
                self.next();
                let args = self.with_depth(|p| {
                    let mut args = Vec::new();
                    if !matches!(p.peek(), Tok::RParen) {
                        loop {
                            args.push(p.or_expr()?);
                            if !p.eat(&Tok::Comma) {
                                break;
                            }
                        }
                    }
                    p.expect(&Tok::RParen, ")")?;
                    Ok(args)
                })?;
                Ok(Expr::Call(name, args))
            }
            other => Err(XsltError::new(format!(
                "expected XPath primary expression, got {other:?}"
            ))),
        }
    }

    fn step_sequence(&mut self, mut steps: Vec<Step>) -> Result<Vec<Step>, XsltError> {
        if matches!(
            self.peek(),
            Tok::End | Tok::RBracket | Tok::RParen | Tok::Comma
        ) {
            return Ok(steps);
        }
        loop {
            steps.push(self.step()?);
            if self.eat(&Tok::Slash) {
                continue;
            }
            if self.eat(&Tok::DoubleSlash) {
                steps.push(Step {
                    axis: Axis::DescendantOrSelf,
                    test: NodeTest::NodeType(NodeTypeTest::Node, None),
                    predicates: Vec::new(),
                });
                continue;
            }
            break;
        }
        Ok(steps)
    }

    fn step(&mut self) -> Result<Step, XsltError> {
        if self.eat(&Tok::Dot) {
            return self.finish_step(Axis::SelfAxis, NodeTest::NodeType(NodeTypeTest::Node, None));
        }
        if self.eat(&Tok::DoubleDot) {
            return self.finish_step(Axis::Parent, NodeTest::NodeType(NodeTypeTest::Node, None));
        }
        let mut axis = Axis::Child;
        if self.eat(&Tok::At) {
            axis = Axis::Attribute;
        }
        let test = if self.eat(&Tok::Star) {
            NodeTest::AnyName
        } else {
            let first = self.name()?;
            if matches!(self.peek(), Tok::DoubleColon) {
                self.next();
                axis = match first.as_str() {
                    "child" => Axis::Child,
                    "descendant" => Axis::Descendant,
                    "parent" => Axis::Parent,
                    "ancestor" => Axis::Ancestor,
                    "following-sibling" => Axis::FollowingSibling,
                    "preceding-sibling" => Axis::PrecedingSibling,
                    "following" => Axis::Following,
                    "preceding" => Axis::Preceding,
                    "attribute" => Axis::Attribute,
                    "namespace" => Axis::Namespace,
                    "self" => Axis::SelfAxis,
                    "descendant-or-self" => Axis::DescendantOrSelf,
                    "ancestor-or-self" => Axis::AncestorOrSelf,
                    other => return Err(XsltError::new(format!("unknown XPath axis {other}"))),
                };
                if self.eat(&Tok::Star) {
                    NodeTest::AnyName
                } else {
                    self.node_test()?
                }
            } else if matches!(self.peek(), Tok::LParen)
                && matches!(
                    first.as_str(),
                    "node" | "text" | "comment" | "processing-instruction"
                )
            {
                self.next();
                let arg = if matches!(self.peek(), Tok::Literal(_)) {
                    match self.next() {
                        Tok::Literal(s) => Some(s),
                        _ => None,
                    }
                } else {
                    None
                };
                self.expect(&Tok::RParen, ")")?;
                let kind = match first.as_str() {
                    "node" => NodeTypeTest::Node,
                    "text" => NodeTypeTest::Text,
                    "comment" => NodeTypeTest::Comment,
                    _ => NodeTypeTest::ProcessingInstruction,
                };
                NodeTest::NodeType(kind, arg)
            } else if matches!(self.peek(), Tok::Star) && first.ends_with(':') {
                self.next();
                NodeTest::NamespaceWildcard(first.trim_end_matches(':').to_owned())
            } else if first.ends_with(":*") {
                NodeTest::NamespaceWildcard(first.trim_end_matches(":*").to_owned())
            } else {
                NodeTest::LocalOrQName(first)
            }
        };
        self.finish_step(axis, test)
    }
    fn node_test(&mut self) -> Result<NodeTest, XsltError> {
        if self.eat(&Tok::Star) {
            return Ok(NodeTest::AnyName);
        }
        let name = self.name()?;
        if matches!(self.peek(), Tok::LParen)
            && matches!(
                name.as_str(),
                "node" | "text" | "comment" | "processing-instruction"
            )
        {
            self.next();
            let arg = if matches!(self.peek(), Tok::Literal(_)) {
                match self.next() {
                    Tok::Literal(s) => Some(s),
                    _ => None,
                }
            } else {
                None
            };
            self.expect(&Tok::RParen, ")")?;
            let kind = match name.as_str() {
                "node" => NodeTypeTest::Node,
                "text" => NodeTypeTest::Text,
                "comment" => NodeTypeTest::Comment,
                _ => NodeTypeTest::ProcessingInstruction,
            };
            return Ok(NodeTest::NodeType(kind, arg));
        }
        if matches!(self.peek(), Tok::Star) && name.ends_with(':') {
            self.next();
            return Ok(NodeTest::NamespaceWildcard(
                name.trim_end_matches(':').to_owned(),
            ));
        }
        Ok(NodeTest::LocalOrQName(name))
    }
    fn finish_step(&mut self, axis: Axis, test: NodeTest) -> Result<Step, XsltError> {
        let mut predicates = Vec::new();
        while self.eat(&Tok::LBracket) {
            predicates.push(self.with_depth(Self::or_expr)?);
            self.expect(&Tok::RBracket, "]")?;
        }
        Ok(Step {
            axis,
            test,
            predicates,
        })
    }
}

/// Parses an `XPath` expression. Exposed for XSLT pattern/instruction compilation.
pub(crate) fn parse_xpath(input: &str) -> Result<Expr, XsltError> {
    Parser {
        tokens: lex(input)?,
        pos: 0,
        depth: 0,
    }
    .parse()
}

/// `XPath` string-value of any supported node type.
#[must_use]
pub(crate) fn string_value(doc: &XmlDocument, node: XNode) -> String {
    match node {
        XNode::Tree { index, .. } => match doc.node_kind(index) {
            Some(XmlNodeKind::Text) => doc.text(index).unwrap_or("").to_owned(),
            Some(XmlNodeKind::Comment) => doc.comment(index).unwrap_or("").to_owned(),
            Some(XmlNodeKind::ProcessingInstruction) => doc
                .processing_instruction(index)
                .map_or_else(String::new, |(_, data)| data.to_owned()),
            _ => doc.string_value(index),
        },
        XNode::Attribute { owner, index, .. } => doc
            .element(owner)
            .and_then(|e| e.attributes.get(index))
            .map_or_else(String::new, |a| a.value.clone()),
        XNode::Namespace { owner, index, .. } => {
            namespace_node_parts(doc, owner, index).1.to_owned()
        }
    }
}

fn node_sort_key(node: XNode) -> (u32, usize, u8, usize) {
    match node {
        XNode::Tree { doc, index } => (doc, index, 0, 0),
        XNode::Namespace { doc, owner, index } => (doc, owner, 1, index),
        XNode::Attribute { doc, owner, index } => (doc, owner, 2, index),
    }
}
fn sort_dedup(nodes: &mut Vec<XNode>) {
    nodes.sort_by_key(|n| node_sort_key(*n));
    nodes.dedup();
}

fn tree_children(doc: &XmlDocument, node: XNode) -> Vec<XNode> {
    match node {
        XNode::Tree { index: i, .. } => doc
            .children(i)
            .iter()
            .filter(|x| doc.node_kind(**x) != Some(XmlNodeKind::Doctype))
            .map(|x| node.child(*x))
            .collect(),
        _ => Vec::new(),
    }
}
fn tree_descendants(doc: &XmlDocument, node: XNode) -> Vec<XNode> {
    let mut out = Vec::new();
    fn walk(doc: &XmlDocument, node: XNode, out: &mut Vec<XNode>) {
        for child in tree_children(doc, node) {
            out.push(child);
            walk(doc, child, out);
        }
    }
    walk(doc, node, &mut out);
    out
}
fn parent(doc: &XmlDocument, node: XNode) -> Option<XNode> {
    match node {
        XNode::Tree { index: i, .. } => doc.parent(i).map(|parent| node.child(parent)),
        XNode::Attribute { owner, .. } | XNode::Namespace { owner, .. } => {
            doc.element(owner).map(|_| node.child(owner))
        }
    }
}
fn ancestors(doc: &XmlDocument, node: XNode, include_self: bool) -> Vec<XNode> {
    let mut out = Vec::new();
    if include_self {
        out.push(node);
    }
    let mut cur = parent(doc, node);
    while let Some(n) = cur {
        out.push(n);
        cur = parent(doc, n);
    }
    out
}
fn is_ancestor(doc: &XmlDocument, ancestor: XNode, node: XNode) -> bool {
    ancestors(doc, node, false).contains(&ancestor)
}
fn subtree_max(doc: &XmlDocument, node: XNode) -> usize {
    let root = match node {
        XNode::Tree { index: i, .. } => i,
        XNode::Attribute { owner, .. } | XNode::Namespace { owner, .. } => owner,
    };
    tree_descendants(doc, node.child(root))
        .iter()
        .fold(root, |max, n| {
            max.max(match n {
                XNode::Tree { index: i, .. } => *i,
                _ => root,
            })
        })
}
fn siblings(doc: &XmlDocument, node: XNode, following: bool) -> Vec<XNode> {
    let XNode::Tree { index, .. } = node else {
        return Vec::new();
    };
    let Some(p) = doc.parent(index) else {
        return Vec::new();
    };
    let children = doc.children(p);
    let Some(pos) = children.iter().position(|x| *x == index) else {
        return Vec::new();
    };
    if following {
        children[pos + 1..].iter().map(|x| node.child(*x)).collect()
    } else {
        children[..pos]
            .iter()
            .rev()
            .map(|x| node.child(*x))
            .collect()
    }
}
fn all_tree_nodes(doc: &XmlDocument, origin: XNode) -> Vec<XNode> {
    (0..doc.node_count())
        .map(|index| origin.child(index))
        .collect()
}

fn axis_nodes(doc: &XmlDocument, node: XNode, axis: Axis) -> Vec<XNode> {
    match axis {
        Axis::Child => tree_children(doc, node),
        Axis::Descendant => tree_descendants(doc, node),
        Axis::Parent => parent(doc, node).into_iter().collect(),
        Axis::Ancestor => ancestors(doc, node, false),
        Axis::FollowingSibling => siblings(doc, node, true),
        Axis::PrecedingSibling => siblings(doc, node, false),
        Axis::Following => {
            let end = subtree_max(doc, node);
            all_tree_nodes(doc, node)
                .into_iter()
                .filter(|n| matches!(n, XNode::Tree { index: i, .. } if *i > end))
                .collect()
        }
        Axis::Preceding => {
            let start = match node {
                XNode::Tree { index: i, .. } => i,
                XNode::Attribute { owner, .. } | XNode::Namespace { owner, .. } => owner,
            };
            all_tree_nodes(doc, node)
                .into_iter()
                .filter(|n| {
                    matches!(n, XNode::Tree { index: i, .. } if *i < start)
                        && !is_ancestor(doc, *n, node)
                })
                .rev()
                .collect()
        }
        Axis::Attribute => match node {
            XNode::Tree { index: owner, .. } => doc.element(owner).map_or_else(Vec::new, |e| {
                (0..e.attributes.len())
                    .map(|index| node.attribute_in(owner, index))
                    .collect()
            }),
            _ => Vec::new(),
        },
        Axis::Namespace => match node {
            XNode::Tree { index: owner, .. } if doc.element(owner).is_some() => {
                let mut chain = vec![owner];
                let mut cur = doc.parent(owner);
                while let Some(p) = cur {
                    chain.push(p);
                    cur = doc.parent(p);
                }
                let mut seen = std::collections::BTreeSet::new();
                let mut out = Vec::new();
                for element in chain {
                    if let Some(e) = doc.element(element) {
                        for (index, (prefix, uri)) in e.namespace_declarations.iter().enumerate() {
                            // Spec: XPath 1.0 §5.4. An empty default-namespace declaration removes
                            // the default namespace and does not create a namespace node.
                            if prefix.is_none() && uri.is_none() {
                                seen.insert(None);
                                continue;
                            }
                            if seen.insert(prefix.clone()) {
                                out.push(node.namespace_in(element, index));
                            }
                        }
                    }
                }
                if seen.insert(Some("xml".to_owned())) {
                    out.push(node.namespace_in(owner, IMPLICIT_XML_NAMESPACE_INDEX));
                }
                out
            }
            _ => Vec::new(),
        },
        Axis::SelfAxis => vec![node],
        Axis::DescendantOrSelf => {
            let mut x = vec![node];
            x.extend(tree_descendants(doc, node));
            x
        }
        Axis::AncestorOrSelf => ancestors(doc, node, true),
    }
}

fn qname_parts(name: &str) -> (Option<&str>, &str) {
    name.split_once(':')
        .map_or((None, name), |(p, l)| (Some(p), l))
}
fn expanded_name_matches(
    doc: &XmlDocument,
    node: XNode,
    test: &str,
    namespaces: &BTreeMap<String, String>,
) -> bool {
    let (prefix, local) = qname_parts(test);
    let (namespace, _node_prefix, node_local) = match node {
        XNode::Tree { index: i, .. } => doc.element(i).map_or((None, None, ""), |e| {
            (
                e.name.namespace.as_deref(),
                e.name.prefix.as_deref(),
                e.name.local.as_str(),
            )
        }),
        XNode::Attribute { owner, index, .. } => doc
            .element(owner)
            .and_then(|e| e.attributes.get(index))
            .map_or((None, None, ""), |a| {
                (
                    a.name.namespace.as_deref(),
                    a.name.prefix.as_deref(),
                    a.name.local.as_str(),
                )
            }),
        XNode::Namespace { owner, index, .. } => {
            return namespace_node_parts(doc, owner, index).0.unwrap_or("") == test;
        }
    };
    if local != node_local {
        return false;
    }
    let Some(prefix) = prefix else {
        // XPath 1.0 expanded names do not use the default namespace for unprefixed node
        // tests. An unprefixed QName matches only nodes in no namespace, regardless of
        // whether the source element happened to use a prefix lexically.
        return namespace.is_none();
    };
    let expected_ns = namespaces
        .get(prefix)
        .map(String::as_str)
        .or(if prefix == "xml" {
            Some("http://www.w3.org/XML/1998/namespace")
        } else {
            None
        });
    expected_ns.is_some_and(|expected| Some(expected) == namespace)
}

/// Spec: `XPath` 1.0 §2.3. Name tests match only the axis principal node type: element on every
/// axis except `attribute` and `namespace`.
fn principal_node_matches(doc: &XmlDocument, node: XNode, axis: Axis) -> bool {
    match axis {
        Axis::Attribute => matches!(node, XNode::Attribute { .. }),
        Axis::Namespace => matches!(node, XNode::Namespace { .. }),
        _ => matches!(node, XNode::Tree { index: i, .. } if doc.element(i).is_some()),
    }
}

fn node_test_matches(
    doc: &XmlDocument,
    node: XNode,
    test: &NodeTest,
    namespaces: &BTreeMap<String, String>,
    axis: Axis,
) -> bool {
    let name_test = matches!(
        test,
        NodeTest::AnyName | NodeTest::LocalOrQName(_) | NodeTest::NamespaceWildcard(_)
    );
    if name_test && !principal_node_matches(doc, node, axis) {
        return false;
    }
    match test {
        NodeTest::AnyName => true,
        NodeTest::LocalOrQName(name) => expanded_name_matches(doc, node, name, namespaces),
        NodeTest::NamespaceWildcard(prefix) => {
            let expected = namespaces.get(prefix).map(String::as_str);
            let (ns, _) = match node {
                XNode::Tree { index: i, .. } => doc.element(i).map_or((None, None), |e| {
                    (e.name.namespace.as_deref(), e.name.prefix.as_deref())
                }),
                XNode::Attribute { owner, index, .. } => doc
                    .element(owner)
                    .and_then(|e| e.attributes.get(index))
                    .map_or((None, None), |a| {
                        (a.name.namespace.as_deref(), a.name.prefix.as_deref())
                    }),
                XNode::Namespace { .. } => (None, None),
            };
            expected.is_some_and(|uri| Some(uri) == ns)
        }
        NodeTest::NodeType(kind, literal) => match kind {
            NodeTypeTest::Node => true,
            NodeTypeTest::Text => {
                matches!(node, XNode::Tree { index: i, .. } if doc.node_kind(i) == Some(XmlNodeKind::Text))
            }
            NodeTypeTest::Comment => {
                matches!(node, XNode::Tree { index: i, .. } if doc.node_kind(i) == Some(XmlNodeKind::Comment))
            }
            NodeTypeTest::ProcessingInstruction => match node {
                XNode::Tree { index: i, .. } => {
                    doc.processing_instruction(i).is_some_and(|(target, _)| {
                        literal.as_deref().is_none_or(|wanted| wanted == target)
                    })
                }
                _ => false,
            },
        },
    }
}

fn predicate_keeps(value: &XPathValue, position: usize) -> bool {
    match value {
        XPathValue::Number(n) => *n == (position as f64),
        other => other.boolean(),
    }
}

/// Spec: `XPath` 1.0 §2.4. `nodes` is already in axis order (document order for a forward axis,
/// reverse document order for a reverse axis). Each predicate sees the node-set left by the
/// previous predicate.
fn filter_nodes(
    mut nodes: Vec<XNode>,
    predicates: &[Expr],
    ctx: &XPathContext<'_, '_>,
    depth: usize,
) -> Result<Vec<XNode>, XsltError> {
    for predicate in predicates {
        if depth + 1 >= crate::STACK_PROTECTION_LIMIT {
            return Err(XsltError::new("XPath stack protection limit exceeded"));
        }
        let size = nodes.len();
        let mut filtered = Vec::new();
        for (index, node) in nodes.iter().copied().enumerate() {
            let sub = XPathContext {
                node,
                position: index + 1,
                size,
                ..ctx.clone()
            };
            if predicate_keeps(&eval_expr(predicate, &sub, depth + 1)?, index + 1) {
                filtered.push(node);
            }
        }
        nodes = filtered;
    }
    Ok(nodes)
}

fn eval_step(
    step: &Step,
    ctx: &XPathContext<'_, '_>,
    input: Vec<XNode>,
    depth: usize,
) -> Result<Vec<XNode>, XsltError> {
    if depth >= crate::STACK_PROTECTION_LIMIT {
        return Err(XsltError::new("XPath stack protection limit exceeded"));
    }
    // Spec: XPath 1.0 §2.1 and §2.4. Predicates apply to each context node's axis node-set
    // before the results are unioned. `//x[1]` is therefore the first `x` child of every node,
    // not the first `x` in the document.
    let mut selected = Vec::new();
    for node in input {
        let doc = ctx.docs.get(node.doc_id());
        let matched = axis_nodes(&doc, node, step.axis)
            .into_iter()
            .filter(|candidate| {
                node_test_matches(&doc, *candidate, &step.test, ctx.namespaces, step.axis)
            })
            .collect();
        selected.extend(filter_nodes(matched, &step.predicates, ctx, depth)?);
    }
    sort_dedup(&mut selected);
    Ok(selected)
}

fn eval_path(
    base: Option<&Expr>,
    absolute: bool,
    steps: &[Step],
    ctx: &XPathContext<'_, '_>,
    depth: usize,
) -> Result<XPathValue, XsltError> {
    if depth >= crate::STACK_PROTECTION_LIMIT {
        return Err(XsltError::new("XPath stack protection limit exceeded"));
    }
    let mut nodes = if absolute {
        vec![XNode::at(ctx.node.doc_id(), 0)]
    } else if let Some(base) = base {
        match eval_expr(base, ctx, depth + 1)? {
            XPathValue::Nodes(nodes) => nodes,
            _ => return Err(XsltError::new("path base is not a node-set")),
        }
    } else {
        vec![ctx.node]
    };
    for step in steps {
        nodes = eval_step(step, ctx, nodes, depth + 1)?;
    }
    sort_dedup(&mut nodes);
    Ok(XPathValue::Nodes(nodes))
}

/// Spec: `XPath` 1.0 §3.4 (IEEE-754 numeric equality: `-0.0 = 0.0` is true, `NaN = NaN` is false).
fn node_string(docs: &DocSet<'_>, node: XNode) -> String {
    string_value(&docs.get(node.doc_id()), node)
}

fn primitive_eq(left: &XPathValue, right: &XPathValue, docs: &DocSet<'_>) -> bool {
    match (left, right) {
        (XPathValue::Boolean(_), _) | (_, XPathValue::Boolean(_)) => {
            left.boolean() == right.boolean()
        }
        (XPathValue::Number(_), _) | (_, XPathValue::Number(_)) => {
            left.number(docs) == right.number(docs)
        }
        _ => left.string(docs) == right.string(docs),
    }
}
fn compare(op: BinaryOp, left: &XPathValue, right: &XPathValue, docs: &DocSet<'_>) -> bool {
    // Spec: XPath 1.0 §3.4 — comparing a node-set and a boolean converts the node-set to boolean.
    if (matches!(left, XPathValue::Nodes(_)) && matches!(right, XPathValue::Boolean(_)))
        || (matches!(left, XPathValue::Boolean(_)) && matches!(right, XPathValue::Nodes(_)))
    {
        return compare_primitive(op, left, right, docs);
    }
    if let (XPathValue::Nodes(a), XPathValue::Nodes(b)) = (left, right) {
        return a.iter().any(|x| {
            b.iter().any(|y| {
                let xs = XPathValue::String(node_string(docs, *x));
                let ys = XPathValue::String(node_string(docs, *y));
                compare_primitive(op, &xs, &ys, docs)
            })
        });
    }
    if let XPathValue::Nodes(nodes) = left {
        return nodes.iter().any(|n| {
            compare_primitive(op, &XPathValue::String(node_string(docs, *n)), right, docs)
        });
    }
    if let XPathValue::Nodes(nodes) = right {
        return nodes.iter().any(|n| {
            compare_primitive(op, left, &XPathValue::String(node_string(docs, *n)), docs)
        });
    }
    compare_primitive(op, left, right, docs)
}
fn compare_primitive(
    op: BinaryOp,
    left: &XPathValue,
    right: &XPathValue,
    docs: &DocSet<'_>,
) -> bool {
    match op {
        BinaryOp::Eq => primitive_eq(left, right, docs),
        BinaryOp::Ne => !primitive_eq(left, right, docs),
        BinaryOp::Lt => left.number(docs) < right.number(docs),
        BinaryOp::Le => left.number(docs) <= right.number(docs),
        BinaryOp::Gt => left.number(docs) > right.number(docs),
        BinaryOp::Ge => left.number(docs) >= right.number(docs),
        _ => false,
    }
}

fn eval_expr(
    expr: &Expr,
    ctx: &XPathContext<'_, '_>,
    depth: usize,
) -> Result<XPathValue, XsltError> {
    if depth >= crate::STACK_PROTECTION_LIMIT || ae_base::stack::exhausted() {
        return Err(XsltError::new("XPath stack protection limit exceeded"));
    }
    match expr {
        Expr::Literal(s) => Ok(XPathValue::String(s.clone())),
        Expr::Number(n) => Ok(XPathValue::Number(*n)),
        Expr::Variable(name) => {
            if let Some(value) = ctx.variables.get(name) {
                return Ok(value.clone());
            }
            if let Some(lookup) = ctx.global_lookup
                && let Some(value) = lookup.resolve(name)?
            {
                return Ok(value);
            }
            Err(XsltError::new(format!("undefined XPath variable ${name}")))
        }
        Expr::Unary(inner) => Ok(XPathValue::Number(
            -eval_expr(inner, ctx, depth + 1)?.number(ctx.docs),
        )),
        Expr::Path {
            base,
            absolute,
            steps,
        } => eval_path(base.as_deref(), *absolute, steps, ctx, depth + 1),
        Expr::Filter { base, predicates } => {
            let XPathValue::Nodes(mut nodes) = eval_expr(base, ctx, depth + 1)? else {
                return Err(XsltError::new("filter expression requires a node-set"));
            };
            sort_dedup(&mut nodes);
            Ok(XPathValue::Nodes(filter_nodes(
                nodes, predicates, ctx, depth,
            )?))
        }
        Expr::Binary(left, op, right) => match op {
            BinaryOp::Or => Ok(XPathValue::Boolean(
                eval_expr(left, ctx, depth + 1)?.boolean()
                    || eval_expr(right, ctx, depth + 1)?.boolean(),
            )),
            BinaryOp::And => Ok(XPathValue::Boolean(
                eval_expr(left, ctx, depth + 1)?.boolean()
                    && eval_expr(right, ctx, depth + 1)?.boolean(),
            )),
            BinaryOp::Union => {
                let XPathValue::Nodes(mut a) = eval_expr(left, ctx, depth + 1)? else {
                    return Err(XsltError::new("union operand is not a node-set"));
                };
                let XPathValue::Nodes(mut b) = eval_expr(right, ctx, depth + 1)? else {
                    return Err(XsltError::new("union operand is not a node-set"));
                };
                a.append(&mut b);
                sort_dedup(&mut a);
                Ok(XPathValue::Nodes(a))
            }
            BinaryOp::Eq
            | BinaryOp::Ne
            | BinaryOp::Lt
            | BinaryOp::Le
            | BinaryOp::Gt
            | BinaryOp::Ge => {
                let l = eval_expr(left, ctx, depth + 1)?;
                let r = eval_expr(right, ctx, depth + 1)?;
                Ok(XPathValue::Boolean(compare(*op, &l, &r, ctx.docs)))
            }
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod => {
                let a = eval_expr(left, ctx, depth + 1)?.number(ctx.docs);
                let b = eval_expr(right, ctx, depth + 1)?.number(ctx.docs);
                Ok(XPathValue::Number(match op {
                    BinaryOp::Add => a + b,
                    BinaryOp::Sub => a - b,
                    BinaryOp::Mul => a * b,
                    BinaryOp::Div => a / b,
                    _ => a % b,
                }))
            }
        },
        Expr::Call(name, args) => eval_function(name, args, ctx, depth + 1),
    }
}

fn eval_function(
    name: &str,
    args: &[Expr],
    ctx: &XPathContext<'_, '_>,
    depth: usize,
) -> Result<XPathValue, XsltError> {
    if depth >= crate::STACK_PROTECTION_LIMIT {
        return Err(XsltError::new("XPath stack protection limit exceeded"));
    }
    let values = args
        .iter()
        .map(|arg| eval_expr(arg, ctx, depth + 1))
        .collect::<Result<Vec<_>, _>>()?;
    let arity = |n: usize| -> Result<(), XsltError> {
        if values.len() == n {
            Ok(())
        } else {
            Err(XsltError::new(format!("wrong arity for {name}()")))
        }
    };
    match name {
        "last" => {
            arity(0)?;
            Ok(XPathValue::Number(ctx.size as f64))
        }
        "position" => {
            arity(0)?;
            Ok(XPathValue::Number(ctx.position as f64))
        }
        "count" => {
            arity(1)?;
            Ok(XPathValue::Number(match &values[0] {
                XPathValue::Nodes(n) => n.len() as f64,
                _ => return Err(XsltError::new("count() requires a node-set")),
            }))
        }
        "id" => {
            arity(1)?;
            let wanted: std::collections::BTreeSet<String> = match &values[0] {
                XPathValue::Nodes(nodes) => nodes
                    .iter()
                    .flat_map(|n| {
                        node_string(ctx.docs, *n)
                            .split_whitespace()
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    })
                    .collect(),
                v => v
                    .string(ctx.docs)
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect(),
            };
            let mut out = Vec::new();
            for index in 0..ctx.doc().node_count() {
                if let Some(e) = ctx.doc().element(index) {
                    let matched = e.attributes.iter().any(|a| {
                        wanted.contains(&a.value)
                            && a.name.local == "id"
                            && (a.name.namespace.is_none()
                                || a.name.namespace.as_deref()
                                    == Some("http://www.w3.org/XML/1998/namespace"))
                    });
                    if matched {
                        out.push(XNode::at(ctx.node.doc_id(), index));
                    }
                }
            }
            Ok(XPathValue::Nodes(out))
        }
        "local-name" | "namespace-uri" | "name" => {
            if values.len() > 1 {
                return Err(XsltError::new(format!("wrong arity for {name}()")));
            }
            let node = if values.is_empty() {
                Some(ctx.node)
            } else if let XPathValue::Nodes(n) = &values[0] {
                n.first().copied()
            } else {
                return Err(XsltError::new(format!("{name}() requires a node-set")));
            };
            let result = node.map_or_else(String::new, |n| {
                let doc = ctx.docs.get(n.doc_id());
                let (prefix, local, uri) = match n {
                    XNode::Tree { index: i, .. } => {
                        if let Some((target, _)) = doc.processing_instruction(i) {
                            (None, target, None)
                        } else {
                            doc.element(i).map_or((None, "", None), |e| {
                                (
                                    e.name.prefix.as_deref(),
                                    e.name.local.as_str(),
                                    e.name.namespace.as_deref(),
                                )
                            })
                        }
                    }
                    XNode::Attribute { owner, index, .. } => doc
                        .element(owner)
                        .and_then(|e| e.attributes.get(index))
                        .map_or((None, "", None), |a| {
                            (
                                a.name.prefix.as_deref(),
                                a.name.local.as_str(),
                                a.name.namespace.as_deref(),
                            )
                        }),
                    XNode::Namespace { owner, index, .. } => {
                        // Spec: XPath 1.0 §4.1. A namespace node's expanded-name uses the prefix as
                        // its local part and has an empty namespace URI. `name()` is that prefix.
                        let prefix = namespace_node_parts(&doc, owner, index).0.unwrap_or("");
                        return match name {
                            "namespace-uri" => String::new(),
                            _ => prefix.to_owned(),
                        };
                    }
                };
                match name {
                    "local-name" => local.to_owned(),
                    "namespace-uri" => uri.unwrap_or("").to_owned(),
                    _ => prefix.map_or_else(|| local.to_owned(), |p| format!("{p}:{local}")),
                }
            });
            Ok(XPathValue::String(result))
        }
        "string" => {
            arity(usize::from(!values.is_empty()))?;
            Ok(XPathValue::String(values.first().map_or_else(
                || node_string(ctx.docs, ctx.node),
                |v| v.string(ctx.docs),
            )))
        }
        "concat" => {
            if values.len() < 2 {
                return Err(XsltError::new("wrong arity for concat()"));
            }
            Ok(XPathValue::String(
                values.iter().map(|v| v.string(ctx.docs)).collect(),
            ))
        }
        "starts-with" => {
            arity(2)?;
            Ok(XPathValue::Boolean(
                values[0]
                    .string(ctx.docs)
                    .starts_with(&values[1].string(ctx.docs)),
            ))
        }
        "contains" => {
            arity(2)?;
            Ok(XPathValue::Boolean(
                values[0]
                    .string(ctx.docs)
                    .contains(&values[1].string(ctx.docs)),
            ))
        }
        "substring-before" => {
            arity(2)?;
            let a = values[0].string(ctx.docs);
            let b = values[1].string(ctx.docs);
            Ok(XPathValue::String(
                a.find(&b).map_or_else(String::new, |p| a[..p].to_owned()),
            ))
        }
        "substring-after" => {
            arity(2)?;
            let a = values[0].string(ctx.docs);
            let b = values[1].string(ctx.docs);
            Ok(XPathValue::String(
                a.find(&b)
                    .map_or_else(String::new, |p| a[p + b.len()..].to_owned()),
            ))
        }
        "substring" => {
            if values.len() < 2 || values.len() > 3 {
                return Err(XsltError::new("wrong arity for substring()"));
            }
            let s: Vec<char> = values[0].string(ctx.docs).chars().collect();
            let start = xpath_round(values[1].number(ctx.docs));
            let end = values
                .get(2)
                .map_or(f64::INFINITY, |v| start + xpath_round(v.number(ctx.docs)));
            let mut out = String::new();
            for (index, ch) in s.iter().enumerate() {
                let position = (index + 1) as f64;
                if position >= start && position < end {
                    out.push(*ch);
                }
            }
            Ok(XPathValue::String(out))
        }
        "string-length" => {
            if values.len() > 1 {
                return Err(XsltError::new("wrong arity for string-length()"));
            }
            let length = values
                .first()
                .map_or_else(|| node_string(ctx.docs, ctx.node), |v| v.string(ctx.docs))
                .chars()
                .count();
            Ok(XPathValue::Number(length as f64))
        }
        "normalize-space" => {
            if values.len() > 1 {
                return Err(XsltError::new("wrong arity for normalize-space()"));
            }
            Ok(XPathValue::String(normalize_xml_space(
                &values
                    .first()
                    .map_or_else(|| node_string(ctx.docs, ctx.node), |v| v.string(ctx.docs)),
            )))
        }
        "translate" => {
            arity(3)?;
            let input = values[0].string(ctx.docs);
            let from: Vec<char> = values[1].string(ctx.docs).chars().collect();
            let to: Vec<char> = values[2].string(ctx.docs).chars().collect();
            let mut out = String::new();
            'chars: for ch in input.chars() {
                for (i, f) in from.iter().enumerate() {
                    if ch == *f {
                        if let Some(t) = to.get(i) {
                            out.push(*t);
                        }
                        continue 'chars;
                    }
                }
                out.push(ch);
            }
            Ok(XPathValue::String(out))
        }
        "boolean" => {
            arity(1)?;
            Ok(XPathValue::Boolean(values[0].boolean()))
        }
        "not" => {
            arity(1)?;
            Ok(XPathValue::Boolean(!values[0].boolean()))
        }
        "true" => {
            arity(0)?;
            Ok(XPathValue::Boolean(true))
        }
        "false" => {
            arity(0)?;
            Ok(XPathValue::Boolean(false))
        }
        "lang" => {
            arity(1)?;
            let wanted = values[0].string(ctx.docs).to_ascii_lowercase();
            let doc = ctx.doc();
            for node in ancestors(&doc, ctx.node, true) {
                if let XNode::Tree { index: i, .. } = node
                    && let Some(lang) =
                        doc.attribute(i, Some("http://www.w3.org/XML/1998/namespace"), "lang")
                {
                    let lang = lang.to_ascii_lowercase();
                    return Ok(XPathValue::Boolean(
                        lang == wanted
                            || lang
                                .strip_prefix(&wanted)
                                .is_some_and(|x| x.starts_with('-')),
                    ));
                }
            }
            Ok(XPathValue::Boolean(false))
        }
        "number" => {
            if values.len() > 1 {
                return Err(XsltError::new("wrong arity for number()"));
            }
            Ok(XPathValue::Number(values.first().map_or_else(
                || xpath_parse_number(&node_string(ctx.docs, ctx.node)),
                |v| v.number(ctx.docs),
            )))
        }
        "sum" => {
            arity(1)?;
            let XPathValue::Nodes(nodes) = &values[0] else {
                return Err(XsltError::new("sum() requires a node-set"));
            };
            Ok(XPathValue::Number(
                nodes
                    .iter()
                    .map(|n| xpath_parse_number(&node_string(ctx.docs, *n)))
                    .sum(),
            ))
        }
        "floor" => {
            arity(1)?;
            Ok(XPathValue::Number(values[0].number(ctx.docs).floor()))
        }
        "ceiling" => {
            arity(1)?;
            Ok(XPathValue::Number(values[0].number(ctx.docs).ceil()))
        }
        "round" => {
            arity(1)?;
            let n = values[0].number(ctx.docs);
            Ok(XPathValue::Number(xpath_round(n)))
        }
        "key" => {
            arity(2)?;
            // Spec: XSLT 1.0 §12.2. The name is a QName expanded per §2.4; the result is in
            // the context node's document, not necessarily the primary source document.
            let name_key = decimal_format_key(&values[0].string(ctx.docs), ctx.namespaces)?;
            let key_values: Vec<String> = match &values[1] {
                XPathValue::Nodes(nodes) => {
                    nodes.iter().map(|n| node_string(ctx.docs, *n)).collect()
                }
                value => vec![value.string(ctx.docs)],
            };
            let mut out = match ctx.key_lookup {
                Some(keys) => keys.lookup(
                    ctx.docs,
                    ctx.node.doc_id(),
                    &name_key,
                    &key_values,
                    ctx.variables,
                )?,
                None => Vec::new(),
            };
            sort_dedup(&mut out);
            Ok(XPathValue::Nodes(out))
        }
        "current" => {
            // Spec: XSLT 1.0 §12.4. `current()` is the outermost context node, not the
            // predicate context node.
            arity(0)?;
            Ok(XPathValue::Nodes(vec![ctx.current]))
        }
        "generate-id" => generate_id(ctx, &values),
        "system-property" => system_property(ctx, &values),
        "element-available" => element_available(ctx, &values),
        "function-available" => function_available(ctx, &values),
        "format-number" => format_number_call(ctx, &values),
        "document" => document_function(ctx, &values),
        "unparsed-entity-uri" => unparsed_entity_uri(ctx, &values),
        _ => Err(XsltError::new(format!(
            "unsupported XPath function {name}()"
        ))),
    }
}

fn generate_id(ctx: &XPathContext<'_, '_>, values: &[XPathValue]) -> Result<XPathValue, XsltError> {
    if values.len() > 1 {
        return Err(XsltError::new("wrong arity for generate-id()"));
    }
    // Spec: XSLT 1.0 §12.4. The id is an XML Name, stable for a node in this transform.
    let node = if values.is_empty() {
        Some(ctx.node)
    } else if let XPathValue::Nodes(nodes) = &values[0] {
        nodes
            .iter()
            .copied()
            .min_by_key(|node| node_sort_key(*node))
    } else {
        return Err(XsltError::new("generate-id() requires a node-set"));
    };
    let Some(node) = node else {
        return Ok(XPathValue::String(String::new()));
    };
    let id = match node {
        XNode::Tree { doc, index } => format!("n{doc}d{index}"),
        XNode::Attribute { doc, owner, index } => format!("a{doc}d{owner}x{index}"),
        XNode::Namespace { doc, owner, index } => format!("s{doc}d{owner}x{index}"),
    };
    Ok(XPathValue::String(id))
}

fn system_property(
    ctx: &XPathContext<'_, '_>,
    values: &[XPathValue],
) -> Result<XPathValue, XsltError> {
    if values.len() != 1 {
        return Err(XsltError::new("wrong arity for system-property()"));
    }
    // Spec: XSLT 1.0 §12.4. `xsl:version` is the number 1.0. Unknown properties are empty.
    let (uri, local) = expand_function_qname(&values[0].string(ctx.docs), ctx.namespaces)?;
    if uri.as_deref() == Some(XSLT_NAMESPACE) {
        return Ok(match local.as_str() {
            "version" => XPathValue::Number(1.0),
            "vendor" => XPathValue::String("Aux Engine".to_owned()),
            "vendor-url" => XPathValue::String("urn:aux-engine:xslt".to_owned()),
            _ => XPathValue::String(String::new()),
        });
    }
    Ok(XPathValue::String(String::new()))
}

fn element_available(
    ctx: &XPathContext<'_, '_>,
    values: &[XPathValue],
) -> Result<XPathValue, XsltError> {
    if values.len() != 1 {
        return Err(XsltError::new("wrong arity for element-available()"));
    }
    // Spec: XSLT 1.0 §15. A null namespace is never an instruction. Extension elements
    // are unavailable. Top-level elements and non-instructions stay unavailable.
    let (uri, local) = expand_function_qname(&values[0].string(ctx.docs), ctx.namespaces)?;
    let available = uri.as_deref() == Some(XSLT_NAMESPACE) && xslt_instruction_implemented(&local);
    Ok(XPathValue::Boolean(available))
}

fn function_available(
    ctx: &XPathContext<'_, '_>,
    values: &[XPathValue],
) -> Result<XPathValue, XsltError> {
    if values.len() != 1 {
        return Err(XsltError::new("wrong arity for function-available()"));
    }
    // Spec: XSLT 1.0 §14.2. Unprefixed names are the core and XSLT function library.
    // A prefixed name, including `xsl:format-number`, is an extension function.
    let (uri, local) = expand_function_qname(&values[0].string(ctx.docs), ctx.namespaces)?;
    let available = uri.is_none() && xpath_function_implemented(&local);
    Ok(XPathValue::Boolean(available))
}

fn format_number_call(
    ctx: &XPathContext<'_, '_>,
    values: &[XPathValue],
) -> Result<XPathValue, XsltError> {
    if values.len() != 2 && values.len() != 3 {
        return Err(XsltError::new("wrong arity for format-number()"));
    }
    let number = values[0].number(ctx.docs);
    let pattern = values[1].string(ctx.docs);
    let format = if values.len() == 2 {
        ctx.decimal_formats
            .get("")
            .unwrap_or_else(|| default_decimal_format())
    } else {
        let key = decimal_format_key(&values[2].string(ctx.docs), ctx.namespaces)?;
        ctx.decimal_formats.get(&key).ok_or_else(|| {
            XsltError::new(format!(
                "unknown decimal format {}",
                values[2].string(ctx.docs)
            ))
        })?
    };
    Ok(XPathValue::String(format_number(number, &pattern, format)?))
}

fn xslt_instruction_implemented(local: &str) -> bool {
    matches!(
        local,
        "apply-imports"
            | "apply-templates"
            | "call-template"
            | "attribute"
            | "choose"
            | "comment"
            | "copy"
            | "copy-of"
            | "element"
            | "fallback"
            | "for-each"
            | "if"
            | "message"
            | "number"
            | "processing-instruction"
            | "text"
            | "value-of"
            | "variable"
    )
}

fn xpath_function_implemented(local: &str) -> bool {
    matches!(
        local,
        "last"
            | "position"
            | "count"
            | "id"
            | "local-name"
            | "namespace-uri"
            | "name"
            | "string"
            | "concat"
            | "starts-with"
            | "contains"
            | "substring-before"
            | "substring-after"
            | "substring"
            | "string-length"
            | "normalize-space"
            | "translate"
            | "boolean"
            | "not"
            | "true"
            | "false"
            | "lang"
            | "number"
            | "sum"
            | "floor"
            | "ceiling"
            | "round"
            | "key"
            | "current"
            | "document"
            | "generate-id"
            | "system-property"
            | "element-available"
            | "function-available"
            | "format-number"
            | "unparsed-entity-uri"
    )
}

fn document_function(
    ctx: &XPathContext<'_, '_>,
    values: &[XPathValue],
) -> Result<XPathValue, XsltError> {
    if values.is_empty() || values.len() > 2 {
        return Err(XsltError::new("wrong arity for document()"));
    }
    // Spec: XSLT 1.0 §12.1. The second argument, when present, is the base node-set.
    let explicit = if values.len() == 2 {
        let XPathValue::Nodes(nodes) = &values[1] else {
            return Err(XsltError::new(
                "document() second argument must be a node-set",
            ));
        };
        Some(nodes.as_slice())
    } else {
        None
    };
    match &values[0] {
        XPathValue::Nodes(nodes) => {
            let mut out = Vec::new();
            for node in nodes {
                let uri = node_string(ctx.docs, *node);
                let roots = if let Some(bases) = explicit {
                    document_roots(ctx, &uri, Some(bases))?
                } else {
                    document_roots(ctx, &uri, Some(std::slice::from_ref(node)))?
                };
                out.extend(roots);
            }
            sort_dedup(&mut out);
            Ok(XPathValue::Nodes(out))
        }
        other => Ok(XPathValue::Nodes(document_roots(
            ctx,
            &other.string(ctx.docs),
            explicit,
        )?)),
    }
}

/// Resolves one URI reference. An empty reference is the base document itself.
/// A fragment identifier is an error: the loader returns a whole document.
fn document_roots(
    ctx: &XPathContext<'_, '_>,
    uri: &str,
    base_nodes: Option<&[XNode]>,
) -> Result<Vec<XNode>, XsltError> {
    if uri.contains('#') {
        return Err(XsltError::new(
            "document() fragment identifier cannot be resolved",
        ));
    }
    if uri.is_empty() {
        let root = if let Some(nodes) = base_nodes {
            let Some(base) = nodes
                .iter()
                .copied()
                .min_by_key(|node| node_sort_key(*node))
            else {
                return Err(XsltError::new("document() base node-set is empty"));
            };
            XNode::at(base.doc_id(), 0)
        } else {
            let id = ctx
                .docs
                .stylesheet_id()
                .ok_or_else(|| XsltError::new("document() has no stylesheet"))?;
            XNode::at(id, 0)
        };
        return Ok(vec![root]);
    }
    let base = if let Some(nodes) = base_nodes {
        let Some(node) = nodes
            .iter()
            .copied()
            .min_by_key(|node| node_sort_key(*node))
        else {
            return Err(XsltError::new("document() base node-set is empty"));
        };
        let tree_index = match node {
            XNode::Tree { index, .. } => index,
            XNode::Attribute { owner, .. } | XNode::Namespace { owner, .. } => owner,
        };
        ctx.docs.base_of(node.doc_id(), tree_index)
    } else {
        ctx.module_base.to_owned()
    };
    let id = ctx.docs.load(uri, &base)?;
    Ok(vec![XNode::at(id, 0)])
}

fn unparsed_entity_uri(
    ctx: &XPathContext<'_, '_>,
    values: &[XPathValue],
) -> Result<XPathValue, XsltError> {
    if values.len() != 1 {
        return Err(XsltError::new("wrong arity for unparsed-entity-uri()"));
    }
    // Spec: XSLT 1.0 §12.4 and XML 1.0 unparsed entities. The value is the system
    // identifier recorded for the context node's document. An absent name is empty.
    let name = values[0].string(ctx.docs);
    let uri = ctx
        .doc()
        .unparsed_entity_uri(&name)
        .unwrap_or("")
        .to_owned();
    Ok(XPathValue::String(uri))
}

/// Expands a function or property `QName`. Unprefixed names have no namespace.
fn expand_function_qname(
    qname: &str,
    namespaces: &BTreeMap<String, String>,
) -> Result<(Option<String>, String), XsltError> {
    let (prefix, local) = crate::split_valid_qname(qname)
        .map_err(|_| XsltError::new(format!("invalid QName {qname:?}")))?;
    let uri = prefix
        .map(|prefix| {
            namespaces
                .get(prefix)
                .cloned()
                .ok_or_else(|| XsltError::new(format!("unbound namespace prefix {prefix}")))
        })
        .transpose()?;
    Ok((uri, local.to_owned()))
}

pub(crate) fn decimal_format_key(
    qname: &str,
    namespaces: &BTreeMap<String, String>,
) -> Result<String, XsltError> {
    let (uri, local) = expand_function_qname(qname, namespaces)?;
    Ok(format!("{}\u{0}{local}", uri.unwrap_or_default()))
}

fn is_descendant_or_self_node_step(step: &Step) -> bool {
    step.axis == Axis::DescendantOrSelf
        && matches!(step.test, NodeTest::NodeType(NodeTypeTest::Node, None))
        && step.predicates.is_empty()
}

fn pattern_axis_candidates(
    doc: &XmlDocument,
    node: XNode,
    step: &Step,
    namespaces: &BTreeMap<String, String>,
) -> Vec<XNode> {
    let origin = match step.axis {
        Axis::Attribute => match node {
            XNode::Attribute { owner, .. } => node.child(owner),
            _ => return Vec::new(),
        },
        Axis::Child => parent(doc, node).unwrap_or_else(|| XNode::at(node.doc_id(), 0)),
        _ => return Vec::new(),
    };
    axis_nodes(doc, origin, step.axis)
        .into_iter()
        .filter(|candidate| node_test_matches(doc, *candidate, &step.test, namespaces, step.axis))
        .collect()
}

fn step_pattern_matches(
    step: &Step,
    ctx: &XPathContext<'_, '_>,
    depth: usize,
) -> Result<bool, XsltError> {
    if depth >= crate::STACK_PROTECTION_LIMIT {
        return Err(XsltError::new("XPath stack protection limit exceeded"));
    }
    if !matches!(step.axis, Axis::Child | Axis::Attribute) {
        return Ok(false);
    }
    // Spec: XPath 1.0 §2.4. Each predicate filters the node-set, so a later predicate sees
    // the new proximity positions. `b[2][1]` matches the second `b`.
    let candidates = pattern_axis_candidates(&ctx.doc(), ctx.node, step, ctx.namespaces);
    let filtered = filter_nodes(candidates, &step.predicates, ctx, depth)?;
    Ok(filtered.contains(&ctx.node))
}

fn pattern_chain_matches(
    steps: &[Step],
    index: usize,
    absolute: bool,
    required_roots: Option<&[XNode]>,
    ctx: &XPathContext<'_, '_>,
    depth: usize,
) -> Result<bool, XsltError> {
    if depth >= crate::STACK_PROTECTION_LIMIT {
        return Err(XsltError::new("XPath stack protection limit exceeded"));
    }
    if !step_pattern_matches(&steps[index], ctx, depth + 1)? {
        return Ok(false);
    }
    if index == 0 {
        if let Some(roots) = required_roots {
            return Ok(ctx.parent_of(ctx.node).is_some_and(|p| roots.contains(&p)));
        }
        if !absolute {
            return Ok(true);
        }
        return Ok(ctx.parent_of(ctx.node).is_some_and(XNode::is_root));
    }
    let previous = &steps[index - 1];
    if is_descendant_or_self_node_step(previous) {
        if index == 1 {
            // A leading `//` (or `id(...)/`/`key(...)//`) requires an ancestor matching the root.
            let mut current = ctx.parent_of(ctx.node);
            while let Some(node) = current {
                if let Some(roots) = required_roots {
                    if roots.contains(&node) {
                        return Ok(true);
                    }
                } else if node.is_root() {
                    return Ok(true);
                }
                current = ctx.parent_of(node);
            }
            return Ok(false);
        }
        let mut current = ctx.parent_of(ctx.node);
        while let Some(node) = current {
            let sub = XPathContext {
                node,
                position: 1,
                size: 1,
                ..ctx.clone()
            };
            if pattern_chain_matches(steps, index - 2, absolute, required_roots, &sub, depth + 1)? {
                return Ok(true);
            }
            current = ctx.parent_of(node);
        }
        return Ok(false);
    }
    let Some(parent_node) = ctx.parent_of(ctx.node) else {
        return Ok(false);
    };
    let sub = XPathContext {
        node: parent_node,
        position: 1,
        size: 1,
        ..ctx.clone()
    };
    pattern_chain_matches(steps, index - 1, absolute, required_roots, &sub, depth + 1)
}

fn pattern_expression_matches(
    expr: &Expr,
    ctx: &XPathContext<'_, '_>,
    depth: usize,
) -> Result<bool, XsltError> {
    if depth >= crate::STACK_PROTECTION_LIMIT || ae_base::stack::exhausted() {
        return Err(XsltError::new("XPath stack protection limit exceeded"));
    }
    match expr {
        Expr::Binary(left, BinaryOp::Union, right) => {
            Ok(pattern_expression_matches(left, ctx, depth + 1)?
                || pattern_expression_matches(right, ctx, depth + 1)?)
        }
        Expr::Call(name, _) if matches!(name.as_str(), "id" | "key") => {
            let base_ctx = XPathContext {
                node: XNode::at(ctx.node.doc_id(), 0),
                position: 1,
                size: 1,
                ..ctx.clone()
            };
            Ok(
                matches!(eval_expr(expr, &base_ctx, depth + 1)?, XPathValue::Nodes(nodes) if nodes.contains(&ctx.node)),
            )
        }
        Expr::Path {
            base,
            absolute,
            steps,
        } => {
            if let Some(base) = base {
                let base_ctx = XPathContext {
                    node: XNode::at(ctx.node.doc_id(), 0),
                    position: 1,
                    size: 1,
                    ..ctx.clone()
                };
                let XPathValue::Nodes(base_nodes) = eval_expr(base, &base_ctx, depth + 1)? else {
                    return Ok(false);
                };
                if base_nodes.is_empty() {
                    return Ok(false);
                }
                if steps.is_empty() {
                    return Ok(base_nodes.contains(&ctx.node));
                }
                return pattern_chain_matches(
                    steps,
                    steps.len() - 1,
                    *absolute,
                    Some(&base_nodes),
                    ctx,
                    depth + 1,
                );
            }
            if steps.is_empty() {
                return Ok(*absolute && ctx.node.is_root());
            }
            pattern_chain_matches(steps, steps.len() - 1, *absolute, None, ctx, depth + 1)
        }
        _ => Ok(false),
    }
}

/// Implements the XSLT 1.0 pattern-matching relation using the `XPath` parser and data model.
///
/// Unlike evaluating a pattern as a location path, this asks whether a particular candidate node
/// is matched by the rightmost step and its required ancestor chain.
pub(crate) fn xslt_pattern_matches(
    env: &EvalEnv<'_, '_>,
    node: XNode,
    pattern: &str,
    variables: &BTreeMap<String, XPathValue>,
) -> Result<bool, XsltError> {
    let expression = parse_xpath(pattern)?;
    let ctx = XPathContext {
        docs: env.docs,
        node,
        current: node,
        position: 1,
        size: 1,
        variables,
        namespaces: env.namespaces,
        decimal_formats: env.decimal_formats,
        key_lookup: env.key_lookup,
        global_lookup: env.global_lookup,
        module_base: env.module_base,
    };
    pattern_expression_matches(&expression, &ctx, 0)
}

/// Evaluates a parsed `XPath` expression.
///
/// # Errors
/// Returns an error for type mismatches, undefined variables, or unsupported expressions.
pub(crate) fn evaluate_parsed(
    expr: &Expr,
    ctx: &XPathContext<'_, '_>,
) -> Result<XPathValue, XsltError> {
    eval_expr(expr, ctx, 0)
}

/// Parses and evaluates an `XPath` expression with explicit 1-based context position and size.
///
/// # Errors
/// Returns an error for syntax, type mismatches, undefined variables, or unsupported expressions.
pub(crate) fn evaluate_xpath_expression_at(
    env: &EvalEnv<'_, '_>,
    expression: &str,
    context_node: XNode,
    position: usize,
    size: usize,
    variables: &BTreeMap<String, XPathValue>,
) -> Result<XPathValue, XsltError> {
    let expr = parse_xpath(expression)?;
    let ctx = XPathContext {
        docs: env.docs,
        node: context_node,
        current: context_node,
        position,
        size,
        variables,
        namespaces: env.namespaces,
        decimal_formats: env.decimal_formats,
        key_lookup: env.key_lookup,
        global_lookup: env.global_lookup,
        module_base: env.module_base,
    };
    evaluate_parsed(&expr, &ctx)
}

/// Parses and evaluates an `XPath` expression at position 1 of 1.
///
/// # Errors
/// Returns an error for syntax, type mismatches, undefined variables, or unsupported expressions.
pub(crate) fn evaluate_xpath_expression(
    env: &EvalEnv<'_, '_>,
    expression: &str,
    context_node: XNode,
    variables: &BTreeMap<String, XPathValue>,
) -> Result<XPathValue, XsltError> {
    evaluate_xpath_expression_at(env, expression, context_node, 1, 1, variables)
}
