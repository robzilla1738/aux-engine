//! `XPath` 1.0 parser and evaluator over the DOM snapshot built by the host bridge.
//!
//! Spec: W3C `XPath` 1.0 (1999) §1–§4 and WHATWG DOM §`xpath` (`XPathEvaluator`,
//! `XPathExpression`, `XPathResult`). The engine is pure: it works on one
//! [`Snapshot`] of the live DOM tree and a resolved namespace-prefix map. Host
//! calls, JavaScript resolver callbacks, wrapper creation, and result objects
//! stay in the parent module.
//!
//! A failing expression maps to `XPathErrorKind::Syntax` (DOM `SyntaxError`) or
//! `XPathErrorKind::Type` (`TypeError`) in the caller.

#![allow(
    clippy::too_many_lines,
    clippy::float_cmp,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::many_single_char_names,
    clippy::wildcard_enum_match_arm,
    clippy::match_same_arms
)]

use std::collections::HashMap;

use ae_base::stack;

/// The HTML namespace, WHATWG Infra §6.
pub(crate) const HTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";
/// The XML namespace, XML Names §3.
pub(crate) const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";
/// The XMLNS namespace, XML Names §3.
pub(crate) const XMLNS_NAMESPACE: &str = "http://www.w3.org/2000/xmlns/";

/// One node identity in the `XPath` data model.
///
/// A DOM attribute wrapper is not a host node handle (WHATWG DOM §4.9), so an
/// attached attribute is identified by its owner element and `(namespace,
/// localName)`, matching the VM's `Attr` wrapper cache identity. A detached
/// attribute has no element and no host node; it gets a snapshot-local id.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum XNode {
    /// A host-backed DOM node handle (Document, Element, Text, Comment, PI, ...).
    Dom(u64),
    /// An attribute listed by an owner element.
    Attr {
        owner: u64,
        namespace: Option<String>,
        local_name: String,
    },
    /// A detached `Attr` wrapper (WHATWG DOM §4.9); the bridge owns its value.
    DetachedAttr(u64),
}

/// The snapshot facts about one node that `XPath` reads.
#[derive(Clone, Debug)]
pub(crate) struct NodeRecord {
    /// DOM `nodeType` (1 element, 2 attribute, 3 text, 4 CDATA, 7 PI, 8 comment,
    /// 9 document, 10 doctype, 11 fragment/shadow root).
    pub(crate) kind: u16,
    /// Qualified name (`prefix:local` for elements/attributes, PI target).
    pub(crate) name: String,
    /// Local name (`localName`, PI target).
    pub(crate) local_name: String,
    /// Namespace prefix, if any.
    pub(crate) prefix: Option<String>,
    /// Namespace URI, if any.
    pub(crate) namespace: Option<String>,
    /// Attribute value, character data, comment text, or PI data.
    pub(crate) value: String,
    /// Parent node. An attached attribute's parent is its owner element
    /// (`XPath` 1.0 §5.3 expandos; DOM attributes have no parentNode but the
    /// `XPath` data model gives them the owner element as parent).
    pub(crate) parent: Option<XNode>,
    /// Child nodes in tree order (never includes attributes).
    pub(crate) children: Vec<XNode>,
    /// Attributes in host order (never includes namespace declarations).
    pub(crate) attributes: Vec<XNode>,
}

/// A read-only snapshot of the trees touched by one evaluation.
#[derive(Debug, Default)]
pub(crate) struct Snapshot {
    pub(crate) records: HashMap<XNode, NodeRecord>,
    pub(crate) order: HashMap<XNode, usize>,
    pub(crate) ordered: Vec<XNode>,
    /// IDs visible to `id()` in the context node's document tree. The first
    /// element with a given ID wins; duplicate elements are not unique IDs
    /// (`XPath` 1.0 §5.2.1).
    pub(crate) ids: HashMap<String, XNode>,
    pub(crate) is_html: bool,
}

impl Snapshot {
    pub(crate) fn new(is_html: bool) -> Self {
        Self {
            is_html,
            ..Self::default()
        }
    }

    pub(crate) fn reserve_order(&mut self, node: &XNode) -> usize {
        if let Some(index) = self.order.get(node) {
            return *index;
        }
        let index = self.ordered.len();
        self.order.insert(node.clone(), index);
        self.ordered.push(node.clone());
        index
    }

    pub(crate) fn insert_record(&mut self, node: XNode, record: NodeRecord) {
        self.records.insert(node, record);
    }

    fn record(&self, node: &XNode) -> Option<&NodeRecord> {
        self.records.get(node)
    }

    /// The root node of the tree containing `node`, or `None` for a detached
    /// attribute (`XPath` 1.0 §5.1: the root node is the document root; the
    /// DOM XPath model treats a shadow root or disconnected element's top as
    /// that tree's root node).
    pub(crate) fn root_of(&self, node: &XNode) -> Option<XNode> {
        if matches!(node, XNode::DetachedAttr(_)) {
            return None;
        }
        let mut current = node.clone();
        loop {
            let Some(record) = self.records.get(&current) else {
                return if matches!(current, XNode::Attr { .. }) {
                    None
                } else {
                    Some(current)
                };
            };
            if record.kind == 2 && record.parent.is_none() {
                return None;
            }
            match &record.parent {
                Some(parent) => current = parent.clone(),
                None => return Some(current),
            }
        }
    }

    fn tree_root(&self, node: &XNode) -> XNode {
        let mut current = node.clone();
        loop {
            let Some(parent) = self
                .records
                .get(&current)
                .and_then(|record| record.parent.clone())
            else {
                return current;
            };
            current = parent;
        }
    }

    fn parent(&self, node: &XNode) -> Option<XNode> {
        self.records
            .get(node)
            .and_then(|record| record.parent.clone())
    }

    fn is_descendant(&self, node: &XNode, ancestor: &XNode) -> bool {
        let mut current = self.parent(node);
        let mut guard = 0usize;
        while let Some(parent) = current {
            if parent == *ancestor {
                return true;
            }
            guard += 1;
            if guard > self.records.len().saturating_add(1) {
                return false;
            }
            current = self.parent(&parent);
        }
        false
    }

    /// `XPath` 1.0 §5.2 string-value of a node.
    pub(crate) fn string_value(&self, node: &XNode) -> String {
        let Some(record) = self.records.get(node) else {
            return String::new();
        };
        match record.kind {
            1 | 9 | 11 => {
                let mut out = String::new();
                let mut stack = vec![node.clone()];
                while let Some(current) = stack.pop() {
                    let Some(current_record) = self.records.get(&current) else {
                        continue;
                    };
                    match current_record.kind {
                        3 | 4 => out.push_str(&current_record.value),
                        1 | 9 | 11 => {
                            for child in current_record.children.iter().rev() {
                                stack.push(child.clone());
                            }
                        }
                        _ => {}
                    }
                }
                out
            }
            10 => String::new(),
            _ => record.value.clone(),
        }
    }

    fn sorted_dedup(&self, nodes: &mut Vec<XNode>) {
        nodes.sort_by_key(|node| self.order.get(node).copied().unwrap_or(usize::MAX));
        nodes.dedup();
    }

    fn axis_nodes(&self, axis: Axis, context: &XNode) -> Vec<XNode> {
        let Some(record) = self.records.get(context) else {
            return Vec::new();
        };
        match axis {
            Axis::SelfNode => vec![context.clone()],
            Axis::Parent => record.parent.iter().cloned().collect(),
            Axis::Child => record.children.clone(),
            Axis::Attribute => record.attributes.clone(),
            Axis::Namespace => Vec::new(),
            Axis::Descendant => {
                let mut out = Vec::new();
                let mut stack: Vec<XNode> = record.children.iter().rev().cloned().collect();
                while let Some(node) = stack.pop() {
                    let Some(rec) = self.records.get(&node) else {
                        continue;
                    };
                    out.push(node.clone());
                    for child in rec.children.iter().rev() {
                        stack.push(child.clone());
                    }
                }
                out
            }
            Axis::DescendantOrSelf => {
                let mut out = vec![context.clone()];
                let mut stack: Vec<XNode> = record.children.iter().rev().cloned().collect();
                while let Some(node) = stack.pop() {
                    let Some(rec) = self.records.get(&node) else {
                        continue;
                    };
                    out.push(node.clone());
                    for child in rec.children.iter().rev() {
                        stack.push(child.clone());
                    }
                }
                out
            }
            Axis::Ancestor => {
                let mut out = Vec::new();
                let mut current = record.parent.clone();
                let mut guard = 0usize;
                while let Some(parent) = current {
                    out.push(parent.clone());
                    guard += 1;
                    if guard > self.records.len().saturating_add(1) {
                        break;
                    }
                    current = self.records.get(&parent).and_then(|rec| rec.parent.clone());
                }
                out
            }
            Axis::AncestorOrSelf => {
                let mut out = vec![context.clone()];
                let mut current = record.parent.clone();
                let mut guard = 0usize;
                while let Some(parent) = current {
                    out.push(parent.clone());
                    guard += 1;
                    if guard > self.records.len().saturating_add(1) {
                        break;
                    }
                    current = self.records.get(&parent).and_then(|rec| rec.parent.clone());
                }
                out
            }
            Axis::FollowingSibling | Axis::PrecedingSibling => {
                // Attributes and namespace nodes have no siblings (`XPath` 1.0 §2.2).
                if record.kind == 2 {
                    return Vec::new();
                }
                let Some(parent) = &record.parent else {
                    return Vec::new();
                };
                let Some(parent_record) = self.records.get(parent) else {
                    return Vec::new();
                };
                let Some(index) = parent_record
                    .children
                    .iter()
                    .position(|child| child == context)
                else {
                    return Vec::new();
                };
                if axis == Axis::FollowingSibling {
                    parent_record.children[index + 1..].to_vec()
                } else {
                    let mut out = parent_record.children[..index].to_vec();
                    out.reverse();
                    out
                }
            }
            Axis::Following | Axis::Preceding => {
                let Some(start) = self.order.get(context).copied() else {
                    return Vec::new();
                };
                let root = self.tree_root(context);
                let mut out = Vec::new();
                if axis == Axis::Following {
                    for candidate in &self.ordered[start + 1..] {
                        let Some(rec) = self.records.get(candidate) else {
                            continue;
                        };
                        if rec.kind == 2 || self.tree_root(candidate) != root {
                            continue;
                        }
                        if self.is_descendant(candidate, context) {
                            continue;
                        }
                        out.push(candidate.clone());
                    }
                } else {
                    for candidate in self.ordered[..start].iter().rev() {
                        let Some(rec) = self.records.get(candidate) else {
                            continue;
                        };
                        if rec.kind == 2 || self.tree_root(candidate) != root {
                            continue;
                        }
                        if self.is_descendant(context, candidate) {
                            continue;
                        }
                        out.push(candidate.clone());
                    }
                }
                out
            }
        }
    }
}

/// Parser or evaluation failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct XPathError {
    pub(crate) kind: XPathErrorKind,
    pub(crate) message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum XPathErrorKind {
    Syntax,
    Type,
    /// The expression nests more deeply than the native stack allows.
    StackExhausted,
}

/// Stack to keep for each level of an expression tree when it is dropped or
/// scanned for prefixes, neither of which can fail part way.
const WALK_BYTES_PER_LEVEL: usize = 256;

/// Refuses to go one nesting level deeper once the native stack is used up.
fn check_stack() -> Result<(), XPathError> {
    if stack::exhausted() {
        return Err(XPathError::stack_exhausted());
    }
    Ok(())
}

impl XPathError {
    fn stack_exhausted() -> Self {
        Self {
            kind: XPathErrorKind::StackExhausted,
            message: stack::EXHAUSTED_MESSAGE.to_owned(),
        }
    }

    fn syntax(message: impl Into<String>) -> Self {
        Self {
            kind: XPathErrorKind::Syntax,
            message: message.into(),
        }
    }

    pub(crate) fn type_error(message: impl Into<String>) -> Self {
        Self {
            kind: XPathErrorKind::Type,
            message: message.into(),
        }
    }
}

/// `XPath` 1.0 axis (`XPath` 1.0 §2.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis {
    Ancestor,
    AncestorOrSelf,
    Attribute,
    Child,
    Descendant,
    DescendantOrSelf,
    Following,
    FollowingSibling,
    Namespace,
    Parent,
    Preceding,
    PrecedingSibling,
    SelfNode,
}

impl Axis {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "ancestor" => Self::Ancestor,
            "ancestor-or-self" => Self::AncestorOrSelf,
            "attribute" => Self::Attribute,
            "child" => Self::Child,
            "descendant" => Self::Descendant,
            "descendant-or-self" => Self::DescendantOrSelf,
            "following" => Self::Following,
            "following-sibling" => Self::FollowingSibling,
            "namespace" => Self::Namespace,
            "parent" => Self::Parent,
            "preceding" => Self::Preceding,
            "preceding-sibling" => Self::PrecedingSibling,
            "self" => Self::SelfNode,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
enum NodeTypeTest {
    AnyNode,
    Text,
    Comment,
    ProcessingInstruction(Option<String>),
}

#[derive(Clone, Debug)]
enum NodeTest {
    Any,
    Name {
        prefix: Option<String>,
        local: String,
    },
    PrefixWildcard(String),
    Kind(NodeTypeTest),
}

#[derive(Clone, Debug)]
pub(crate) struct Step {
    axis: Axis,
    test: NodeTest,
    predicates: Vec<Expr>,
}

#[derive(Clone, Debug)]
pub(crate) enum PathStart {
    Root,
    Context,
    Filter(Box<Expr>),
}

#[derive(Clone, Debug)]
pub(crate) enum Expr {
    Literal(String),
    Number(f64),
    Variable(String),
    Function {
        prefix: Option<String>,
        local: String,
        args: Vec<Expr>,
    },
    Negate(Box<Expr>),
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Union(Box<Expr>, Box<Expr>),
    Filter {
        base: Box<Expr>,
        predicates: Vec<Expr>,
    },
    Path {
        start: PathStart,
        steps: Vec<Step>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BinaryOp {
    Add,
    Subtract,
    Multiply,
    Divide,
    Mod,
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
    And,
    Or,
}

/// Parses one `XPath` 1.0 expression (`XPath` 1.0 §3).
pub(crate) fn parse(source: &str) -> Result<Expr, XPathError> {
    let tokens = lex(source)?;
    // `1+1+1…` builds one tree level per operator without recursing here, so
    // the token count is what bounds the height of the finished tree.
    if tokens.len() > stack::remaining() / WALK_BYTES_PER_LEVEL {
        return Err(XPathError::stack_exhausted());
    }
    let mut parser = Parser { tokens, index: 0 };
    let expr = parser.parse_or()?;
    if !matches!(parser.peek(), Token::Eof) {
        return Err(XPathError::syntax(
            "unexpected trailing token in XPath expression",
        ));
    }
    Ok(expr)
}

/// Collects distinct namespace prefixes used by QNames in `expr`, in first-use order.
pub(crate) fn collect_prefixes(expr: &Expr) -> Vec<String> {
    let mut prefixes = Vec::new();
    collect_expr_prefixes(expr, &mut prefixes);
    prefixes
}

fn add_prefix(prefix: &str, prefixes: &mut Vec<String>) {
    if !prefixes.iter().any(|existing| existing == prefix) {
        prefixes.push(prefix.to_owned());
    }
}

fn collect_test_prefixes(test: &NodeTest, prefixes: &mut Vec<String>) {
    match test {
        NodeTest::Name {
            prefix: Some(prefix),
            ..
        }
        | NodeTest::PrefixWildcard(prefix) => add_prefix(prefix, prefixes),
        NodeTest::Name { prefix: None, .. } | NodeTest::Kind(_) | NodeTest::Any => {}
    }
}

fn collect_expr_prefixes(expr: &Expr, prefixes: &mut Vec<String>) {
    match expr {
        Expr::Literal(_) | Expr::Number(_) | Expr::Variable(_) => {}
        Expr::Function { prefix, args, .. } => {
            if let Some(prefix) = prefix {
                add_prefix(prefix, prefixes);
            }
            for arg in args {
                collect_expr_prefixes(arg, prefixes);
            }
        }
        Expr::Negate(inner) => collect_expr_prefixes(inner, prefixes),
        Expr::Binary { left, right, .. } | Expr::Union(left, right) => {
            collect_expr_prefixes(left, prefixes);
            collect_expr_prefixes(right, prefixes);
        }
        Expr::Filter { base, predicates } => {
            collect_expr_prefixes(base, prefixes);
            for predicate in predicates {
                collect_expr_prefixes(predicate, prefixes);
            }
        }
        Expr::Path { start, steps } => {
            if let PathStart::Filter(base) = start {
                collect_expr_prefixes(base, prefixes);
            }
            for step in steps {
                collect_test_prefixes(&step.test, prefixes);
                for predicate in &step.predicates {
                    collect_expr_prefixes(predicate, prefixes);
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    LParen,
    RParen,
    LBracket,
    RBracket,
    At,
    Comma,
    DoubleColon,
    Colon,
    DoubleSlash,
    Slash,
    Dot,
    DotDot,
    Pipe,
    Plus,
    Minus,
    Star,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Dollar,
    Name(String),
    Number(f64),
    Literal(String),
    Eof,
}

fn is_xml_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

fn is_name_start(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}

fn is_name_char(c: char) -> bool {
    is_name_start(c) || c.is_alphanumeric() || matches!(c, '-' | '.' | '\u{b7}')
}

fn parse_number_literal(text: &str) -> Option<f64> {
    let normalized = if let Some(rest) = text.strip_prefix('.') {
        format!("0.{rest}")
    } else if text.ends_with('.') {
        format!("{text}0")
    } else {
        text.to_owned()
    };
    normalized.parse::<f64>().ok()
}

fn lex(source: &str) -> Result<Vec<Token>, XPathError> {
    let chars: Vec<char> = source.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0usize;
    while index < chars.len() {
        let c = chars[index];
        if is_xml_whitespace(c) {
            index += 1;
            continue;
        }
        match c {
            '(' => {
                tokens.push(Token::LParen);
                index += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                index += 1;
            }
            '[' => {
                tokens.push(Token::LBracket);
                index += 1;
            }
            ']' => {
                tokens.push(Token::RBracket);
                index += 1;
            }
            '@' => {
                tokens.push(Token::At);
                index += 1;
            }
            ',' => {
                tokens.push(Token::Comma);
                index += 1;
            }
            '|' => {
                tokens.push(Token::Pipe);
                index += 1;
            }
            '+' => {
                tokens.push(Token::Plus);
                index += 1;
            }
            '-' => {
                tokens.push(Token::Minus);
                index += 1;
            }
            '*' => {
                tokens.push(Token::Star);
                index += 1;
            }
            '=' => {
                tokens.push(Token::Eq);
                index += 1;
            }
            '$' => {
                tokens.push(Token::Dollar);
                index += 1;
            }
            '!' => {
                if chars.get(index + 1) == Some(&'=') {
                    tokens.push(Token::Ne);
                    index += 2;
                } else {
                    return Err(XPathError::syntax("'!' is only valid in '!='"));
                }
            }
            '<' => {
                if chars.get(index + 1) == Some(&'=') {
                    tokens.push(Token::Le);
                    index += 2;
                } else {
                    tokens.push(Token::Lt);
                    index += 1;
                }
            }
            '>' => {
                if chars.get(index + 1) == Some(&'=') {
                    tokens.push(Token::Ge);
                    index += 2;
                } else {
                    tokens.push(Token::Gt);
                    index += 1;
                }
            }
            '/' => {
                if chars.get(index + 1) == Some(&'/') {
                    tokens.push(Token::DoubleSlash);
                    index += 2;
                } else {
                    tokens.push(Token::Slash);
                    index += 1;
                }
            }
            ':' => {
                if chars.get(index + 1) == Some(&':') {
                    tokens.push(Token::DoubleColon);
                    index += 2;
                } else {
                    tokens.push(Token::Colon);
                    index += 1;
                }
            }
            '.' => {
                if chars.get(index + 1) == Some(&'.') {
                    tokens.push(Token::DotDot);
                    index += 2;
                } else if chars
                    .get(index + 1)
                    .is_some_and(|next| next.is_ascii_digit())
                {
                    let start = index;
                    index += 1;
                    while index < chars.len() && chars[index].is_ascii_digit() {
                        index += 1;
                    }
                    let text: String = chars[start..index].iter().collect();
                    let number = parse_number_literal(&text)
                        .ok_or_else(|| XPathError::syntax("invalid number literal"))?;
                    tokens.push(Token::Number(number));
                } else {
                    tokens.push(Token::Dot);
                    index += 1;
                }
            }
            '\'' | '"' => {
                let quote = c;
                index += 1;
                let start = index;
                while index < chars.len() && chars[index] != quote {
                    index += 1;
                }
                if index >= chars.len() {
                    return Err(XPathError::syntax("unterminated string literal"));
                }
                let text: String = chars[start..index].iter().collect();
                tokens.push(Token::Literal(text));
                index += 1;
            }
            c if c.is_ascii_digit() => {
                let start = index;
                while index < chars.len() && chars[index].is_ascii_digit() {
                    index += 1;
                }
                if index < chars.len() && chars[index] == '.' {
                    // Digit sequence followed by '.' is a valid Number literal
                    // (`XPath` 1.0 §3.7 Number ::= Digits ('.' Digits?)?).
                    index += 1;
                    while index < chars.len() && chars[index].is_ascii_digit() {
                        index += 1;
                    }
                }
                let text: String = chars[start..index].iter().collect();
                let number = parse_number_literal(&text)
                    .ok_or_else(|| XPathError::syntax("invalid number literal"))?;
                tokens.push(Token::Number(number));
            }
            c if is_name_start(c) => {
                let start = index;
                index += 1;
                while index < chars.len() && is_name_char(chars[index]) {
                    index += 1;
                }
                let text: String = chars[start..index].iter().collect();
                tokens.push(Token::Name(text));
            }
            _ => {
                return Err(XPathError::syntax(format!(
                    "unexpected character {c:?} in XPath expression"
                )));
            }
        }
    }
    tokens.push(Token::Eof);
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    index: usize,
}

impl Parser {
    fn peek(&self) -> &Token {
        self.tokens.get(self.index).unwrap_or(&Token::Eof)
    }

    fn peek_n(&self, offset: usize) -> &Token {
        self.tokens.get(self.index + offset).unwrap_or(&Token::Eof)
    }

    fn next(&mut self) -> Token {
        let token = self.tokens.get(self.index).cloned().unwrap_or(Token::Eof);
        if self.index < self.tokens.len() {
            self.index += 1;
        }
        token
    }

    fn consume_if(&mut self, expected: &Token) -> bool {
        if self.peek() == expected {
            self.index += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, expected: &Token, what: &str) -> Result<(), XPathError> {
        if self.peek() == expected {
            self.index += 1;
            Ok(())
        } else {
            Err(XPathError::syntax(format!(
                "expected {what} in XPath expression"
            )))
        }
    }

    fn parse_or(&mut self) -> Result<Expr, XPathError> {
        check_stack()?;
        let mut left = self.parse_and()?;
        while matches!(self.peek(), Token::Name(name) if name == "or") {
            self.index += 1;
            let right = self.parse_and()?;
            left = Expr::Binary {
                op: BinaryOp::Or,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, XPathError> {
        let mut left = self.parse_equality()?;
        while matches!(self.peek(), Token::Name(name) if name == "and") {
            self.index += 1;
            let right = self.parse_equality()?;
            left = Expr::Binary {
                op: BinaryOp::And,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_equality(&mut self) -> Result<Expr, XPathError> {
        let mut left = self.parse_relational()?;
        loop {
            let op = match self.peek() {
                Token::Eq => BinaryOp::Equal,
                Token::Ne => BinaryOp::NotEqual,
                _ => break,
            };
            self.index += 1;
            let right = self.parse_relational()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_relational(&mut self) -> Result<Expr, XPathError> {
        let mut left = self.parse_additive()?;
        loop {
            let op = match self.peek() {
                Token::Lt => BinaryOp::Less,
                Token::Le => BinaryOp::LessOrEqual,
                Token::Gt => BinaryOp::Greater,
                Token::Ge => BinaryOp::GreaterOrEqual,
                _ => break,
            };
            self.index += 1;
            let right = self.parse_additive()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_additive(&mut self) -> Result<Expr, XPathError> {
        let mut left = self.parse_multiplicative()?;
        loop {
            let op = match self.peek() {
                Token::Plus => BinaryOp::Add,
                Token::Minus => BinaryOp::Subtract,
                _ => break,
            };
            self.index += 1;
            let right = self.parse_multiplicative()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, XPathError> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Token::Star => BinaryOp::Multiply,
                Token::Name(name) if name == "div" => BinaryOp::Divide,
                Token::Name(name) if name == "mod" => BinaryOp::Mod,
                _ => break,
            };
            self.index += 1;
            let right = self.parse_unary()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, XPathError> {
        if self.consume_if(&Token::Minus) {
            check_stack()?;
            let inner = self.parse_unary()?;
            return Ok(Expr::Negate(Box::new(inner)));
        }
        self.parse_union()
    }

    fn parse_union(&mut self) -> Result<Expr, XPathError> {
        let mut left = self.parse_path()?;
        while self.consume_if(&Token::Pipe) {
            let right = self.parse_path()?;
            left = Expr::Union(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_path(&mut self) -> Result<Expr, XPathError> {
        if matches!(self.peek(), Token::Slash | Token::DoubleSlash) {
            let mut steps = Vec::new();
            if self.consume_if(&Token::DoubleSlash) {
                steps.push(Step {
                    axis: Axis::DescendantOrSelf,
                    test: NodeTest::Kind(NodeTypeTest::AnyNode),
                    predicates: Vec::new(),
                });
            } else {
                self.index += 1;
                if !self.starts_step() {
                    return Ok(Expr::Path {
                        start: PathStart::Root,
                        steps,
                    });
                }
            }
            self.parse_relative_steps(&mut steps)?;
            return Ok(Expr::Path {
                start: PathStart::Root,
                steps,
            });
        }
        if self.starts_step() {
            let mut steps = Vec::new();
            self.parse_relative_steps(&mut steps)?;
            return Ok(Expr::Path {
                start: PathStart::Context,
                steps,
            });
        }
        let primary = self.parse_primary()?;
        let mut predicates = Vec::new();
        while self.consume_if(&Token::LBracket) {
            predicates.push(self.parse_or()?);
            self.expect(&Token::RBracket, "']'")?;
        }
        let mut expr = if predicates.is_empty() {
            primary
        } else {
            Expr::Filter {
                base: Box::new(primary),
                predicates,
            }
        };
        if matches!(self.peek(), Token::Slash | Token::DoubleSlash) {
            let mut steps = Vec::new();
            if self.consume_if(&Token::DoubleSlash) {
                steps.push(Step {
                    axis: Axis::DescendantOrSelf,
                    test: NodeTest::Kind(NodeTypeTest::AnyNode),
                    predicates: Vec::new(),
                });
            } else {
                self.index += 1;
            }
            self.parse_relative_steps(&mut steps)?;
            expr = Expr::Path {
                start: PathStart::Filter(Box::new(expr)),
                steps,
            };
        }
        Ok(expr)
    }

    fn parse_relative_steps(&mut self, steps: &mut Vec<Step>) -> Result<(), XPathError> {
        steps.push(self.parse_step()?);
        while matches!(self.peek(), Token::Slash | Token::DoubleSlash) {
            if self.consume_if(&Token::DoubleSlash) {
                steps.push(Step {
                    axis: Axis::DescendantOrSelf,
                    test: NodeTest::Kind(NodeTypeTest::AnyNode),
                    predicates: Vec::new(),
                });
            } else {
                self.index += 1;
            }
            steps.push(self.parse_step()?);
        }
        Ok(())
    }

    fn starts_step(&self) -> bool {
        match self.peek() {
            Token::Dot | Token::DotDot | Token::At | Token::Star => true,
            Token::Name(name) => {
                if matches!(self.peek_n(1), Token::DoubleColon) {
                    return true;
                }
                if matches!(self.peek_n(1), Token::Colon) {
                    return !(matches!(self.peek_n(2), Token::Name(_))
                        && matches!(self.peek_n(3), Token::LParen));
                }
                if matches!(self.peek_n(1), Token::LParen) {
                    return matches!(
                        name.as_str(),
                        "node" | "text" | "comment" | "processing-instruction"
                    );
                }
                true
            }
            _ => false,
        }
    }

    fn parse_primary(&mut self) -> Result<Expr, XPathError> {
        match self.next() {
            Token::LParen => {
                let expr = self.parse_or()?;
                self.expect(&Token::RParen, "')'")?;
                Ok(expr)
            }
            Token::Literal(text) => Ok(Expr::Literal(text)),
            Token::Number(number) => Ok(Expr::Number(number)),
            Token::Dollar => {
                let name = self.parse_qname_string()?;
                Ok(Expr::Variable(name))
            }
            Token::Name(first) => {
                let (prefix, local) = self.finish_qname(first)?;
                if !self.consume_if(&Token::LParen) {
                    return Err(XPathError::syntax("expected '(' for function call"));
                }
                let mut args = Vec::new();
                if !self.consume_if(&Token::RParen) {
                    loop {
                        args.push(self.parse_or()?);
                        if self.consume_if(&Token::Comma) {
                            continue;
                        }
                        self.expect(&Token::RParen, "')'")?;
                        break;
                    }
                }
                Ok(Expr::Function {
                    prefix,
                    local,
                    args,
                })
            }
            _ => Err(XPathError::syntax("expected an XPath primary expression")),
        }
    }

    fn parse_qname_string(&mut self) -> Result<String, XPathError> {
        let Token::Name(first) = self.next() else {
            return Err(XPathError::syntax("expected a QName"));
        };
        if self.consume_if(&Token::Colon) {
            let Token::Name(second) = self.next() else {
                return Err(XPathError::syntax("expected a local name after ':'"));
            };
            Ok(format!("{first}:{second}"))
        } else {
            Ok(first)
        }
    }

    fn finish_qname(&mut self, first: String) -> Result<(Option<String>, String), XPathError> {
        if self.consume_if(&Token::Colon) {
            let Token::Name(second) = self.next() else {
                return Err(XPathError::syntax("expected a local name after ':'"));
            };
            Ok((Some(first), second))
        } else {
            Ok((None, first))
        }
    }

    fn parse_step(&mut self) -> Result<Step, XPathError> {
        if self.consume_if(&Token::Dot) {
            let predicates = self.parse_predicates()?;
            return Ok(Step {
                axis: Axis::SelfNode,
                test: NodeTest::Kind(NodeTypeTest::AnyNode),
                predicates,
            });
        }
        if self.consume_if(&Token::DotDot) {
            let predicates = self.parse_predicates()?;
            return Ok(Step {
                axis: Axis::Parent,
                test: NodeTest::Kind(NodeTypeTest::AnyNode),
                predicates,
            });
        }
        let mut axis = Axis::Child;
        if self.consume_if(&Token::At) {
            axis = Axis::Attribute;
        } else if matches!(self.peek(), Token::Name(name) if matches!(self.peek_n(1), Token::DoubleColon))
        {
            let Token::Name(name) = self.next() else {
                return Err(XPathError::syntax("expected an axis name"));
            };
            axis = Axis::from_name(&name)
                .ok_or_else(|| XPathError::syntax(format!("unknown XPath axis {name}")))?;
            self.index += 1;
        }
        let test = self.parse_node_test()?;
        let predicates = self.parse_predicates()?;
        Ok(Step {
            axis,
            test,
            predicates,
        })
    }

    fn parse_node_test(&mut self) -> Result<NodeTest, XPathError> {
        if self.consume_if(&Token::Star) {
            return Ok(NodeTest::Any);
        }
        let Token::Name(name) = self.next() else {
            return Err(XPathError::syntax("expected a node test"));
        };
        if self.consume_if(&Token::Colon) {
            if self.consume_if(&Token::Star) {
                return Ok(NodeTest::PrefixWildcard(name));
            }
            let Token::Name(local) = self.next() else {
                return Err(XPathError::syntax("expected a local name after ':'"));
            };
            return Ok(NodeTest::Name {
                prefix: Some(name),
                local,
            });
        }
        if self.consume_if(&Token::LParen) {
            return match name.as_str() {
                "node" => {
                    self.expect(&Token::RParen, "')'")?;
                    Ok(NodeTest::Kind(NodeTypeTest::AnyNode))
                }
                "text" => {
                    self.expect(&Token::RParen, "')'")?;
                    Ok(NodeTest::Kind(NodeTypeTest::Text))
                }
                "comment" => {
                    self.expect(&Token::RParen, "')'")?;
                    Ok(NodeTest::Kind(NodeTypeTest::Comment))
                }
                "processing-instruction" => {
                    let target = if let Token::Literal(text) = self.peek().clone() {
                        self.index += 1;
                        Some(text)
                    } else {
                        None
                    };
                    self.expect(&Token::RParen, "')'")?;
                    Ok(NodeTest::Kind(NodeTypeTest::ProcessingInstruction(target)))
                }
                other => Err(XPathError::syntax(format!(
                    "unknown node type test {other}()"
                ))),
            };
        }
        Ok(NodeTest::Name {
            prefix: None,
            local: name,
        })
    }

    fn parse_predicates(&mut self) -> Result<Vec<Expr>, XPathError> {
        let mut predicates = Vec::new();
        while self.consume_if(&Token::LBracket) {
            predicates.push(self.parse_or()?);
            self.expect(&Token::RBracket, "']'")?;
        }
        Ok(predicates)
    }
}

/// An `XPath` 1.0 value (`XPath` 1.0 §1.1).
#[derive(Clone, Debug)]
pub(crate) enum Value {
    Nodes(Vec<XNode>),
    String(String),
    Number(f64),
    Boolean(bool),
}

impl Value {
    pub(crate) fn to_boolean(&self) -> bool {
        match self {
            Self::Nodes(nodes) => !nodes.is_empty(),
            Self::String(text) => !text.is_empty(),
            Self::Number(number) => *number != 0.0 && !number.is_nan(),
            Self::Boolean(value) => *value,
        }
    }

    pub(crate) fn to_string(&self, snapshot: &Snapshot) -> String {
        match self {
            Self::Nodes(nodes) => nodes
                .first()
                .map_or_else(String::new, |node| snapshot.string_value(node)),
            Self::String(text) => text.clone(),
            Self::Number(number) => xpath_number_string(*number),
            Self::Boolean(value) => value.to_string(),
        }
    }

    pub(crate) fn to_number(&self, snapshot: &Snapshot) -> f64 {
        match self {
            Self::Nodes(_) | Self::String(_) => xpath_parse_number(&self.to_string(snapshot)),
            Self::Number(number) => *number,
            Self::Boolean(value) => {
                if *value {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }
}

fn xpath_number_string(number: f64) -> String {
    if number.is_nan() {
        return "NaN".to_owned();
    }
    if number == 0.0 {
        return "0".to_owned();
    }
    if number == f64::INFINITY {
        return "Infinity".to_owned();
    }
    if number == f64::NEG_INFINITY {
        return "-Infinity".to_owned();
    }
    if number.fract() == 0.0 && number.abs() < 1e15 {
        return format!("{number:.0}");
    }
    number.to_string()
}

fn xpath_parse_number(text: &str) -> f64 {
    let trimmed = text.trim_matches(is_xml_whitespace);
    if trimmed.is_empty() {
        return f64::NAN;
    }
    let bytes = trimmed.as_bytes();
    let mut index = 0usize;
    if bytes.first() == Some(&b'-') {
        index += 1;
    }
    let mut digits = 0usize;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
        digits += 1;
    }
    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
            digits += 1;
        }
    }
    if digits == 0 || index != bytes.len() {
        return f64::NAN;
    }
    let normalized = if let Some(rest) = trimmed.strip_prefix('-') {
        if let Some(rest) = rest.strip_prefix('.') {
            format!("-0.{rest}")
        } else if rest.ends_with('.') {
            format!("{trimmed}0")
        } else {
            trimmed.to_owned()
        }
    } else if let Some(rest) = trimmed.strip_prefix('.') {
        format!("0.{rest}")
    } else if trimmed.ends_with('.') {
        format!("{trimmed}0")
    } else {
        trimmed.to_owned()
    };
    normalized.parse::<f64>().unwrap_or(f64::NAN)
}

fn xpath_round(number: f64) -> f64 {
    if number.is_nan() || number.is_infinite() || number == 0.0 {
        return number;
    }
    if (-0.5..0.0).contains(&number) {
        return -0.0;
    }
    (number + 0.5).floor()
}

fn xpath_div(a: f64, b: f64) -> f64 {
    a / b
}

fn xpath_mod(a: f64, b: f64) -> f64 {
    a % b
}

struct Context {
    node: XNode,
    position: usize,
    size: usize,
}

/// Evaluates a parsed expression under `context` (`XPath` 1.0 §3–§4).
pub(crate) fn evaluate(
    snapshot: &Snapshot,
    namespaces: &HashMap<String, String>,
    expr: &Expr,
    context_node: XNode,
) -> Result<Value, XPathError> {
    let evaluator = Evaluator {
        snapshot,
        namespaces,
    };
    let context = Context {
        node: context_node,
        position: 1,
        size: 1,
    };
    evaluator.eval(expr, &context)
}

struct Evaluator<'a> {
    snapshot: &'a Snapshot,
    namespaces: &'a HashMap<String, String>,
}

impl Evaluator<'_> {
    fn eval(&self, expr: &Expr, context: &Context) -> Result<Value, XPathError> {
        check_stack()?;
        match expr {
            Expr::Literal(text) => Ok(Value::String(text.clone())),
            Expr::Number(number) => Ok(Value::Number(*number)),
            Expr::Variable(name) => Err(XPathError::type_error(format!(
                "XPath variable ${name} is not bound"
            ))),
            Expr::Function {
                prefix,
                local,
                args,
            } => {
                if prefix.is_some() {
                    return Err(XPathError::type_error(format!(
                        "unknown XPath extension function {local}"
                    )));
                }
                self.eval_function(local, args, context)
            }
            Expr::Negate(inner) => {
                let value = self.eval(inner, context)?;
                Ok(Value::Number(-value.to_number(self.snapshot)))
            }
            Expr::Binary { op, left, right } => self.eval_binary(*op, left, right, context),
            Expr::Union(left, right) => {
                let left = self.eval(left, context)?;
                let Value::Nodes(mut left_nodes) = left else {
                    return Err(XPathError::type_error(
                        "XPath '|' requires node-set operands",
                    ));
                };
                let right = self.eval(right, context)?;
                let Value::Nodes(right_nodes) = right else {
                    return Err(XPathError::type_error(
                        "XPath '|' requires node-set operands",
                    ));
                };
                left_nodes.extend(right_nodes);
                self.snapshot.sorted_dedup(&mut left_nodes);
                Ok(Value::Nodes(left_nodes))
            }
            Expr::Filter { base, predicates } => {
                let base = self.eval(base, context)?;
                let Value::Nodes(mut nodes) = base else {
                    return Err(XPathError::type_error(
                        "XPath predicate requires a node-set",
                    ));
                };
                self.snapshot.sorted_dedup(&mut nodes);
                for predicate in predicates {
                    nodes = self.apply_predicate(nodes, predicate, false)?;
                }
                Ok(Value::Nodes(nodes))
            }
            Expr::Path { start, steps } => {
                let mut nodes = match start {
                    PathStart::Root => self
                        .snapshot
                        .root_of(&context.node)
                        .into_iter()
                        .collect::<Vec<_>>(),
                    PathStart::Context => vec![context.node.clone()],
                    PathStart::Filter(base) => {
                        let value = self.eval(base, context)?;
                        let Value::Nodes(nodes) = value else {
                            return Err(XPathError::type_error(
                                "XPath path base requires a node-set",
                            ));
                        };
                        nodes
                    }
                };
                self.snapshot.sorted_dedup(&mut nodes);
                for step in steps {
                    nodes = self.apply_step(nodes, step)?;
                }
                Ok(Value::Nodes(nodes))
            }
        }
    }

    fn eval_binary(
        &self,
        op: BinaryOp,
        left: &Expr,
        right: &Expr,
        context: &Context,
    ) -> Result<Value, XPathError> {
        if op == BinaryOp::And {
            let left = self.eval(left, context)?;
            if !left.to_boolean() {
                return Ok(Value::Boolean(false));
            }
            let right = self.eval(right, context)?;
            return Ok(Value::Boolean(right.to_boolean()));
        }
        if op == BinaryOp::Or {
            let left = self.eval(left, context)?;
            if left.to_boolean() {
                return Ok(Value::Boolean(true));
            }
            let right = self.eval(right, context)?;
            return Ok(Value::Boolean(right.to_boolean()));
        }
        let left = self.eval(left, context)?;
        let right = self.eval(right, context)?;
        match op {
            BinaryOp::Add => Ok(Value::Number(
                left.to_number(self.snapshot) + right.to_number(self.snapshot),
            )),
            BinaryOp::Subtract => Ok(Value::Number(
                left.to_number(self.snapshot) - right.to_number(self.snapshot),
            )),
            BinaryOp::Multiply => Ok(Value::Number(
                left.to_number(self.snapshot) * right.to_number(self.snapshot),
            )),
            BinaryOp::Divide => Ok(Value::Number(xpath_div(
                left.to_number(self.snapshot),
                right.to_number(self.snapshot),
            ))),
            BinaryOp::Mod => Ok(Value::Number(xpath_mod(
                left.to_number(self.snapshot),
                right.to_number(self.snapshot),
            ))),
            BinaryOp::Equal => Ok(Value::Boolean(self.compare_equal(&left, &right))),
            BinaryOp::NotEqual => Ok(Value::Boolean(!self.compare_equal(&left, &right))),
            BinaryOp::Less
            | BinaryOp::LessOrEqual
            | BinaryOp::Greater
            | BinaryOp::GreaterOrEqual => {
                Ok(Value::Boolean(self.compare_relational(op, &left, &right)))
            }
            BinaryOp::And | BinaryOp::Or => Ok(Value::Boolean(false)),
        }
    }

    fn compare_equal(&self, left: &Value, right: &Value) -> bool {
        match (left, right) {
            (Value::Nodes(left_nodes), Value::Nodes(right_nodes)) => left_nodes.iter().any(|a| {
                let a = self.snapshot.string_value(a);
                right_nodes
                    .iter()
                    .any(|b| self.snapshot.string_value(b) == a)
            }),
            (Value::Nodes(nodes), scalar) | (scalar, Value::Nodes(nodes)) => match scalar {
                Value::Boolean(value) => nodes.is_empty() != *value,
                Value::Nodes(_) => false,
                Value::Number(_) => {
                    let scalar_number = scalar.to_number(self.snapshot);
                    nodes
                        .iter()
                        .any(|node| xpath_number(self.snapshot, node) == scalar_number)
                }
                Value::String(_) => {
                    let scalar_string = scalar.to_string(self.snapshot);
                    nodes
                        .iter()
                        .any(|node| self.snapshot.string_value(node) == scalar_string)
                }
            },
            (Value::Boolean(_), _) | (_, Value::Boolean(_)) => {
                left.to_boolean() == right.to_boolean()
            }
            (Value::Number(_), _) | (_, Value::Number(_)) => {
                left.to_number(self.snapshot) == right.to_number(self.snapshot)
            }
            _ => left.to_string(self.snapshot) == right.to_string(self.snapshot),
        }
    }

    fn compare_relational(&self, op: BinaryOp, left: &Value, right: &Value) -> bool {
        let compare = |a: f64, b: f64| match op {
            BinaryOp::Less => a < b,
            BinaryOp::LessOrEqual => a <= b,
            BinaryOp::Greater => a > b,
            BinaryOp::GreaterOrEqual => a >= b,
            _ => false,
        };
        match (left, right) {
            (Value::Nodes(left_nodes), Value::Nodes(right_nodes)) => left_nodes.iter().any(|a| {
                let a = xpath_number(self.snapshot, a);
                right_nodes
                    .iter()
                    .any(|b| compare(a, xpath_number(self.snapshot, b)))
            }),
            (Value::Nodes(nodes), scalar) => {
                let scalar = scalar.to_number(self.snapshot);
                nodes
                    .iter()
                    .any(|node| compare(xpath_number(self.snapshot, node), scalar))
            }
            (scalar, Value::Nodes(nodes)) => {
                let scalar = scalar.to_number(self.snapshot);
                nodes
                    .iter()
                    .any(|node| compare(scalar, xpath_number(self.snapshot, node)))
            }
            _ => compare(
                left.to_number(self.snapshot),
                right.to_number(self.snapshot),
            ),
        }
    }

    fn apply_step(&self, nodes: Vec<XNode>, step: &Step) -> Result<Vec<XNode>, XPathError> {
        let mut out = Vec::new();
        for node in nodes {
            let candidates = self.snapshot.axis_nodes(step.axis, &node);
            let principal = if step.axis == Axis::Attribute { 2 } else { 1 };
            let mut filtered: Vec<XNode> = candidates
                .into_iter()
                .filter(|candidate| {
                    self.snapshot
                        .record(candidate)
                        .is_some_and(|record| self.matches_node_test(record, principal, &step.test))
                })
                .collect();
            for predicate in &step.predicates {
                filtered = self.apply_predicate(filtered, predicate, true)?;
            }
            out.extend(filtered);
        }
        self.snapshot.sorted_dedup(&mut out);
        Ok(out)
    }

    fn apply_predicate(
        &self,
        nodes: Vec<XNode>,
        predicate: &Expr,
        _axis_order: bool,
    ) -> Result<Vec<XNode>, XPathError> {
        let size = nodes.len();
        let mut kept = Vec::new();
        for (index, node) in nodes.into_iter().enumerate() {
            let context = Context {
                node: node.clone(),
                position: index + 1,
                size,
            };
            let value = self.eval(predicate, &context)?;
            let keep = match value {
                Value::Number(number) => number == (index + 1) as f64,
                other => other.to_boolean(),
            };
            if keep {
                kept.push(node);
            }
        }
        Ok(kept)
    }

    fn matches_node_test(&self, record: &NodeRecord, principal: u16, test: &NodeTest) -> bool {
        match test {
            NodeTest::Any => record.kind == principal,
            NodeTest::Name { prefix, local } => {
                if record.kind != principal {
                    return false;
                }
                if principal == 1 {
                    match prefix {
                        Some(prefix) => self.namespaces.get(prefix).is_some_and(|uri| {
                            record.namespace.as_deref() == Some(uri.as_str())
                                && record.local_name == *local
                        }),
                        None => {
                            if self.snapshot.is_html {
                                record.namespace.as_deref() == Some(HTML_NAMESPACE)
                                    && record.local_name.eq_ignore_ascii_case(local)
                            } else {
                                record.namespace.is_none() && record.local_name == *local
                            }
                        }
                    }
                } else {
                    match prefix {
                        Some(prefix) => self.namespaces.get(prefix).is_some_and(|uri| {
                            record.namespace.as_deref() == Some(uri.as_str())
                                && record.local_name == *local
                        }),
                        None => {
                            if record.namespace.is_some() {
                                return false;
                            }
                            let owner_is_html = record
                                .parent
                                .as_ref()
                                .and_then(|parent| self.snapshot.record(parent))
                                .is_some_and(|owner| {
                                    owner.kind == 1
                                        && owner.namespace.as_deref() == Some(HTML_NAMESPACE)
                                });
                            if self.snapshot.is_html && owner_is_html {
                                record.local_name.eq_ignore_ascii_case(local)
                            } else {
                                record.local_name == *local
                            }
                        }
                    }
                }
            }
            NodeTest::PrefixWildcard(prefix) => {
                record.kind == principal
                    && self
                        .namespaces
                        .get(prefix)
                        .is_some_and(|uri| record.namespace.as_deref() == Some(uri.as_str()))
            }
            NodeTest::Kind(kind) => match kind {
                NodeTypeTest::AnyNode => true,
                NodeTypeTest::Text => matches!(record.kind, 3 | 4),
                NodeTypeTest::Comment => record.kind == 8,
                NodeTypeTest::ProcessingInstruction(target) => {
                    record.kind == 7
                        && target
                            .as_ref()
                            .is_none_or(|target| record.local_name == *target)
                }
            },
        }
    }

    fn eval_function(
        &self,
        name: &str,
        args: &[Expr],
        context: &Context,
    ) -> Result<Value, XPathError> {
        let mut values = Vec::with_capacity(args.len());
        for arg in args {
            values.push(self.eval(arg, context)?);
        }
        let require = |count: usize| -> Result<(), XPathError> {
            if values.len() == count {
                Ok(())
            } else {
                Err(XPathError::type_error(format!(
                    "{name}() expects {count} argument(s)"
                )))
            }
        };
        match name {
            "last" => {
                require(0)?;
                Ok(Value::Number(context.size as f64))
            }
            "position" => {
                require(0)?;
                Ok(Value::Number(context.position as f64))
            }
            "count" => {
                require(1)?;
                match &values[0] {
                    Value::Nodes(nodes) => Ok(Value::Number(nodes.len() as f64)),
                    _ => Err(XPathError::type_error("count() expects a node-set")),
                }
            }
            "id" => {
                require(1)?;
                Ok(Value::Nodes(self.function_id(&values[0])))
            }
            "local-name" => {
                if values.len() > 1 {
                    return Err(XPathError::type_error(
                        "local-name() takes at most 1 argument",
                    ));
                }
                Ok(Value::String(self.function_name_part(
                    values.first(),
                    context,
                    0,
                )?))
            }
            "namespace-uri" => {
                if values.len() > 1 {
                    return Err(XPathError::type_error(
                        "namespace-uri() takes at most 1 argument",
                    ));
                }
                Ok(Value::String(self.function_name_part(
                    values.first(),
                    context,
                    1,
                )?))
            }
            "name" => {
                if values.len() > 1 {
                    return Err(XPathError::type_error("name() takes at most 1 argument"));
                }
                Ok(Value::String(self.function_name_part(
                    values.first(),
                    context,
                    2,
                )?))
            }
            "string" => {
                if values.len() > 1 {
                    return Err(XPathError::type_error("string() takes at most 1 argument"));
                }
                let value = match values.first() {
                    Some(value) => value.to_string(self.snapshot),
                    None => self.snapshot.string_value(&context.node),
                };
                Ok(Value::String(value))
            }
            "concat" => {
                if values.len() < 2 {
                    return Err(XPathError::type_error(
                        "concat() expects at least 2 arguments",
                    ));
                }
                let mut out = String::new();
                for value in &values {
                    out.push_str(&value.to_string(self.snapshot));
                }
                Ok(Value::String(out))
            }
            "starts-with" => {
                require(2)?;
                let first = values[0].to_string(self.snapshot);
                let second = values[1].to_string(self.snapshot);
                Ok(Value::Boolean(first.starts_with(&second)))
            }
            "contains" => {
                require(2)?;
                let first = values[0].to_string(self.snapshot);
                let second = values[1].to_string(self.snapshot);
                Ok(Value::Boolean(first.contains(&second)))
            }
            "substring-before" => {
                require(2)?;
                let first = values[0].to_string(self.snapshot);
                let second = values[1].to_string(self.snapshot);
                if second.is_empty() {
                    return Ok(Value::String(String::new()));
                }
                Ok(Value::String(
                    first
                        .find(&second)
                        .map_or_else(String::new, |index| first[..index].to_owned()),
                ))
            }
            "substring-after" => {
                require(2)?;
                let first = values[0].to_string(self.snapshot);
                let second = values[1].to_string(self.snapshot);
                if second.is_empty() {
                    return Ok(Value::String(first));
                }
                Ok(Value::String(
                    first.find(&second).map_or_else(String::new, |index| {
                        first[index + second.len()..].to_owned()
                    }),
                ))
            }
            "substring" => {
                if values.len() != 2 && values.len() != 3 {
                    return Err(XPathError::type_error(
                        "substring() expects 2 or 3 arguments",
                    ));
                }
                let text = values[0].to_string(self.snapshot);
                let start = xpath_round(values[1].to_number(self.snapshot));
                let end = if values.len() == 3 {
                    let length = xpath_round(values[2].to_number(self.snapshot));
                    start + length
                } else {
                    f64::INFINITY
                };
                if start.is_nan() || (values.len() == 3 && end.is_nan()) {
                    return Ok(Value::String(String::new()));
                }
                let mut out = String::new();
                for (index, ch) in text.chars().enumerate() {
                    let position = (index + 1) as f64;
                    if position >= start && position < end {
                        out.push(ch);
                    }
                }
                Ok(Value::String(out))
            }
            "string-length" => {
                if values.len() > 1 {
                    return Err(XPathError::type_error(
                        "string-length() takes at most 1 argument",
                    ));
                }
                let text = match values.first() {
                    Some(value) => value.to_string(self.snapshot),
                    None => self.snapshot.string_value(&context.node),
                };
                Ok(Value::Number(text.chars().count() as f64))
            }
            "normalize-space" => {
                if values.len() > 1 {
                    return Err(XPathError::type_error(
                        "normalize-space() takes at most 1 argument",
                    ));
                }
                let text = match values.first() {
                    Some(value) => value.to_string(self.snapshot),
                    None => self.snapshot.string_value(&context.node),
                };
                let mut out = String::new();
                let mut pending_space = false;
                for ch in text.chars() {
                    if is_xml_whitespace(ch) {
                        if !out.is_empty() {
                            pending_space = true;
                        }
                    } else {
                        if pending_space {
                            out.push(' ');
                            pending_space = false;
                        }
                        out.push(ch);
                    }
                }
                Ok(Value::String(out))
            }
            "translate" => {
                require(3)?;
                let source = values[0].to_string(self.snapshot);
                let from: Vec<char> = values[1].to_string(self.snapshot).chars().collect();
                let to: Vec<char> = values[2].to_string(self.snapshot).chars().collect();
                let mut out = String::new();
                for ch in source.chars() {
                    if let Some(index) = from.iter().position(|candidate| *candidate == ch) {
                        if let Some(replacement) = to.get(index) {
                            out.push(*replacement);
                        }
                    } else {
                        out.push(ch);
                    }
                }
                Ok(Value::String(out))
            }
            "boolean" => {
                require(1)?;
                Ok(Value::Boolean(values[0].to_boolean()))
            }
            "not" => {
                require(1)?;
                Ok(Value::Boolean(!values[0].to_boolean()))
            }
            "true" => {
                require(0)?;
                Ok(Value::Boolean(true))
            }
            "false" => {
                require(0)?;
                Ok(Value::Boolean(false))
            }
            "lang" => {
                require(1)?;
                let wanted = values[0].to_string(self.snapshot);
                Ok(Value::Boolean(self.function_lang(&wanted, context)))
            }
            "number" => {
                if values.len() > 1 {
                    return Err(XPathError::type_error("number() takes at most 1 argument"));
                }
                let value = match values.first() {
                    Some(value) => value.to_number(self.snapshot),
                    None => xpath_parse_number(&self.snapshot.string_value(&context.node)),
                };
                Ok(Value::Number(value))
            }
            "sum" => {
                require(1)?;
                let Value::Nodes(nodes) = &values[0] else {
                    return Err(XPathError::type_error("sum() expects a node-set"));
                };
                let mut total = 0.0;
                for node in nodes {
                    total += xpath_number(self.snapshot, node);
                }
                Ok(Value::Number(total))
            }
            "floor" => {
                require(1)?;
                Ok(Value::Number(values[0].to_number(self.snapshot).floor()))
            }
            "ceiling" => {
                require(1)?;
                Ok(Value::Number(values[0].to_number(self.snapshot).ceil()))
            }
            "round" => {
                require(1)?;
                Ok(Value::Number(xpath_round(
                    values[0].to_number(self.snapshot),
                )))
            }
            _ => Err(XPathError::type_error(format!(
                "unknown XPath function {name}()"
            ))),
        }
    }

    fn function_id(&self, value: &Value) -> Vec<XNode> {
        let mut tokens = Vec::new();
        match value {
            Value::Nodes(nodes) => {
                for node in nodes {
                    tokens.extend(
                        self.snapshot
                            .string_value(node)
                            .split(is_xml_whitespace)
                            .filter(|token| !token.is_empty())
                            .map(str::to_owned),
                    );
                }
            }
            other => {
                tokens.extend(
                    other
                        .to_string(self.snapshot)
                        .split(is_xml_whitespace)
                        .filter(|token| !token.is_empty())
                        .map(str::to_owned),
                );
            }
        }
        let mut out = Vec::new();
        for token in tokens {
            if let Some(node) = self.snapshot.ids.get(&token) {
                out.push(node.clone());
            }
        }
        self.snapshot.sorted_dedup(&mut out);
        out
    }

    fn function_name_part(
        &self,
        value: Option<&Value>,
        context: &Context,
        part: u8,
    ) -> Result<String, XPathError> {
        let node = match value {
            None => Some(context.node.clone()),
            Some(Value::Nodes(nodes)) => nodes.first().cloned(),
            Some(_) => {
                return Err(XPathError::type_error(
                    "name()/local-name()/namespace-uri() expects a node-set",
                ));
            }
        };
        let Some(node) = node else {
            return Ok(String::new());
        };
        let Some(record) = self.snapshot.record(&node) else {
            return Ok(String::new());
        };
        Ok(match part {
            0 => match record.kind {
                1 | 2 | 7 => record.local_name.clone(),
                _ => String::new(),
            },
            1 => match record.kind {
                1 | 2 => record.namespace.clone().unwrap_or_default(),
                _ => String::new(),
            },
            _ => match record.kind {
                1 | 2 | 7 => record.name.clone(),
                _ => String::new(),
            },
        })
    }

    fn function_lang(&self, wanted: &str, context: &Context) -> bool {
        let mut current = Some(context.node.clone());
        let mut guard = 0usize;
        while let Some(node) = current.take() {
            if let Some(record) = self.snapshot.record(&node) {
                if record.kind == 1 {
                    for attr in &record.attributes {
                        if let Some(attr_record) = self.snapshot.record(attr) {
                            if attr_record.namespace.as_deref() == Some(XML_NAMESPACE)
                                && attr_record.local_name == "lang"
                            {
                                return lang_matches(&attr_record.value, wanted);
                            }
                        }
                    }
                }
                current.clone_from(&record.parent);
            } else {
                break;
            }
            guard += 1;
            if guard > self.snapshot.records.len().saturating_add(1) {
                break;
            }
        }
        false
    }
}

fn xpath_number(snapshot: &Snapshot, node: &XNode) -> f64 {
    xpath_parse_number(&snapshot.string_value(node))
}

fn lang_matches(value: &str, wanted: &str) -> bool {
    if value.eq_ignore_ascii_case(wanted) {
        return true;
    }
    let prefix = value.get(..wanted.len());
    let boundary = value.as_bytes().get(wanted.len());
    prefix.is_some_and(|prefix| prefix.eq_ignore_ascii_case(wanted)) && boundary == Some(&b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xpath_lexer_accepts_only_xpath_whitespace_and_quotes() {
        assert!(parse(" \t\r\n. \r\n\t ").is_ok());
        assert!(parse("'a\"bc'").is_ok());
        assert!(parse("\"a'bc\"").is_ok());
        assert!(parse("\u{2019}xyz\u{2019}").is_err());
        assert!(parse("\u{000B}.").is_err());
        assert!(parse("\u{000C}.").is_err());
        assert!(parse("\u{3000}.").is_err());
        assert!(parse("\u{2029}.").is_err());
    }

    #[test]
    fn xpath_nested_past_the_stack_is_refused_as_such() {
        let deep = 100_000;
        for source in [
            format!("{}1{}", "(".repeat(deep), ")".repeat(deep)),
            format!("{}1", "-".repeat(deep)),
            format!("{}1", "1+".repeat(deep)),
            format!("{}a{}", "a[".repeat(deep), "]".repeat(deep)),
            format!("{}1{}", "not(".repeat(deep), ")".repeat(deep)),
        ] {
            assert!(
                matches!(parse(&source), Err(error) if error.kind == XPathErrorKind::StackExhausted),
                "{}",
                &source[..8]
            );
        }
        assert!(parse(&format!("{}1{}", "(".repeat(24), ")".repeat(24))).is_ok());
    }

    #[test]
    fn xpath_number_and_lang_conversions_follow_xpath_1_0() {
        assert_eq!(xpath_parse_number(" 3.5 "), 3.5);
        assert_eq!(xpath_parse_number("-.5"), -0.5);
        assert_eq!(xpath_parse_number("1."), 1.0);
        assert!(xpath_parse_number("1e3").is_nan());
        assert!(xpath_parse_number("+1").is_nan());
        assert!(xpath_parse_number("").is_nan());
        assert_eq!(xpath_number_string(0.0), "0");
        assert_eq!(xpath_number_string(-0.0), "0");
        assert_eq!(xpath_number_string(2.0), "2");
        assert_eq!(xpath_number_string(f64::NAN), "NaN");
        assert_eq!(xpath_number_string(f64::NEG_INFINITY), "-Infinity");
        assert_eq!(xpath_round(2.5), 3.0);
        assert_eq!(xpath_round(-2.5), -2.0);
        assert_eq!(xpath_round(-0.5).to_bits(), (-0.0_f64).to_bits());
        assert!(lang_matches("en-us", "en"));
        assert!(lang_matches("EN", "en"));
        assert!(!lang_matches("en_US", "en"));
        assert!(!lang_matches("english", "en"));
    }

    #[test]
    fn xpath_parser_reads_axes_functions_unions_and_paths() {
        for source in [
            "//div",
            "//span[@class='a']/text()",
            "(./p | ./span)[last()]",
            "id('target') | .",
            "@foo/parent::*",
            "processing-instruction('xml-stylesheet')",
            "count(//a)-sum(//b) div 2 mod 3",
            "concat('a', \"b\", string(.))",
            "self::node()",
            "../following-sibling::*[1]",
            "a//b/c",
            "namespace-uri(.)",
            "-number('1') >= -1 and not(false())",
        ] {
            assert!(parse(source).is_ok(), "{source}");
        }
        for source in ["//*[", "foo:", "1 +", "'unterminated", "?", "1 div", "@"] {
            assert!(parse(source).is_err(), "{source}");
        }
        let prefixes = parse("//x:span/@y:class").map(|expr| collect_prefixes(&expr));
        assert_eq!(prefixes.ok(), Some(vec!["x".to_owned(), "y".to_owned()]));
    }
}
