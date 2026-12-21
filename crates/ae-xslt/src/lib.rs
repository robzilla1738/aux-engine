#![forbid(unsafe_code)]
// XPath expressions and XSLT instructions are direct spec-algorithm match dispatchers; numeric
// coercions are required because XPath 1.0 exposes only IEEE-754 doubles.
#![allow(clippy::too_many_lines, clippy::cast_precision_loss)]

//! Pure-safe-Rust `XPath` 1.0 and XSLT 1.0 processing for Aux Engine.
//!
//! The implementation is owned by Aux Engine and operates directly on the strict `ae-xml` tree.
//! It implements the `XPath` node-set/scalar coercion model, location paths, predicates, core
//! functions, template matching, modes, variables/parameters, AVTs, copying, sorting, and keys.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Arc;

use ae_xml::{XmlDocument, XmlName, XmlNodeKind, XmlParser};

mod assemble;
mod docs;
mod number;
mod xpath;
use docs::DocSet;
use number::{apply_decimal_format_attribute, empty_decimal_formats, format_xsl_numbers};
use xpath::{
    EvalEnv, GlobalLookup, KeyLookup, XNode, XPathValue, evaluate_xpath_expression,
    evaluate_xpath_expression_at, string_value, xpath_parse_number, xpath_round,
    xslt_pattern_matches,
};

/// `XPath` and XSLT recursion backstop.
///
/// XSLT 1.0 and `XPath` 1.0 do not define a feature limit on template or expression
/// depth. Non-terminating templates are rejected by cycle detection. This ceiling
/// exists only so a terminating walk that is deeper than the process stack can return
/// an error instead of aborting. It is stack protection, not a stylesheet limit.
pub(crate) const STACK_PROTECTION_LIMIT: usize = 16_384;

/// Stack reserved for one public transform or `XPath` evaluation.
///
/// Unoptimized frames are large. [`STACK_PROTECTION_LIMIT`] has to fit here so a walk that
/// reaches the ceiling returns an error instead of aborting. Nested evaluation stays on this
/// stack and does not start another thread.
const STACK_PROTECTION_BYTES: usize = 256 * 1024 * 1024;

fn with_stack_protection<T: Send>(work: impl FnOnce() -> T + Send) -> Result<T, XsltError> {
    std::thread::scope(|scope| {
        let handle = std::thread::Builder::new()
            .stack_size(STACK_PROTECTION_BYTES)
            .spawn_scoped(scope, work)
            .map_err(|error| {
                XsltError::new(format!("XSLT stack protection could not start: {error}"))
            })?;
        match handle.join() {
            Ok(value) => Ok(value),
            Err(payload) => std::panic::resume_unwind(payload),
        }
    })
}

pub(crate) const XSLT_NAMESPACE: &str = "http://www.w3.org/1999/XSL/Transform";

/// Loads a stylesheet or a `document()` source.
///
/// The crate does not resolve or fetch URIs. `href` is the literal reference.
/// `base` is the href of the stylesheet or document that contains the reference, or
/// `""` for the main stylesheet or the primary source. A missing document and a cycle
/// are errors. The transform runs on a protected stack thread, so the loader is `Send`.
pub trait StylesheetLoader: Send {
    /// # Errors
    /// Returns an error when `href` cannot be loaded.
    fn load(&mut self, href: &str, base: &str) -> Result<String, XsltError>;
}

struct RejectingLoader;

impl StylesheetLoader for RejectingLoader {
    fn load(&mut self, href: &str, _base: &str) -> Result<String, XsltError> {
        Err(XsltError::new(format!(
            "no stylesheet loader supplied for href {href:?}"
        )))
    }
}

/// 1-based `XPath` context position and size (`position()` and `last()`).
#[derive(Debug, Clone, Copy)]
struct EvalPosition {
    position: usize,
    size: usize,
}

impl EvalPosition {
    const SINGLE: Self = Self {
        position: 1,
        size: 1,
    };
}

/// The template rule currently being instantiated. Spec: XSLT 1.0 §5.6.
#[derive(Clone, Copy)]
struct CurrentRule {
    precedence: u32,
    /// Lowest precedence imported into the stylesheet that contains this rule.
    import_floor: u32,
}

/// Read-only execution context threaded through XSLT template and instruction evaluation.
///
/// `'a` is the document-set borrow. `'b` is the stylesheet and variable borrow. They differ
/// because [`DocSet`] holds the loader for the whole transform.
#[derive(Clone, Copy)]
struct ExecContext<'a, 'b> {
    docs: &'a DocSet<'a>,
    node: XNode,
    pos: EvalPosition,
    mode: Option<&'b str>,
    globals: &'b BTreeMap<String, Value>,
    /// Lazy top-level binding lookup while the global values map is still being built.
    global_lookup: Option<&'b dyn GlobalLookup>,
    current_rule: Option<CurrentRule>,
    /// Href of the stylesheet module that contains the instruction being evaluated.
    module_base: &'a str,
}

impl<'a, 'b> ExecContext<'a, 'b> {
    fn with_node(self, node: XNode, pos: EvalPosition) -> Self {
        Self { node, pos, ..self }
    }
    fn with_mode(self, mode: Option<&'b str>) -> Self {
        Self { mode, ..self }
    }
    fn with_rule(self, current_rule: Option<CurrentRule>) -> Self {
        Self {
            current_rule,
            ..self
        }
    }
    fn with_module(self, module_base: &'a str) -> Self {
        Self {
            module_base,
            ..self
        }
    }
    fn doc(self) -> Arc<XmlDocument> {
        self.docs.get(self.node.doc_id())
    }
    fn doc_of(self, node: XNode) -> Arc<XmlDocument> {
        self.docs.get(node.doc_id())
    }
}

/// `XPath`/`XSLT` processing error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XsltError {
    pub message: String,
}
impl XsltError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}
impl core::fmt::Display for XsltError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for XsltError {}

type Value = XPathValue;

fn xnode_parent(doc: &XmlDocument, node: XNode) -> Option<XNode> {
    match node {
        XNode::Tree { index, .. } => doc.parent(index).map(|parent| node.child(parent)),
        XNode::Attribute { owner, .. } | XNode::Namespace { owner, .. } => Some(node.child(owner)),
    }
}

/// `XPath` `round` result used by `xsl:number`. Spec: XSLT 1.0 §7.7. Only a positive integer can be formatted.
fn positive_xsl_integer(rounded: f64) -> Result<usize, XsltError> {
    if !rounded.is_finite() || rounded < 1.0 {
        return Err(XsltError::new("xsl:number value is not a positive integer"));
    }
    let rendered = format!("{rounded:.0}");
    rendered
        .parse::<usize>()
        .map_err(|_| XsltError::new("xsl:number value is out of range"))
}

/// Default `count` for `xsl:number`: same node type and, when the node has one, the same expanded name.
/// Spec: XSLT 1.0 §7.7.
fn same_number_node(doc: &XmlDocument, candidate: XNode, current: XNode) -> bool {
    match (candidate, current) {
        (XNode::Tree { index: left, .. }, XNode::Tree { index: right, .. }) => {
            match (doc.node_kind(left), doc.node_kind(right)) {
                (Some(XmlNodeKind::Element), Some(XmlNodeKind::Element)) => {
                    let Some(left) = doc.element(left) else {
                        return false;
                    };
                    let Some(right) = doc.element(right) else {
                        return false;
                    };
                    left.name.namespace == right.name.namespace
                        && left.name.local == right.name.local
                }
                (
                    Some(XmlNodeKind::ProcessingInstruction),
                    Some(XmlNodeKind::ProcessingInstruction),
                ) => {
                    doc.processing_instruction(left).map(|parts| parts.0)
                        == doc.processing_instruction(right).map(|parts| parts.0)
                }
                (Some(kind), Some(other)) => {
                    kind == other
                        && matches!(
                            kind,
                            XmlNodeKind::Text
                                | XmlNodeKind::Comment
                                | XmlNodeKind::Document
                                | XmlNodeKind::Doctype
                        )
                }
                _ => false,
            }
        }
        (
            XNode::Attribute {
                owner: left_owner,
                index: left_index,
                ..
            },
            XNode::Attribute {
                owner: right_owner,
                index: right_index,
                ..
            },
        ) => {
            let Some(left) = doc
                .element(left_owner)
                .and_then(|element| element.attributes.get(left_index))
            else {
                return false;
            };
            let Some(right) = doc
                .element(right_owner)
                .and_then(|element| element.attributes.get(right_index))
            else {
                return false;
            };
            left.name.namespace == right.name.namespace && left.name.local == right.name.local
        }
        (
            XNode::Namespace {
                owner: left_owner,
                index: left_index,
                ..
            },
            XNode::Namespace {
                owner: right_owner,
                index: right_index,
                ..
            },
        ) => {
            xpath::namespace_node_parts(doc, left_owner, left_index).0
                == xpath::namespace_node_parts(doc, right_owner, right_index).0
        }
        _ => false,
    }
}

fn source_name(doc: &XmlDocument, node: XNode) -> String {
    match node {
        XNode::Tree { index, .. } => doc.element(index).map_or_else(String::new, |e| {
            qname(e.name.prefix.as_deref(), &e.name.local)
        }),
        XNode::Attribute { owner, index, .. } => doc
            .element(owner)
            .and_then(|e| e.attributes.get(index))
            .map_or_else(String::new, |a| {
                qname(a.name.prefix.as_deref(), &a.name.local)
            }),
        XNode::Namespace { owner, index, .. } => doc
            .element(owner)
            .and_then(|e| e.namespace_declarations.get(index))
            .and_then(|(prefix, _)| prefix.clone())
            .unwrap_or_default(),
    }
}

enum CopyWork {
    Node(XNode),
    End,
}

struct PartialResultElement {
    name: String,
    namespace_declarations: Vec<(Option<String>, Option<String>)>,
    attributes: Vec<(String, String)>,
    children: Vec<ResultNode>,
}

fn place_result(roots: &mut Vec<ResultNode>, stack: &mut [PartialResultElement], node: ResultNode) {
    if let Some(parent) = stack.last_mut() {
        parent.children.push(node);
    } else {
        roots.push(node);
    }
}

/// In-scope namespace nodes of a source element, nearest declaration wins.
///
/// Spec: XSLT 1.0 §7.1.1, §7.5, and `XPath` 1.0 §5.4. A copied element keeps all namespace
/// nodes it has in the source tree, not only declarations written on that element tag.
fn source_element_namespaces(
    doc: &XmlDocument,
    element_node: usize,
) -> Vec<(Option<String>, Option<String>)> {
    let mut map: BTreeMap<Option<String>, Option<String>> = BTreeMap::new();
    let mut current = Some(element_node);
    while let Some(node) = current {
        if let Some(element) = doc.element(node) {
            for (prefix, uri) in &element.namespace_declarations {
                map.entry(prefix.clone()).or_insert_with(|| uri.clone());
            }
        }
        current = doc.parent(node);
    }
    map.retain(|prefix, _| !matches!(prefix.as_deref(), Some("xml" | "xmlns")));
    if let Some(element) = doc.element(element_node) {
        let mut ensure = |prefix: Option<String>, uri: &Option<String>| {
            if let Some(uri) = uri
                && uri != "http://www.w3.org/2000/xmlns/"
                && prefix.as_deref() != Some("xml")
                && prefix.as_deref() != Some("xmlns")
            {
                map.entry(prefix).or_insert_with(|| Some(uri.clone()));
            }
        };
        ensure(element.name.prefix.clone(), &element.name.namespace);
        for attribute in &element.attributes {
            if attribute.name.namespace.is_some() {
                ensure(attribute.name.prefix.clone(), &attribute.name.namespace);
            }
        }
    }
    map.into_iter().collect()
}

fn copy_source_xnode(doc: &XmlDocument, node: XNode, deep: bool) -> ResultFragment {
    if !deep {
        return match node {
            XNode::Tree { index, .. } => match doc.node_kind(index) {
                Some(XmlNodeKind::Element) => {
                    let Some(element) = doc.element(index) else {
                        return ResultFragment::default();
                    };
                    ResultFragment::node(ResultNode::Element {
                        name: qname(element.name.prefix.as_deref(), &element.name.local),
                        namespace_declarations: source_element_namespaces(doc, index),
                        attributes: Vec::new(),
                        children: Vec::new(),
                    })
                }
                Some(XmlNodeKind::Text) => {
                    ResultFragment::text(doc.text(index).unwrap_or(""), false)
                }
                Some(XmlNodeKind::Comment) => ResultFragment::node(ResultNode::Comment(
                    doc.comment(index).unwrap_or("").to_owned(),
                )),
                Some(XmlNodeKind::ProcessingInstruction) => {
                    let (target, data) = doc.processing_instruction(index).unwrap_or(("", ""));
                    ResultFragment::node(ResultNode::ProcessingInstruction {
                        target: target.to_owned(),
                        data: data.to_owned(),
                    })
                }
                _ => ResultFragment::default(),
            },
            XNode::Attribute { .. } => {
                let declaration = match node {
                    XNode::Attribute { owner, index, .. } => doc
                        .element(owner)
                        .and_then(|element| element.attributes.get(index))
                        .and_then(|attribute| {
                            attribute
                                .name
                                .prefix
                                .clone()
                                .zip(attribute.name.namespace.clone())
                        }),
                    _ => None,
                };
                ResultFragment::attribute(
                    source_name(doc, node),
                    string_value(doc, node),
                    declaration,
                )
            }
            XNode::Namespace { .. } => ResultFragment::text(string_value(doc, node), false),
        };
    }

    let mut roots = Vec::new();
    let mut stack: Vec<PartialResultElement> = Vec::new();
    let mut work = vec![CopyWork::Node(node)];
    while let Some(item) = work.pop() {
        match item {
            CopyWork::End => {
                if let Some(part) = stack.pop() {
                    place_result(
                        &mut roots,
                        &mut stack,
                        ResultNode::Element {
                            name: part.name,
                            namespace_declarations: part.namespace_declarations,
                            attributes: part.attributes,
                            children: part.children,
                        },
                    );
                }
            }
            CopyWork::Node(current) => match current {
                XNode::Tree { index, .. } => match doc.node_kind(index) {
                    Some(XmlNodeKind::Element) => {
                        let Some(element) = doc.element(index) else {
                            continue;
                        };
                        stack.push(PartialResultElement {
                            name: qname(element.name.prefix.as_deref(), &element.name.local),
                            namespace_declarations: source_element_namespaces(doc, index),
                            attributes: element
                                .attributes
                                .iter()
                                .map(|a| {
                                    (
                                        qname(a.name.prefix.as_deref(), &a.name.local),
                                        a.value.clone(),
                                    )
                                })
                                .collect(),
                            children: Vec::new(),
                        });
                        work.push(CopyWork::End);
                        for child in doc.children(index).iter().rev() {
                            work.push(CopyWork::Node(current.child(*child)));
                        }
                    }
                    Some(XmlNodeKind::Text) => place_result(
                        &mut roots,
                        &mut stack,
                        ResultNode::Text {
                            text: doc.text(index).unwrap_or("").to_owned(),
                            disable_escaping: false,
                        },
                    ),
                    Some(XmlNodeKind::Comment) => place_result(
                        &mut roots,
                        &mut stack,
                        ResultNode::Comment(doc.comment(index).unwrap_or("").to_owned()),
                    ),
                    Some(XmlNodeKind::ProcessingInstruction) => {
                        let (target, data) = doc.processing_instruction(index).unwrap_or(("", ""));
                        place_result(
                            &mut roots,
                            &mut stack,
                            ResultNode::ProcessingInstruction {
                                target: target.to_owned(),
                                data: data.to_owned(),
                            },
                        );
                    }
                    _ => {}
                },
                XNode::Attribute { .. } | XNode::Namespace { .. } => {
                    // Attribute copy events are handled by the copy-of caller at top level;
                    // nested source trees never contain attribute or namespace children.
                }
            },
        }
    }
    let mut fragment = ResultFragment::default();
    for node in roots {
        fragment.events.push(ResultEvent::Node(node));
    }
    fragment
}

fn collect_stylesheet_namespaces(
    doc: &XmlDocument,
    node: usize,
    namespaces: &mut BTreeMap<String, String>,
) {
    if let Some(element) = doc.element(node) {
        for (prefix, uri) in &element.namespace_declarations {
            if let (Some(prefix), Some(uri)) = (prefix, uri) {
                namespaces
                    .entry(prefix.clone())
                    .or_insert_with(|| uri.clone());
            }
        }
    }
    for &child in doc.children(node) {
        collect_stylesheet_namespaces(doc, child, namespaces);
    }
}

/// Result of evaluating an `XPath` expression.
#[derive(Debug, Clone, PartialEq)]
pub enum XPathResult {
    Nodes(Vec<String>),
    String(String),
    Number(f64),
    Boolean(bool),
    Empty,
}

fn escape_text(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
fn escape_attr(input: &str) -> String {
    // Spec: XSLT 1.0 §7.1.3 and §16.1. Literal tabs/newlines/CRs in an attribute value
    // would be normalized to spaces by an XML parser, so they must be character references.
    escape_text(input)
        .replace('"', "&quot;")
        .replace('\t', "&#9;")
        .replace('\n', "&#10;")
        .replace('\r', "&#13;")
}
fn qname(prefix: Option<&str>, local: &str) -> String {
    prefix.map_or_else(|| local.to_owned(), |p| format!("{p}:{local}"))
}

fn xml_name_start(c: char) -> bool {
    matches!(c,
        'A'..='Z' | '_' | 'a'..='z'
        | '\u{c0}'..='\u{d6}' | '\u{d8}'..='\u{f6}' | '\u{f8}'..='\u{2ff}'
        | '\u{370}'..='\u{37d}' | '\u{37f}'..='\u{1fff}'
        | '\u{200c}'..='\u{200d}' | '\u{2070}'..='\u{218f}'
        | '\u{2c00}'..='\u{2fef}' | '\u{3001}'..='\u{d7ff}'
        | '\u{f900}'..='\u{fdcf}' | '\u{fdf0}'..='\u{fffd}'
        | '\u{10000}'..='\u{effff}')
}
fn xml_name_char(c: char) -> bool {
    xml_name_start(c)
        || matches!(c, '-' | '.' | '0'..='9' | '\u{b7}' | '\u{300}'..='\u{36f}' | '\u{203f}'..='\u{2040}')
}
fn valid_ncname(input: &str) -> bool {
    let mut chars = input.chars();
    chars.next().is_some_and(xml_name_start) && chars.all(xml_name_char)
}
fn split_valid_qname(input: &str) -> Result<(Option<&str>, &str), XsltError> {
    let invalid = || XsltError::new(format!("invalid QName {input:?}"));
    if input.is_empty() || input.matches(':').count() > 1 {
        return Err(invalid());
    }
    let (prefix, local) = input
        .split_once(':')
        .map_or((None, input), |(p, l)| (Some(p), l));
    if local.is_empty()
        || !valid_ncname(local)
        || prefix.is_some_and(|p| p.is_empty() || !valid_ncname(p))
    {
        return Err(invalid());
    }
    Ok((prefix, local))
}

/// Node in the XSLT result tree. Unlike the previous string-concatenation engine, elements stay
/// open long enough for `xsl:attribute` and node-copying instructions to obey XSLT semantics.
#[derive(Debug, Clone, PartialEq)]
enum ResultNode {
    Element {
        name: String,
        namespace_declarations: Vec<(Option<String>, Option<String>)>,
        attributes: Vec<(String, String)>,
        children: Vec<ResultNode>,
    },
    Text {
        text: String,
        disable_escaping: bool,
    },
    Comment(String),
    ProcessingInstruction {
        target: String,
        data: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
enum ResultEvent {
    Node(ResultNode),
    Attribute {
        name: String,
        value: String,
        /// Optional `(prefix, namespace URI)` declaration required by this attribute.
        declaration: Option<(String, String)>,
    },
}

#[derive(Debug, Default, Clone, PartialEq)]
struct ResultFragment {
    events: Vec<ResultEvent>,
}

impl ResultFragment {
    fn node(node: ResultNode) -> Self {
        Self {
            events: vec![ResultEvent::Node(node)],
        }
    }

    fn text(text: impl Into<String>, disable_escaping: bool) -> Self {
        Self::node(ResultNode::Text {
            text: text.into(),
            disable_escaping,
        })
    }

    fn attribute(
        name: impl Into<String>,
        value: impl Into<String>,
        declaration: Option<(String, String)>,
    ) -> Self {
        Self {
            events: vec![ResultEvent::Attribute {
                name: name.into(),
                value: value.into(),
                declaration,
            }],
        }
    }

    fn append(&mut self, mut other: Self) {
        self.events.append(&mut other.events);
    }

    /// XSLT result-tree-fragment string conversion: concatenation of descendant text nodes.
    fn string_value(&self) -> String {
        let mut out = String::new();
        for event in &self.events {
            if let ResultEvent::Node(node) = event {
                result_text_nodes(node, &mut out);
            }
        }
        out
    }

    /// Deeply copies the node events of a result-tree fragment for `xsl:copy-of`.
    fn copy_nodes(&self) -> Result<Self, XsltError> {
        let mut out = Self::default();
        for event in &self.events {
            match event {
                ResultEvent::Node(node) => out.events.push(ResultEvent::Node(node.clone())),
                ResultEvent::Attribute { name, .. } => {
                    return Err(XsltError::new(format!(
                        "cannot copy result-tree attribute {name} without a containing element"
                    )));
                }
            }
        }
        Ok(out)
    }

    /// Concatenates generated text. Markup-generating nodes are a type error in contexts such as
    /// attribute values, comments, and processing instructions.
    fn text_value(&self) -> Result<String, XsltError> {
        let mut out = String::new();
        for event in &self.events {
            match event {
                ResultEvent::Node(ResultNode::Text { text, .. }) => out.push_str(text),
                ResultEvent::Node(_) => {
                    return Err(XsltError::new(
                        "result fragment cannot contain nodes in a string-only context",
                    ));
                }
                ResultEvent::Attribute { .. } => {
                    return Err(XsltError::new(
                        "attribute node is not valid in a string-only context",
                    ));
                }
            }
        }
        Ok(out)
    }

    /// Consumes the fragment as children of `element`, applying attributes while the element is
    /// still open and rejecting attributes generated after non-attribute content.
    fn consume_into_element(self, element: &mut ResultNode) -> Result<(), XsltError> {
        let ResultNode::Element {
            namespace_declarations,
            attributes,
            children,
            ..
        } = element
        else {
            return Err(XsltError::new("internal result node is not an element"));
        };
        for event in self.events {
            match event {
                ResultEvent::Attribute {
                    name,
                    value,
                    declaration,
                } => {
                    if !children.is_empty() {
                        return Err(XsltError::new(
                            "xsl:attribute cannot be generated after element content",
                        ));
                    }
                    if let Some((prefix, uri)) = declaration {
                        if let Some((_, existing)) = namespace_declarations
                            .iter()
                            .find(|(declared, _)| declared.as_deref() == Some(prefix.as_str()))
                        {
                            if existing.as_deref() != Some(uri.as_str()) {
                                return Err(XsltError::new(format!(
                                    "attribute prefix {prefix} conflicts with an existing namespace binding"
                                )));
                            }
                        } else {
                            namespace_declarations.push((Some(prefix), Some(uri)));
                        }
                    }
                    if let Some(existing) = attributes.iter_mut().find(|(n, _)| *n == name) {
                        existing.1 = value;
                    } else {
                        attributes.push((name, value));
                    }
                }
                ResultEvent::Node(node) => children.push(node),
            }
        }
        Ok(())
    }

    fn finish_root(self) -> Result<Vec<ResultNode>, XsltError> {
        let mut nodes = Vec::new();
        for event in self.events {
            match event {
                ResultEvent::Node(node) => nodes.push(node),
                ResultEvent::Attribute { name, .. } => {
                    return Err(XsltError::new(format!(
                        "attribute {name} was generated without a containing result element"
                    )));
                }
            }
        }
        Ok(nodes)
    }
}

fn result_text_nodes(node: &ResultNode, out: &mut String) {
    match node {
        ResultNode::Element { children, .. } => {
            for child in children {
                result_text_nodes(child, out);
            }
        }
        ResultNode::Text { text, .. } => out.push_str(text),
        ResultNode::Comment(_) | ResultNode::ProcessingInstruction { .. } => {}
    }
}

fn serialize_result_node(node: &ResultNode, method: &str, out: &mut String, raw_text: bool) {
    if method == "text" {
        result_text_nodes(node, out);
        return;
    }
    match node {
        ResultNode::Element {
            name,
            namespace_declarations,
            attributes,
            children,
        } => {
            out.push('<');
            out.push_str(name);
            for (prefix, uri) in namespace_declarations {
                let Some(uri) = uri else {
                    // Spec: Namespaces in XML 1.0 §6.2. Default-namespace undeclaration is
                    // significant when copying a subtree into a default namespace.
                    if prefix.is_none() {
                        out.push_str(" xmlns=\"\"");
                    }
                    continue;
                };
                let xmlns = prefix
                    .as_ref()
                    .map_or_else(|| "xmlns".to_owned(), |p| format!("xmlns:{p}"));
                let _ = write!(out, " {xmlns}=\"{}\"", escape_attr(uri));
            }
            for (attr, value) in attributes {
                let _ = write!(out, " {attr}=\"{}\"", escape_attr(value));
            }
            if children.is_empty() && method == "xml" {
                out.push_str("/>");
                return;
            }
            out.push('>');
            let html_name = (!name.contains(':')).then(|| name.to_ascii_lowercase());
            for child in children {
                serialize_result_node(
                    child,
                    method,
                    out,
                    raw_text
                        || (method == "html"
                            && html_name
                                .as_deref()
                                .is_some_and(|html| matches!(html, "script" | "style"))),
                );
            }
            let html_void = method == "html"
                && html_name.as_deref().is_some_and(|html| {
                    matches!(
                        html,
                        "area"
                            | "base"
                            | "basefont"
                            | "br"
                            | "col"
                            | "embed"
                            | "frame"
                            | "hr"
                            | "img"
                            | "input"
                            | "isindex"
                            | "link"
                            | "meta"
                            | "param"
                            | "source"
                            | "track"
                            | "wbr"
                    )
                });
            if !html_void {
                let _ = write!(out, "</{name}>");
            }
        }
        ResultNode::Text {
            text,
            disable_escaping,
        } => {
            if *disable_escaping || raw_text {
                out.push_str(text);
            } else {
                out.push_str(&escape_text(text));
            }
        }
        ResultNode::Comment(data) => {
            let _ = write!(out, "<!--{data}-->");
        }
        ResultNode::ProcessingInstruction { target, data } => {
            if data.is_empty() {
                let terminator = if method == "html" { ">" } else { "?>" };
                let _ = write!(out, "<?{target}{terminator}");
            } else {
                let terminator = if method == "html" { ">" } else { "?>" };
                let _ = write!(out, "<?{target} {data}{terminator}");
            }
        }
    }
}

fn serialize_result_tree(nodes: &[ResultNode], method: &str) -> String {
    let mut out = String::new();
    for node in nodes {
        serialize_result_node(node, method, &mut out, false);
    }
    out
}

fn serialize_xnode(doc: &XmlDocument, node: XNode) -> String {
    match node {
        XNode::Tree { index, .. } => serialize_node(doc, index),
        XNode::Attribute { owner, index, .. } => doc
            .element(owner)
            .and_then(|e| e.attributes.get(index))
            .map_or_else(String::new, |a| a.value.clone()),
        XNode::Namespace { owner, index, .. } => doc
            .element(owner)
            .and_then(|e| e.namespace_declarations.get(index))
            .map_or_else(String::new, |(_, uri)| uri.clone().unwrap_or_default()),
    }
}

fn serialize_node(doc: &XmlDocument, node: usize) -> String {
    if let Some(text) = doc.text(node) {
        return escape_text(text);
    }
    let Some(el) = doc.element(node) else {
        return String::new();
    };
    let q = qname(el.name.prefix.as_deref(), &el.name.local);
    let mut out = format!("<{q}");
    for (prefix, uri) in &el.namespace_declarations {
        if let Some(uri) = uri {
            let name = prefix
                .as_ref()
                .map_or_else(|| "xmlns".to_owned(), |p| format!("xmlns:{p}"));
            let _ = write!(out, " {name}=\"{}\"", escape_attr(uri));
        } else if prefix.is_none() {
            out.push_str(" xmlns=\"\"");
        }
    }
    for a in &el.attributes {
        let n = qname(a.name.prefix.as_deref(), &a.name.local);
        let _ = write!(out, " {n}=\"{}\"", escape_attr(&a.value));
    }
    out.push('>');
    for c in doc.children(node) {
        out.push_str(&serialize_node(doc, *c));
    }
    let _ = write!(out, "</{q}>");
    out
}

fn collect_document_namespaces(
    doc: &XmlDocument,
    node: usize,
    namespaces: &mut BTreeMap<String, String>,
) {
    if let Some(element) = doc.element(node) {
        for (prefix, uri) in &element.namespace_declarations {
            if let (Some(prefix), Some(uri)) = (prefix, uri) {
                namespaces
                    .entry(prefix.clone())
                    .or_insert_with(|| uri.clone());
            }
        }
    }
    for &child in doc.children(node) {
        collect_document_namespaces(doc, child, namespaces);
    }
}

/// Evaluates an `XPath` 1.0 expression against strict XML input.
///
/// # Errors
/// Returns an error for XML or `XPath` syntax/evaluation failures.
pub fn evaluate_xpath(source_xml: &str, expression: &str) -> Result<XPathResult, XsltError> {
    with_stack_protection(|| evaluate_xpath_on_stack(source_xml, expression))?
}

fn evaluate_xpath_on_stack(source_xml: &str, expression: &str) -> Result<XPathResult, XsltError> {
    let doc =
        Arc::new(XmlParser::parse_document(source_xml).map_err(|e| XsltError::new(e.to_string()))?);
    let mut loader = RejectingLoader;
    let docs = DocSet::new(Arc::clone(&doc), None, BTreeMap::new(), &mut loader);
    let variables = BTreeMap::new();
    let mut namespaces = BTreeMap::new();
    collect_document_namespaces(&doc, 0, &mut namespaces);
    let env = EvalEnv {
        docs: &docs,
        namespaces: &namespaces,
        decimal_formats: empty_decimal_formats(),
        key_lookup: None,
        global_lookup: None,
        module_base: "",
    };
    match evaluate_xpath_expression(&env, expression, XNode::tree(0), &variables)? {
        XPathValue::Nodes(nodes) => {
            if nodes.is_empty() {
                Ok(XPathResult::Empty)
            } else {
                Ok(XPathResult::Nodes(
                    nodes.iter().map(|x| serialize_xnode(&doc, *x)).collect(),
                ))
            }
        }
        XPathValue::ResultTreeFragment(fragment) => {
            Ok(XPathResult::String(fragment.string_value()))
        }
        XPathValue::String(s) => Ok(XPathResult::String(s)),
        XPathValue::Number(n) => Ok(XPathResult::Number(n)),
        XPathValue::Boolean(b) => Ok(XPathResult::Boolean(b)),
    }
}

#[derive(Debug, Clone)]
struct KeyDefinition {
    /// Expanded key name: namespace URI, NUL, local name. Spec: XSLT 1.0 §2.4 and §12.2.
    name_key: String,
    pattern: String,
    use_expression: String,
    /// Stylesheet element that declared the key. Its module is the `use` expression's base.
    node: usize,
}

/// Expanded element `NameTest` for `xsl:strip-space` / `xsl:preserve-space`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StripNameTest {
    Any,
    NamespaceWildcard(String),
    /// Empty namespace means no namespace (unprefixed `QName` in `XPath` 1.0).
    Name {
        namespace: String,
        local: String,
    },
}

/// One `xsl:strip-space` / `xsl:preserve-space` `NameTest`. Spec: XSLT 1.0 §3.4.
#[derive(Debug, Clone)]
struct StripRule {
    test: StripNameTest,
    preserve: bool,
    precedence: u32,
    priority: f64,
    order: usize,
}

/// One `xsl:attribute-set` definition. Spec: XSLT 1.0 §7.1.4.
#[derive(Debug, Clone)]
struct AttributeSetDef {
    node: usize,
    precedence: u32,
    order: usize,
}

#[derive(Debug, Clone)]
struct Template {
    pattern: String,
    mode: Option<String>,
    priority: f64,
    node: usize,
    order: usize,
    /// XSLT 1.0 §2.6.7. Higher import precedence wins before priority and order.
    precedence: u32,
    /// Lowest precedence imported into the stylesheet that contains this rule.
    import_floor: u32,
}

#[derive(Debug, Clone)]
struct CallFrame {
    /// `None` is a built-in template rule (XSLT 1.0 §5.8).
    template: Option<usize>,
    node: XNode,
    params: BTreeMap<String, Value>,
}

struct CallGuard<'a> {
    calls: &'a RefCell<Vec<CallFrame>>,
}

impl Drop for CallGuard<'_> {
    fn drop(&mut self) {
        self.calls.borrow_mut().pop();
    }
}

type KeyPartition = BTreeMap<String, Vec<XNode>>;
type KeyCache = BTreeMap<(u32, String), KeyPartition>;
type NamespaceDeclarations = Vec<(Option<String>, Option<String>)>;

/// Compiled XSLT stylesheet.
#[derive(Debug)]
pub struct XsltStylesheet {
    templates: Vec<Template>,
    named_templates: BTreeMap<String, usize>,
    key_definitions: Vec<KeyDefinition>,
    /// Cached key partitions per `(document id, expanded key name)`. Spec: XSLT 1.0 §12.2.
    key_cache: RefCell<KeyCache>,
    /// Keys currently being built, for recursive `key()` detection.
    key_building: RefCell<Vec<(u32, String)>>,
    strip_rules: Vec<StripRule>,
    /// Expanded attribute-set name -> definitions in ascending precedence/document order.
    attribute_sets: BTreeMap<String, Vec<AttributeSetDef>>,
    top_level_bindings: Vec<usize>,
    source: Arc<XmlDocument>,
    /// Top-level element → href of the module that contributed it. The main sheet is `""`.
    module_bases: BTreeMap<usize, String>,
    namespaces: BTreeMap<String, String>,
    decimal_formats: BTreeMap<String, number::DecimalFormat>,
    output_method: String,
    omit_xml_declaration: bool,
    /// Active template applications. Cycle detection, not a feature limit.
    calls: RefCell<Vec<CallFrame>>,
}

/// Sort-key order for `data-type="number"`.
///
/// Spec: XSLT 1.0 §10 and `XPath` 1.0 §3.4. NaN sorts before every number. IEEE-754
/// equality treats −0 and +0 as the same key; `total_cmp` does not.
#[allow(clippy::float_cmp)]
fn xpath_number_ordering(left: f64, right: f64) -> std::cmp::Ordering {
    if left.is_nan() {
        return if right.is_nan() {
            std::cmp::Ordering::Equal
        } else {
            std::cmp::Ordering::Less
        };
    }
    if right.is_nan() || left > right {
        return std::cmp::Ordering::Greater;
    }
    if left == right {
        std::cmp::Ordering::Equal
    } else {
        std::cmp::Ordering::Less
    }
}

/// Text sort for `xsl:sort`. Spec: XSLT 1.0 §10.
///
/// The primary key is Unicode simple case mapping. `case-order` breaks ties.
/// `lang` does not select another collation; this crate has no collation data.
fn sort_text_ordering(left: &str, right: &str, upper_first: bool) -> std::cmp::Ordering {
    match case_fold(left).cmp(&case_fold(right)) {
        std::cmp::Ordering::Equal => case_order_tie(left, right, upper_first),
        ordering => ordering,
    }
}

fn case_fold(input: &str) -> String {
    input.chars().flat_map(char::to_lowercase).collect()
}

fn case_order_tie(left: &str, right: &str, upper_first: bool) -> std::cmp::Ordering {
    let rank = |ch: char| -> u8 {
        if ch.is_uppercase() {
            u8::from(!upper_first)
        } else if ch.is_lowercase() {
            u8::from(upper_first)
        } else {
            2
        }
    };
    let mut left_chars = left.chars();
    let mut right_chars = right.chars();
    loop {
        match (left_chars.next(), right_chars.next()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(left_ch), Some(right_ch)) => {
                if left_ch == right_ch {
                    continue;
                }
                let left_rank = rank(left_ch);
                let right_rank = rank(right_ch);
                if left_rank != right_rank {
                    return left_rank.cmp(&right_rank);
                }
                return left_ch.cmp(&right_ch);
            }
        }
    }
}

struct SortKey {
    value: String,
    numeric: bool,
    descending: bool,
    upper_first: bool,
}

fn template_outranks(candidate: &Template, incumbent: &Template) -> bool {
    // Spec: XSLT 1.0 §5.5. Import precedence eliminates lower-precedence rules
    // before priority, and equal priority keeps the later rule in document order.
    candidate.precedence > incumbent.precedence
        || (candidate.precedence == incumbent.precedence
            && (candidate.priority > incumbent.priority
                || (candidate.priority.total_cmp(&incumbent.priority)
                    == std::cmp::Ordering::Equal
                    && candidate.order >= incumbent.order)))
}

#[allow(clippy::float_cmp)]
fn params_match(left: &BTreeMap<String, Value>, right: &BTreeMap<String, Value>) -> bool {
    left.len() == right.len()
        && left.iter().all(|(name, value)| {
            right
                .get(name)
                .is_some_and(|other| value_match(value, other))
        })
}

#[allow(clippy::float_cmp)]
fn value_match(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => {
            left == right || (left.is_nan() && right.is_nan())
        }
        (Value::Nodes(left), Value::Nodes(right)) => left == right,
        (Value::String(left), Value::String(right)) => left == right,
        (Value::Boolean(left), Value::Boolean(right)) => left == right,
        (Value::ResultTreeFragment(left), Value::ResultTreeFragment(right)) => left == right,
        _ => false,
    }
}

fn namespace_binding_at(doc: &XmlDocument, mut node: usize, prefix: &str) -> Option<String> {
    if prefix == "xml" {
        return Some("http://www.w3.org/XML/1998/namespace".to_owned());
    }
    loop {
        if let Some(element) = doc.element(node) {
            for (declared, uri) in &element.namespace_declarations {
                if declared.as_deref() == Some(prefix) {
                    return uri.clone();
                }
            }
        }
        let parent = doc.parent(node)?;
        node = parent;
    }
}

fn decimal_format_name_key(
    doc: &XmlDocument,
    node: usize,
    qname: &str,
) -> Result<String, XsltError> {
    let (prefix, local) = split_valid_qname(qname)?;
    let uri = if let Some(prefix) = prefix {
        namespace_binding_at(doc, node, prefix)
            .ok_or_else(|| XsltError::new(format!("unbound namespace prefix {prefix}")))?
    } else {
        String::new()
    };
    Ok(format!("{uri}\u{0}{local}"))
}

/// Parses one `xsl:strip-space` / `xsl:preserve-space` `NameTest` and its default priority.
///
/// Spec: XSLT 1.0 §3.4 and §5.5 (default priority of a `NameTest`).
fn parse_strip_name_test(
    test: &str,
    doc: &XmlDocument,
    node: usize,
) -> Result<(f64, StripNameTest), XsltError> {
    if test == "*" {
        return Ok((-0.5, StripNameTest::Any));
    }
    if let Some(prefix) = test.strip_suffix(":*") {
        if prefix.is_empty() || !valid_ncname(prefix) {
            return Err(XsltError::new(format!(
                "invalid xsl:strip-space NameTest {test:?}"
            )));
        }
        let uri = namespace_binding_at(doc, node, prefix).ok_or_else(|| {
            XsltError::new(format!(
                "unbound namespace prefix {prefix} in xsl:strip-space"
            ))
        })?;
        return Ok((-0.25, StripNameTest::NamespaceWildcard(uri)));
    }
    let (prefix, local) = split_valid_qname(test)?;
    let namespace = match prefix {
        Some(prefix) => namespace_binding_at(doc, node, prefix).ok_or_else(|| {
            XsltError::new(format!(
                "unbound namespace prefix {prefix} in xsl:strip-space"
            ))
        })?,
        None => String::new(),
    };
    Ok((
        0.0,
        StripNameTest::Name {
            namespace,
            local: local.to_owned(),
        },
    ))
}

fn strip_name_test_matches(test: &StripNameTest, name: &XmlName) -> bool {
    match test {
        StripNameTest::Any => true,
        StripNameTest::NamespaceWildcard(uri) => name.namespace.as_deref() == Some(uri.as_str()),
        StripNameTest::Name { namespace, local } => {
            name.local == *local && name.namespace.as_deref().unwrap_or("") == namespace
        }
    }
}

/// Nearest `xml:space` setting on an element or its ancestors.
/// `Some(true)` is `preserve`, `Some(false)` is `default`, `None` is undeclared.
fn xml_space_setting(doc: &XmlDocument, mut node: usize) -> Option<bool> {
    const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
    loop {
        if let Some(value) = doc.attribute(node, Some(XML_NS), "space") {
            match value {
                "preserve" => return Some(true),
                "default" => return Some(false),
                _ => {}
            }
        }
        node = doc.parent(node)?;
    }
}

fn is_stylesheet_whitespace_only(text: &str) -> bool {
    text.chars().all(|c| matches!(c, ' ' | '\t' | '\r' | '\n'))
}

/// Strips whitespace-only text nodes from a stylesheet document as required by XSLT 1.0 §3.4.
///
/// The whitespace-preserving element set for stylesheets is just `xsl:text`; `xml:space`
/// `preserve` still overrides stripping for any other subtree.
pub(crate) fn strip_stylesheet_whitespace(doc: &mut XmlDocument) {
    let mut remove = Vec::new();
    for node in 0..doc.node_count() {
        let Some(text) = doc.text(node) else {
            continue;
        };
        if !is_stylesheet_whitespace_only(text) {
            continue;
        }
        let Some(parent) = doc.parent(node) else {
            continue;
        };
        let Some(parent_element) = doc.element(parent) else {
            continue;
        };
        let is_xsl_text = parent_element.name.namespace.as_deref() == Some(XSLT_NAMESPACE)
            && parent_element.name.local == "text";
        if is_xsl_text || xml_space_setting(doc, parent) == Some(true) {
            continue;
        }
        remove.push(node);
    }
    doc.strip_text_nodes(&remove);
}

impl KeyLookup for XsltStylesheet {
    fn lookup<'a, 'b>(
        &'b self,
        docs: &'a DocSet<'a>,
        context_doc: u32,
        name_key: &str,
        values: &[String],
        variables: &'b BTreeMap<String, Value>,
    ) -> Result<Vec<XNode>, XsltError> {
        let cache_key = (context_doc, name_key.to_owned());
        if let Some(partition) = self.key_cache.borrow().get(&cache_key) {
            let mut out = Vec::new();
            for value in values {
                if let Some(nodes) = partition.get(value) {
                    out.extend(nodes.iter().copied());
                }
            }
            return Ok(out);
        }
        if self
            .key_building
            .borrow()
            .iter()
            .any(|key| key == &cache_key)
        {
            return Err(XsltError::new(
                "recursive key() evaluation during key index build",
            ));
        }
        self.key_building.borrow_mut().push(cache_key.clone());
        let build = (|| -> Result<KeyPartition, XsltError> {
            let document = docs.get(context_doc);
            let mut candidates = Vec::new();
            for index in 0..document.node_count() {
                match document.node_kind(index) {
                    Some(XmlNodeKind::Doctype) | None => continue,
                    Some(_) => {}
                }
                candidates.push(XNode::at(context_doc, index));
                if let Some(element) = document.element(index) {
                    for attribute_index in 0..element.attributes.len() {
                        candidates.push(XNode::Attribute {
                            doc: context_doc,
                            owner: index,
                            index: attribute_index,
                        });
                    }
                }
            }
            let mut partition: KeyPartition = BTreeMap::new();
            for key in &self.key_definitions {
                if key.name_key != name_key {
                    continue;
                }
                let module_base = docs.module_base_at(key.node);
                for candidate in candidates.iter().copied() {
                    let key_ctx = ExecContext {
                        docs,
                        node: candidate,
                        pos: EvalPosition::SINGLE,
                        mode: None,
                        globals: variables,
                        global_lookup: None,
                        current_rule: None,
                        module_base,
                    };
                    if !self.pattern_matches(key_ctx, candidate, &key.pattern, variables)? {
                        continue;
                    }
                    let value = self.eval_at(
                        key_ctx,
                        &key.use_expression,
                        candidate,
                        EvalPosition::SINGLE,
                        variables,
                    )?;
                    let items = match value {
                        Value::Nodes(nodes) => nodes
                            .iter()
                            .map(|node| string_value(&docs.get(node.doc_id()), *node))
                            .collect::<Vec<_>>(),
                        other => vec![other.string(docs)],
                    };
                    for item in items {
                        partition.entry(item).or_default().push(candidate);
                    }
                }
            }
            Ok(partition)
        })();
        self.key_building.borrow_mut().pop();
        let partition = build?;
        let mut out = Vec::new();
        for value in values {
            if let Some(nodes) = partition.get(value) {
                out.extend(nodes.iter().copied());
            }
        }
        self.key_cache.borrow_mut().insert(cache_key, partition);
        Ok(out)
    }
}

#[derive(Debug)]
struct GlobalRuntime<'s, 'a> {
    sheet: &'s XsltStylesheet,
    docs: &'a DocSet<'a>,
    values: RefCell<BTreeMap<String, Value>>,
    resolving: RefCell<Vec<String>>,
}

impl GlobalLookup for GlobalRuntime<'_, '_> {
    fn resolve(&self, name: &str) -> Result<Option<Value>, XsltError> {
        if let Some(value) = self.values.borrow().get(name) {
            return Ok(Some(value.clone()));
        }
        let Some(binding) = self.sheet.global_binding_named(name) else {
            return Ok(None);
        };
        if self.resolving.borrow().iter().any(|active| active == name) {
            return Err(XsltError::new(format!(
                "circular top-level variable dependency involving ${name}"
            )));
        }
        self.resolving.borrow_mut().push(name.to_owned());
        let snapshot = self.values.borrow().clone();
        let result =
            self.sheet
                .instantiate_global_binding(self.docs, binding, &snapshot, Some(self));
        self.resolving.borrow_mut().pop();
        let value = result?;
        self.values
            .borrow_mut()
            .insert(name.to_owned(), value.clone());
        Ok(Some(value))
    }
}

impl XsltStylesheet {
    /// Compiles a strict XML XSLT stylesheet.
    ///
    /// Sheets that use `xsl:import` or `xsl:include` need [`Self::compile_with_loader`].
    ///
    /// # Errors
    /// Returns an error for malformed XML, a stylesheet cycle, or a missing loader.
    pub fn compile(stylesheet_xml: &str) -> Result<Self, XsltError> {
        let mut loader = RejectingLoader;
        Self::compile_with_loader(stylesheet_xml, &mut loader)
    }

    /// Compiles a stylesheet, loading imported and included siblings through `loader`.
    ///
    /// # Errors
    /// Returns an error for malformed XML, a cycle, a conflicting definition, or a loader error.
    pub fn compile_with_loader(
        stylesheet_xml: &str,
        loader: &mut dyn StylesheetLoader,
    ) -> Result<Self, XsltError> {
        let prepared = assemble::prepare(stylesheet_xml, loader)?;
        let mut doc = prepared.document;
        strip_stylesheet_whitespace(&mut doc);
        let precedence = prepared.precedence;
        let module_bases = prepared.module_bases;
        let import_floors = prepared.import_floors;
        let root = doc
            .root_element()
            .ok_or_else(|| XsltError::new("stylesheet lacks document element"))?;
        let mut templates = Vec::new();
        let mut named_templates = BTreeMap::new();
        let mut key_definitions = Vec::new();
        let mut strip_rules = Vec::new();
        let mut attribute_sets: BTreeMap<String, Vec<AttributeSetDef>> = BTreeMap::new();
        let mut top_level_bindings = Vec::new();
        let mut decimal_formats = BTreeMap::new();
        let mut output_method = "xml".to_owned();
        let mut method_rank: Option<(u32, usize)> = None;
        let mut omit_xml_declaration = false;
        let mut omit_rank: Option<(u32, usize)> = None;
        for (order, &n) in doc.children(root).iter().enumerate() {
            let Some(el) = doc.element(n) else { continue };
            if el.name.namespace.as_deref() != Some(XSLT_NAMESPACE) {
                continue;
            }
            let prec = precedence.get(&n).copied().unwrap_or(0);
            match el.name.local.as_str() {
                "template" => {
                    if let Some(name) = doc.attribute(n, None, "name") {
                        if let Some(previous) = named_templates.get(name).copied() {
                            let previous_prec = precedence.get(&previous).copied().unwrap_or(0);
                            if previous_prec == prec {
                                return Err(XsltError::new(format!(
                                    "duplicate named template {name} at the same import precedence"
                                )));
                            }
                            if previous_prec < prec {
                                named_templates.insert(name.to_owned(), n);
                            }
                        } else {
                            named_templates.insert(name.to_owned(), n);
                        }
                    }
                    if let Some(pattern) = doc.attribute(n, None, "match") {
                        let explicit_priority = doc
                            .attribute(n, None, "priority")
                            .and_then(|value| value.parse::<f64>().ok());
                        let mode = doc.attribute(n, None, "mode").map(str::to_owned);
                        // Spec: XSLT 1.0 §5.5 — a pattern containing `|` alternatives is
                        // treated as a set of separate template rules, each with its own
                        // default priority.
                        for alt in split_pattern_union(pattern) {
                            let alt = alt.trim();
                            if alt.is_empty() {
                                continue;
                            }
                            let priority = explicit_priority
                                .unwrap_or_else(|| default_single_pattern_priority(alt));
                            templates.push(Template {
                                pattern: alt.to_owned(),
                                mode: mode.clone(),
                                priority,
                                node: n,
                                order,
                                precedence: prec,
                                import_floor: import_floors.get(&n).copied().unwrap_or(prec),
                            });
                        }
                    }
                }
                "key" => {
                    let name = doc
                        .attribute(n, None, "name")
                        .ok_or_else(|| XsltError::new("xsl:key lacks name"))?;
                    let pattern = doc
                        .attribute(n, None, "match")
                        .ok_or_else(|| XsltError::new("xsl:key lacks match"))?;
                    let use_expression = doc
                        .attribute(n, None, "use")
                        .ok_or_else(|| XsltError::new("xsl:key lacks use"))?;
                    let name_key = decimal_format_name_key(&doc, n, name)?;
                    key_definitions.push(KeyDefinition {
                        name_key,
                        pattern: pattern.to_owned(),
                        use_expression: use_expression.to_owned(),
                        node: n,
                    });
                }
                "strip-space" | "preserve-space" => {
                    let preserve = el.name.local == "preserve-space";
                    let tokens = doc.attribute(n, None, "elements").ok_or_else(|| {
                        XsltError::new("xsl:strip-space or xsl:preserve-space lacks elements")
                    })?;
                    for test in tokens.split_whitespace() {
                        let (priority, parsed) = parse_strip_name_test(test, &doc, n)?;
                        strip_rules.push(StripRule {
                            test: parsed,
                            preserve,
                            precedence: prec,
                            priority,
                            order,
                        });
                    }
                }
                "variable" | "param" => {
                    let name = doc.attribute(n, None, "name").ok_or_else(|| {
                        XsltError::new("top-level variable or parameter lacks name")
                    })?;
                    if let Some(previous) = top_level_bindings
                        .iter()
                        .copied()
                        .find(|binding| doc.attribute(*binding, None, "name") == Some(name))
                    {
                        let previous_prec = precedence.get(&previous).copied().unwrap_or(0);
                        if previous_prec == prec {
                            return Err(XsltError::new(format!(
                                "duplicate top-level variable {name} at the same import precedence"
                            )));
                        }
                        if previous_prec < prec {
                            top_level_bindings.retain(|binding| *binding != previous);
                            top_level_bindings.push(n);
                        }
                    } else {
                        top_level_bindings.push(n);
                    }
                }
                "output" => {
                    let rank = (prec, order);
                    if let Some(method) = doc.attribute(n, None, "method")
                        && method_rank.is_none_or(|previous| rank >= previous)
                    {
                        if !matches!(method, "xml" | "html" | "text") && !method.contains(':') {
                            return Err(XsltError::new(format!(
                                "unsupported xsl:output method {method}"
                            )));
                        }
                        method.clone_into(&mut output_method);
                        method_rank = Some(rank);
                    }
                    if let Some(omit) = doc.attribute(n, None, "omit-xml-declaration")
                        && omit_rank.is_none_or(|previous| rank >= previous)
                    {
                        omit_xml_declaration = omit == "yes";
                        omit_rank = Some(rank);
                    }
                }
                "attribute-set" => {
                    let name = doc
                        .attribute(n, None, "name")
                        .ok_or_else(|| XsltError::new("xsl:attribute-set lacks name"))?;
                    let name_key = decimal_format_name_key(&doc, n, name)?;
                    attribute_sets
                        .entry(name_key)
                        .or_default()
                        .push(AttributeSetDef {
                            node: n,
                            precedence: prec,
                            order,
                        });
                }
                "decimal-format" => {
                    let attributes = doc
                        .element(n)
                        .map_or_default(|element| element.attributes.clone());
                    let mut format = number::DecimalFormat::default();
                    let mut name_key = String::new();
                    for attribute in &attributes {
                        if attribute.name.namespace.is_some() {
                            continue;
                        }
                        if attribute.name.local == "name" {
                            name_key = decimal_format_name_key(&doc, n, &attribute.value)?;
                            continue;
                        }
                        apply_decimal_format_attribute(
                            &mut format,
                            &attribute.name.local,
                            &attribute.value,
                        )?;
                    }
                    format.validate()?;
                    if let Some(existing) = decimal_formats.get(&name_key) {
                        if existing != &format {
                            return Err(XsltError::new(
                                "xsl:decimal-format is declared more than once with different attributes",
                            ));
                        }
                    } else {
                        decimal_formats.insert(name_key, format);
                    }
                }
                _ => {}
            }
        }
        decimal_formats.entry(String::new()).or_default();
        for definitions in attribute_sets.values_mut() {
            definitions.sort_by_key(|definition| (definition.precedence, definition.order));
        }
        let mut namespaces = BTreeMap::new();
        collect_stylesheet_namespaces(&doc, root, &mut namespaces);
        Ok(Self {
            templates,
            named_templates,
            key_definitions,
            key_cache: RefCell::new(BTreeMap::new()),
            key_building: RefCell::new(Vec::new()),
            strip_rules,
            attribute_sets,
            top_level_bindings,
            source: Arc::new(doc),
            module_bases,
            namespaces,
            decimal_formats,
            output_method,
            omit_xml_declaration,
            calls: RefCell::new(Vec::new()),
        })
    }
    fn should_strip_element(&self, doc: &XmlDocument, element: usize) -> bool {
        let Some(name) = doc.element(element).map(|el| el.name.clone()) else {
            return false;
        };
        let mut best: Option<&StripRule> = None;
        for rule in &self.strip_rules {
            if !strip_name_test_matches(&rule.test, &name) {
                continue;
            }
            let outranks = match best {
                None => true,
                Some(incumbent) => {
                    rule.precedence > incumbent.precedence
                        || (rule.precedence == incumbent.precedence
                            && (rule.priority > incumbent.priority
                                || (rule.priority.total_cmp(&incumbent.priority)
                                    == std::cmp::Ordering::Equal
                                    && rule.order >= incumbent.order)))
                }
            };
            if outranks {
                best = Some(rule);
            }
        }
        best.is_some_and(|rule| !rule.preserve)
    }

    fn apply_source_whitespace_stripping(&self, doc: &mut XmlDocument) {
        if self.strip_rules.is_empty() {
            return;
        }
        let mut remove = Vec::new();
        for node in 0..doc.node_count() {
            let Some(text) = doc.text(node) else {
                continue;
            };
            if !is_stylesheet_whitespace_only(text) {
                continue;
            }
            let Some(parent) = doc.parent(node) else {
                continue;
            };
            if doc.element(parent).is_none() || xml_space_setting(doc, parent) == Some(true) {
                continue;
            }
            if self.should_strip_element(doc, parent) {
                remove.push(node);
            }
        }
        doc.strip_text_nodes(&remove);
    }

    fn expression_env<'a, 'b>(&'b self, ctx: ExecContext<'a, 'b>) -> EvalEnv<'a, 'b> {
        EvalEnv {
            docs: ctx.docs,
            namespaces: &self.namespaces,
            decimal_formats: &self.decimal_formats,
            key_lookup: Some(self),
            global_lookup: ctx.global_lookup,
            module_base: ctx.module_base,
        }
    }

    fn eval_at<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        input: &str,
        node: XNode,
        pos: EvalPosition,
        vars: &BTreeMap<String, Value>,
    ) -> Result<Value, XsltError> {
        evaluate_xpath_expression_at(
            &self.expression_env(ctx),
            input,
            node,
            pos.position,
            pos.size,
            vars,
        )
    }

    fn pattern_matches<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        node: XNode,
        pattern: &str,
        vars: &BTreeMap<String, Value>,
    ) -> Result<bool, XsltError> {
        xslt_pattern_matches(&self.expression_env(ctx), node, pattern, vars)
    }

    /// Transforms XML using templates, parameters, modes, variables, and literal result elements.
    ///
    /// `document()` has no loader here, so a non-empty URI is an error.
    ///
    /// # Errors
    /// Returns an error for malformed input or evaluation failures.
    pub fn transform(
        &mut self,
        source_xml: &str,
        parameters: &BTreeMap<String, String>,
    ) -> Result<String, XsltError> {
        let mut loader = RejectingLoader;
        self.transform_with_loader(source_xml, parameters, &mut loader)
    }

    /// Transforms XML, resolving `document()` through `loader`.
    ///
    /// The loader is the one used for `xsl:import` and `xsl:include`. This crate does not
    /// fetch URIs. A missing document, an unresolved fragment, or a load cycle is an error.
    ///
    /// # Errors
    /// Returns an error for malformed input, a loader failure, or evaluation failures.
    pub fn transform_with_loader(
        &mut self,
        source_xml: &str,
        parameters: &BTreeMap<String, String>,
        loader: &mut dyn StylesheetLoader,
    ) -> Result<String, XsltError> {
        self.calls.borrow_mut().clear();
        self.key_cache.borrow_mut().clear();
        self.key_building.borrow_mut().clear();
        with_stack_protection(|| self.transform_on_stack(source_xml, parameters, loader))?
    }

    fn transform_on_stack(
        &mut self,
        source_xml: &str,
        parameters: &BTreeMap<String, String>,
        loader: &mut dyn StylesheetLoader,
    ) -> Result<String, XsltError> {
        let mut parsed =
            XmlParser::parse_document(source_xml).map_err(|e| XsltError::new(e.to_string()))?;
        self.apply_source_whitespace_stripping(&mut parsed);
        let source = Arc::new(parsed);
        let docs = DocSet::new(
            Arc::clone(&source),
            Some(Arc::clone(&self.source)),
            self.module_bases.clone(),
            loader,
        );
        let initial_globals: BTreeMap<String, Value> = parameters
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        let global_names: Vec<String> = self
            .top_level_bindings
            .iter()
            .filter_map(|binding| {
                self.source
                    .attribute(*binding, None, "name")
                    .map(str::to_owned)
            })
            .collect();
        let runtime = GlobalRuntime {
            sheet: self,
            docs: &docs,
            values: RefCell::new(initial_globals),
            resolving: RefCell::new(Vec::new()),
        };
        for name in &global_names {
            runtime.resolve(name)?;
        }
        let vars = runtime.values.borrow().clone();
        let ctx = ExecContext {
            docs: &docs,
            node: XNode::tree(0),
            pos: EvalPosition::SINGLE,
            mode: None,
            globals: &vars,
            global_lookup: Some(&runtime),
            current_rule: None,
            module_base: "",
        };
        let empty_params = BTreeMap::new();
        let fragment = self.apply_xnode(ctx, &empty_params)?;
        let result_nodes = fragment.finish_root()?;
        let body = serialize_result_tree(&result_nodes, &self.output_method);
        if self.output_method == "xml" && !self.omit_xml_declaration {
            Ok(format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n{body}"
            ))
        } else {
            Ok(body)
        }
    }
    fn instantiate_global_binding<'a, 'b>(
        &'b self,
        docs: &'a DocSet<'a>,
        binding: usize,
        vars: &'b BTreeMap<String, Value>,
        global_lookup: Option<&'b dyn GlobalLookup>,
    ) -> Result<Value, XsltError> {
        let ctx = ExecContext {
            docs,
            node: XNode::tree(0),
            pos: EvalPosition::SINGLE,
            mode: None,
            globals: vars,
            global_lookup,
            current_rule: None,
            module_base: docs.module_base_at(binding),
        };
        if let Some(select) = self.source.attribute(binding, None, "select") {
            self.eval_at(ctx, select, XNode::tree(0), EvalPosition::SINGLE, vars)
        } else {
            let mut local_vars = vars.clone();
            let fragment = self.child_sequence(ctx, binding, &mut local_vars)?;
            Ok(Value::ResultTreeFragment(fragment))
        }
    }

    /// Finds a top-level variable or parameter binding by `QName` string.
    fn global_binding_named(&self, name: &str) -> Option<usize> {
        self.top_level_bindings
            .iter()
            .copied()
            .find(|binding| self.source.attribute(*binding, None, "name") == Some(name))
    }

    /// Pushes one template application. The guard pops it on every return path.
    ///
    /// A repeated `(template, node, parameters)` frame is non-termination. The length
    /// check is only [`STACK_PROTECTION_LIMIT`], which protects the process stack.
    fn enter_call(&self, frame: CallFrame) -> Result<CallGuard<'_>, XsltError> {
        {
            let calls = self.calls.borrow();
            if calls.len() >= STACK_PROTECTION_LIMIT {
                return Err(XsltError::new("XSLT stack protection limit exceeded"));
            }
            if calls.iter().any(|active| {
                active.template == frame.template
                    && active.node == frame.node
                    && params_match(&active.params, &frame.params)
            }) {
                return Err(XsltError::new(
                    "XSLT recursion cycle: the same template is applied to the same node",
                ));
            }
        }
        self.calls.borrow_mut().push(frame);
        Ok(CallGuard { calls: &self.calls })
    }

    fn apply_xnode<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        passed_params: &BTreeMap<String, Value>,
    ) -> Result<ResultFragment, XsltError> {
        let mut best: Option<&Template> = None;
        for template in &self.templates {
            if template.mode.as_deref() != ctx.mode {
                continue;
            }
            if self.pattern_matches(ctx, ctx.node, &template.pattern, ctx.globals)?
                && best.is_none_or(|incumbent| template_outranks(template, incumbent))
            {
                best = Some(template);
            }
        }
        if let Some(template) = best {
            let rule = CurrentRule {
                precedence: template.precedence,
                import_floor: template.import_floor,
            };
            return self.sequence(ctx.with_rule(Some(rule)), template.node, passed_params);
        }
        // Built-in rules are not template rules. Spec: XSLT 1.0 §5.8.
        let ctx = ctx.with_rule(None);
        let _guard = self.enter_call(CallFrame {
            template: None,
            node: ctx.node,
            params: BTreeMap::new(),
        })?;
        let empty_params = BTreeMap::new();
        let document = ctx.doc();
        match ctx.node {
            XNode::Tree { index, .. } => match document.node_kind(index) {
                Some(XmlNodeKind::Document | XmlNodeKind::Element) => {
                    let children: Vec<usize> = document
                        .children(index)
                        .iter()
                        .copied()
                        .filter(|child| document.node_kind(*child) != Some(XmlNodeKind::Doctype))
                        .collect();
                    let total = children.len().max(1);
                    let mut out = ResultFragment::default();
                    for (idx, child) in children.into_iter().enumerate() {
                        let child_pos = EvalPosition {
                            position: idx + 1,
                            size: total,
                        };
                        out.append(self.apply_xnode(
                            ctx.with_node(ctx.node.child(child), child_pos),
                            &empty_params,
                        )?);
                    }
                    Ok(out)
                }
                Some(XmlNodeKind::Text) => Ok(ResultFragment::text(
                    document.text(index).unwrap_or(""),
                    false,
                )),
                Some(
                    XmlNodeKind::Comment
                    | XmlNodeKind::ProcessingInstruction
                    | XmlNodeKind::Doctype,
                )
                | None => Ok(ResultFragment::default()),
            },
            XNode::Attribute { .. } | XNode::Namespace { .. } => Ok(ResultFragment::text(
                string_value(&document, ctx.node),
                false,
            )),
        }
    }

    /// Evaluates a template body.
    ///
    /// Spec: XSLT 1.0 §11.5–§11.6 — callee variable scope starts strictly from stylesheet
    /// globals plus explicitly passed `<xsl:with-param>` bindings (never inheriting caller
    /// local `<xsl:variable>` bindings).
    fn sequence<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        template_node: usize,
        passed_params: &BTreeMap<String, Value>,
    ) -> Result<ResultFragment, XsltError> {
        // Expressions in this template use its module, including when reached by call-template.
        // call-template does not change the current template rule. Spec: XSLT 1.0 §5.6.
        let ctx = ctx.with_module(ctx.docs.module_base_at(template_node));
        // Spec: XSLT 1.0 has no template-depth limit. The same template applied to the
        // same node with the same parameters is already on this call stack, which does
        // not terminate. A different parameter value is progress and is allowed.
        let _guard = self.enter_call(CallFrame {
            template: Some(template_node),
            node: ctx.node,
            params: passed_params.clone(),
        })?;
        let mut vars = ctx.globals.clone();
        let mut out = ResultFragment::default();
        for &n in self.source.children(template_node) {
            if self.source.element(n).is_some_and(|e| {
                e.name.namespace.as_deref() == Some("http://www.w3.org/1999/XSL/Transform")
                    && e.name.local == "param"
            }) {
                let name = self
                    .source
                    .attribute(n, None, "name")
                    .ok_or_else(|| XsltError::new("xsl:param lacks name"))?
                    .to_owned();
                let value = if let Some(passed) = passed_params.get(&name) {
                    passed.clone()
                } else if let Some(select) = self.source.attribute(n, None, "select") {
                    self.eval_at(ctx, select, ctx.node, ctx.pos, &vars)?
                } else {
                    Value::ResultTreeFragment(self.child_sequence(ctx, n, &mut vars)?)
                };
                vars.insert(name, value);
                continue;
            }
            out.append(self.instruction(ctx, n, &mut vars)?);
        }
        Ok(out)
    }

    /// Evaluates an XSLT 1.0 §7.6.2 Attribute Value Template (AVT).
    ///
    /// Handles `{{` and `}}` escapes anywhere in literal text and tracks quoted string
    /// literals inside `{...}` so `}` inside `'...'` or `"..."` does not terminate the expression.
    fn eval_avt<'b>(
        &'b self,
        input: &str,
        ctx: ExecContext<'_, 'b>,
        vars: &BTreeMap<String, Value>,
    ) -> Result<String, XsltError> {
        let mut out = String::new();
        let bytes = input.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            let rest = &input[i..];
            if rest.starts_with("{{") {
                out.push('{');
                i += 2;
            } else if rest.starts_with("}}") {
                out.push('}');
                i += 2;
            } else if rest.starts_with('}') {
                return Err(XsltError::new("unescaped } in attribute value template"));
            } else if rest.starts_with('{') {
                i += 1;
                let expr_start = i;
                let mut quote: Option<u8> = None;
                let mut expr_end = None;
                while i < bytes.len() {
                    let b = bytes[i];
                    match (quote, b) {
                        (None, b'\'' | b'"') => quote = Some(b),
                        (Some(q), c) if c == q => quote = None,
                        (None, b'}') => {
                            expr_end = Some(i);
                            break;
                        }
                        _ => {}
                    }
                    i += 1;
                }
                let Some(end) = expr_end else {
                    return Err(XsltError::new("unterminated attribute value template"));
                };
                out.push_str(
                    &self
                        .eval_at(ctx, &input[expr_start..end], ctx.node, ctx.pos, vars)?
                        .string(ctx.docs),
                );
                i = end + 1;
            } else {
                let ch = rest
                    .chars()
                    .next()
                    .ok_or_else(|| XsltError::new("truncated attribute value template"))?;
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        Ok(out)
    }

    fn child_sequence<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        parent: usize,
        vars: &mut BTreeMap<String, Value>,
    ) -> Result<ResultFragment, XsltError> {
        let saved_vars = vars.clone();
        let mut out = ResultFragment::default();
        let mut error = None;
        for c in self.source.children(parent) {
            if self.source.element(*c).is_some_and(|e| {
                e.name.namespace.as_deref() == Some("http://www.w3.org/1999/XSL/Transform")
                    && matches!(e.name.local.as_str(), "sort" | "with-param")
            }) {
                continue;
            }
            match self.instruction(ctx, *c, vars) {
                Ok(fragment) => out.append(fragment),
                Err(err) => {
                    error = Some(err);
                    break;
                }
            }
        }
        *vars = saved_vars;
        if let Some(err) = error {
            Err(err)
        } else {
            Ok(out)
        }
    }

    fn sort_avt<'b>(
        &'b self,
        sort: usize,
        attribute: &str,
        default: &str,
        ctx: ExecContext<'_, 'b>,
        vars: &BTreeMap<String, Value>,
    ) -> Result<String, XsltError> {
        let raw = self
            .source
            .attribute(sort, None, attribute)
            .unwrap_or(default);
        self.eval_avt(raw, ctx, vars)
    }

    fn sort_nodes<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        instruction_node: usize,
        mut nodes: Vec<XNode>,
        vars: &BTreeMap<String, Value>,
    ) -> Result<Vec<XNode>, XsltError> {
        let sorts: Vec<usize> = self
            .source
            .children(instruction_node)
            .iter()
            .copied()
            .filter(|c| {
                self.source.element(*c).is_some_and(|e| {
                    e.name.namespace.as_deref() == Some("http://www.w3.org/1999/XSL/Transform")
                        && e.name.local == "sort"
                })
            })
            .collect();
        if sorts.is_empty() {
            return Ok(nodes);
        }
        let total = nodes.len().max(1);
        let mut keyed = Vec::new();
        for (idx, node) in nodes.drain(..).enumerate() {
            let item_pos = EvalPosition {
                position: idx + 1,
                size: total,
            };
            let item_ctx = ctx.with_node(node, item_pos);
            let mut keys = Vec::new();
            for sort in &sorts {
                let select = self.source.attribute(*sort, None, "select").unwrap_or(".");
                let value = self
                    .eval_at(ctx, select, node, item_pos, vars)?
                    .string(ctx.docs);
                let data_type = self.sort_avt(*sort, "data-type", "text", item_ctx, vars)?;
                let order = self.sort_avt(*sort, "order", "ascending", item_ctx, vars)?;
                // Spec: XSLT 1.0 §10. `lang` selects a collation. This crate has no
                // collation library, so `lang` is accepted and the text key is a Unicode
                // simple case mapping. The default case-order is upper-first because
                // there is no language-dependent default to consult.
                let _lang = self.sort_avt(*sort, "lang", "", item_ctx, vars)?;
                let case_order =
                    self.sort_avt(*sort, "case-order", "upper-first", item_ctx, vars)?;
                let upper_first = match case_order.as_str() {
                    "upper-first" => true,
                    "lower-first" => false,
                    _ => {
                        return Err(XsltError::new(format!(
                            "unsupported xsl:sort case-order {case_order}"
                        )));
                    }
                };
                if !matches!(order.as_str(), "ascending" | "descending") {
                    return Err(XsltError::new(format!(
                        "unsupported xsl:sort order {order}"
                    )));
                }
                keys.push(SortKey {
                    value,
                    numeric: data_type == "number",
                    descending: order == "descending",
                    upper_first,
                });
            }
            keyed.push((keys, node));
        }
        keyed.sort_by(|left, right| {
            for (left_key, right_key) in left.0.iter().zip(right.0.iter()) {
                let ordering = if left_key.numeric {
                    xpath_number_ordering(
                        xpath_parse_number(&left_key.value),
                        xpath_parse_number(&right_key.value),
                    )
                } else {
                    sort_text_ordering(&left_key.value, &right_key.value, left_key.upper_first)
                };
                if ordering != std::cmp::Ordering::Equal {
                    return if left_key.descending {
                        ordering.reverse()
                    } else {
                        ordering
                    };
                }
            }
            std::cmp::Ordering::Equal
        });
        Ok(keyed.into_iter().map(|(_, node)| node).collect())
    }

    /// Evaluates `<xsl:with-param>` children in the caller's variable scope and returns only the
    /// explicitly passed parameter bindings.
    fn with_params<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        instruction_node: usize,
        caller_vars: &BTreeMap<String, Value>,
    ) -> Result<BTreeMap<String, Value>, XsltError> {
        let mut passed = BTreeMap::new();
        for child in self.source.children(instruction_node) {
            if !self.source.element(*child).is_some_and(|e| {
                e.name.namespace.as_deref() == Some("http://www.w3.org/1999/XSL/Transform")
                    && e.name.local == "with-param"
            }) {
                continue;
            }
            let Some(name) = self.source.attribute(*child, None, "name") else {
                return Err(XsltError::new("xsl:with-param lacks name"));
            };
            let value = if let Some(select) = self.source.attribute(*child, None, "select") {
                self.eval_at(ctx, select, ctx.node, ctx.pos, caller_vars)?
            } else {
                let mut local_vars = caller_vars.clone();
                Value::ResultTreeFragment(self.child_sequence(ctx, *child, &mut local_vars)?)
            };
            passed.insert(name.to_owned(), value);
        }
        Ok(passed)
    }

    /// Resolves a namespace prefix using namespace declarations lexically in scope at a
    /// stylesheet node, nearest declaration first.
    fn stylesheet_namespace(&self, mut node: usize, prefix: Option<&str>) -> Option<String> {
        loop {
            if let Some(element) = self.source.element(node) {
                for (declared_prefix, uri) in &element.namespace_declarations {
                    let matches = match (declared_prefix, prefix) {
                        (None, None) => true,
                        (Some(declared), Some(wanted)) => declared == wanted,
                        _ => false,
                    };
                    if matches {
                        return uri.clone();
                    }
                }
            }
            let Some(parent) = self.source.parent(node) else {
                break;
            };
            node = parent;
        }
        prefix.and_then(|p| self.namespaces.get(p).cloned())
    }

    /// In-scope namespace declarations at a stylesheet node, nearest binding wins.
    fn stylesheet_namespaces_in_scope(
        &self,
        mut node: usize,
    ) -> BTreeMap<Option<String>, Option<String>> {
        let mut map = BTreeMap::new();
        loop {
            if let Some(element) = self.source.element(node) {
                for (prefix, uri) in &element.namespace_declarations {
                    map.entry(prefix.clone()).or_insert_with(|| uri.clone());
                }
            }
            let Some(parent) = self.source.parent(node) else {
                break;
            };
            node = parent;
        }
        map
    }

    /// Picks an existing lexical prefix bound to `uri`, or a fresh synthetic prefix.
    fn preferred_stylesheet_prefix(&self, node: usize, uri: &str) -> String {
        let in_scope = self.stylesheet_namespaces_in_scope(node);
        for (prefix, bound) in &in_scope {
            if let (Some(prefix), Some(bound)) = (prefix, bound)
                && bound == uri
                && prefix != "xml"
                && prefix != "xmlns"
            {
                return prefix.clone();
            }
        }
        let mut index = 0_usize;
        loop {
            let candidate = format!("ns{index}");
            if !in_scope.contains_key(&Some(candidate.clone())) {
                return candidate;
            }
            index += 1;
        }
    }

    fn literal_excluded_uris(&self, node: usize) -> Result<Vec<String>, XsltError> {
        let mut excluded = Vec::new();
        let mut current = Some(node);
        while let Some(ancestor) = current {
            let Some(element) = self.source.element(ancestor) else {
                current = self.source.parent(ancestor);
                continue;
            };
            let is_stylesheet_root = element.name.namespace.as_deref() == Some(XSLT_NAMESPACE)
                && matches!(element.name.local.as_str(), "stylesheet" | "transform");
            for attribute in &element.attributes {
                let is_exclude = (attribute.name.namespace.as_deref() == Some(XSLT_NAMESPACE)
                    && attribute.name.local == "exclude-result-prefixes")
                    || (is_stylesheet_root
                        && attribute.name.namespace.is_none()
                        && attribute.name.local == "exclude-result-prefixes");
                let is_extension = (attribute.name.namespace.as_deref() == Some(XSLT_NAMESPACE)
                    && attribute.name.local == "extension-element-prefixes")
                    || (is_stylesheet_root
                        && attribute.name.namespace.is_none()
                        && attribute.name.local == "extension-element-prefixes");
                if !is_exclude && !is_extension {
                    continue;
                }
                let in_scope = self.stylesheet_namespaces_in_scope(ancestor);
                for token in attribute.value.split_whitespace() {
                    let key = if token == "#default" {
                        None
                    } else {
                        Some(token.to_owned())
                    };
                    let uri = in_scope.get(&key).and_then(Clone::clone).ok_or_else(|| {
                        XsltError::new(format!(
                            "exclude-result-prefixes prefix {token} is not bound in scope"
                        ))
                    })?;
                    if !excluded.contains(&uri) {
                        excluded.push(uri);
                    }
                }
            }
            current = self.source.parent(ancestor);
        }
        Ok(excluded)
    }

    fn literal_result_namespaces(
        &self,
        node: usize,
        el: &ae_xml::XmlElement,
    ) -> Result<NamespaceDeclarations, XsltError> {
        let in_scope = self.stylesheet_namespaces_in_scope(node);
        let excluded = self.literal_excluded_uris(node)?;
        let mut declarations: BTreeMap<Option<String>, Option<String>> = BTreeMap::new();
        for (prefix, uri) in in_scope {
            if prefix.as_deref() == Some("xml") || prefix.as_deref() == Some("xmlns") {
                continue;
            }
            let Some(uri_value) = uri.as_deref() else {
                continue;
            };
            if uri_value == XSLT_NAMESPACE || excluded.iter().any(|value| value == uri_value) {
                continue;
            }
            declarations.insert(prefix, uri);
        }
        // Spec: XSLT 1.0 §16.1. An output may need namespace declarations not copied as
        // namespace nodes so the element and its attributes remain namespace-well-formed.
        let ensure = |prefix: Option<String>,
                      uri: &Option<String>,
                      map: &mut BTreeMap<Option<String>, Option<String>>| {
            let Some(uri) = uri else {
                return;
            };
            // The xml prefix is implicitly bound and must not be declared in output.
            if prefix.as_deref() == Some("xml")
                || prefix.as_deref() == Some("xmlns")
                || uri == XSLT_NAMESPACE
                || uri == "http://www.w3.org/XML/1998/namespace"
            {
                return;
            }
            map.entry(prefix).or_insert_with(|| Some(uri.clone()));
        };
        ensure(
            el.name.prefix.clone(),
            &el.name.namespace,
            &mut declarations,
        );
        for attribute in &el.attributes {
            if attribute.name.namespace.is_some()
                && attribute.name.namespace.as_deref() != Some(XSLT_NAMESPACE)
            {
                ensure(
                    attribute.name.prefix.clone(),
                    &attribute.name.namespace,
                    &mut declarations,
                );
            }
        }
        Ok(declarations.into_iter().collect())
    }

    /// Convenience wrapper matching `decimal_format_name_key` for stylesheet `QName`s.
    fn stylesheet_qname_key(&self, node: usize, qname: &str) -> Result<String, XsltError> {
        decimal_format_name_key(&self.source, node, qname)
    }

    /// Appends the attributes of a named attribute set, recursively through use-attribute-sets.
    ///
    /// Spec: XSLT 1.0 §7.1.4. Definitions merge in import-precedence order; the template in
    /// each xsl:attribute sees the caller's current node and only top-level variables.
    fn expand_attribute_set<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        name_key: &str,
        out: &mut ResultFragment,
        stack: &mut Vec<String>,
    ) -> Result<(), XsltError> {
        let definitions = self.attribute_sets.get(name_key).cloned().ok_or_else(|| {
            XsltError::new(format!(
                "unknown attribute set {}",
                name_key.rsplit('\0').next().unwrap_or(name_key)
            ))
        })?;
        if stack.iter().any(|active| active == name_key) {
            return Err(XsltError::new("xsl:attribute-set uses itself recursively"));
        }
        stack.push(name_key.to_owned());
        let result = (|| -> Result<(), XsltError> {
            for definition in &definitions {
                let module_base = ctx.docs.module_base_at(definition.node);
                let definition_ctx = ctx.with_module(module_base);
                if let Some(uses) =
                    self.source
                        .attribute(definition.node, None, "use-attribute-sets")
                {
                    for token in uses.split_whitespace() {
                        let key = self.stylesheet_qname_key(definition.node, token)?;
                        self.expand_attribute_set(definition_ctx, &key, out, stack)?;
                    }
                }
                for &child in self.source.children(definition.node) {
                    let is_attribute = self.source.element(child).is_some_and(|element| {
                        element.name.namespace.as_deref() == Some(XSLT_NAMESPACE)
                            && element.name.local == "attribute"
                    });
                    if !is_attribute {
                        continue;
                    }
                    let mut globals_only = ctx.globals.clone();
                    let fragment = self.instruction(definition_ctx, child, &mut globals_only)?;
                    out.append(fragment);
                }
            }
            Ok(())
        })();
        stack.pop();
        result
    }

    fn literal_element<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        n: usize,
        vars: &mut BTreeMap<String, Value>,
    ) -> Result<ResultFragment, XsltError> {
        let Some(el) = self.source.element(n).cloned() else {
            return Ok(ResultFragment::default());
        };
        let name = qname(el.name.prefix.as_deref(), &el.name.local);
        let namespace_declarations = self.literal_result_namespaces(n, &el)?;
        let mut fragment = ResultFragment::default();
        if let Some(uses) = el.attributes.iter().find(|attribute| {
            attribute.name.namespace.as_deref() == Some(XSLT_NAMESPACE)
                && attribute.name.local == "use-attribute-sets"
        }) {
            for token in uses.value.split_whitespace() {
                let key = self.stylesheet_qname_key(n, token)?;
                self.expand_attribute_set(ctx, &key, &mut fragment, &mut Vec::new())?;
            }
        }
        for attr in &el.attributes {
            // Spec: XSLT 1.0 §7.1.1. Attributes in the XSLT namespace are instructions
            // (use-attribute-sets, exclude-result-prefixes, version) and are not copied.
            if attr.name.namespace.as_deref() == Some(XSLT_NAMESPACE) {
                continue;
            }
            let attr_name = qname(attr.name.prefix.as_deref(), &attr.name.local);
            let value = self.eval_avt(&attr.value, ctx, vars)?;
            fragment.events.push(ResultEvent::Attribute {
                name: attr_name,
                value,
                declaration: None,
            });
        }
        fragment.append(self.child_sequence(ctx, n, vars)?);
        let mut element = ResultNode::Element {
            name,
            namespace_declarations,
            attributes: Vec::new(),
            children: Vec::new(),
        };
        fragment.consume_into_element(&mut element)?;
        Ok(ResultFragment::node(element))
    }

    fn apply_templates_instruction<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        n: usize,
        vars: &BTreeMap<String, Value>,
    ) -> Result<ResultFragment, XsltError> {
        let select = self.source.attribute(n, None, "select").unwrap_or("node()");
        let nodes = if select == "node()"
            && let XNode::Tree { index, .. } = ctx.node
        {
            // `node()` from an element or the document is its non-doctype children. Attribute
            // and namespace contexts have no children; those go through XPath.
            let document = ctx.doc();
            document
                .children(index)
                .iter()
                .copied()
                .filter(|child| document.node_kind(*child) != Some(XmlNodeKind::Doctype))
                .map(|child| ctx.node.child(child))
                .collect()
        } else {
            match self.eval_at(ctx, select, ctx.node, ctx.pos, vars)? {
                Value::Nodes(nodes) => nodes,
                _ => {
                    return Err(XsltError::new(
                        "xsl:apply-templates select is not a node-set",
                    ));
                }
            }
        };
        let selected_mode = self.source.attribute(n, None, "mode");
        let nodes = self.sort_nodes(ctx, n, nodes, vars)?;
        let passed_params = self.with_params(ctx, n, vars)?;
        let total = nodes.len().max(1);
        let mut out = ResultFragment::default();
        for (idx, node) in nodes.into_iter().enumerate() {
            let item_pos = EvalPosition {
                position: idx + 1,
                size: total,
            };
            let child_ctx = ctx.with_node(node, item_pos).with_mode(selected_mode);
            out.append(self.apply_xnode(child_ctx, &passed_params)?);
        }
        Ok(out)
    }

    fn element_instruction<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        n: usize,
        vars: &mut BTreeMap<String, Value>,
    ) -> Result<ResultFragment, XsltError> {
        let name_avt = self
            .source
            .attribute(n, None, "name")
            .ok_or_else(|| XsltError::new("xsl:element lacks name"))?;
        let name = self.eval_avt(name_avt, ctx, vars)?;
        let (prefix, _) = split_valid_qname(&name)?;
        let namespace = if let Some(namespace_avt) = self.source.attribute(n, None, "namespace") {
            let uri = self.eval_avt(namespace_avt, ctx, vars)?;
            if uri.is_empty() { None } else { Some(uri) }
        } else {
            self.stylesheet_namespace(n, prefix)
        };
        if prefix.is_some() && namespace.is_none() {
            return Err(XsltError::new(format!(
                "xsl:element QName {name} uses an unbound namespace prefix"
            )));
        }
        let mut namespace_declarations = Vec::new();
        if let Some(uri) = namespace {
            namespace_declarations.push((prefix.map(str::to_owned), Some(uri)));
        }
        let mut element = ResultNode::Element {
            name,
            namespace_declarations,
            attributes: Vec::new(),
            children: Vec::new(),
        };
        let mut fragment = ResultFragment::default();
        if let Some(uses) = self.source.attribute(n, None, "use-attribute-sets") {
            for token in uses.split_whitespace() {
                let key = self.stylesheet_qname_key(n, token)?;
                self.expand_attribute_set(ctx, &key, &mut fragment, &mut Vec::new())?;
            }
        }
        fragment.append(self.child_sequence(ctx, n, vars)?);
        fragment.consume_into_element(&mut element)?;
        Ok(ResultFragment::node(element))
    }

    fn copy_instruction<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        n: usize,
        vars: &mut BTreeMap<String, Value>,
    ) -> Result<ResultFragment, XsltError> {
        let document = ctx.doc();
        match ctx.node {
            XNode::Tree { index, .. } => match document.node_kind(index) {
                Some(XmlNodeKind::Element) => {
                    let current = document
                        .element(index)
                        .ok_or_else(|| XsltError::new("xsl:copy element kind mismatch"))?;
                    let mut element = ResultNode::Element {
                        name: qname(current.name.prefix.as_deref(), &current.name.local),
                        namespace_declarations: source_element_namespaces(&document, index),
                        attributes: Vec::new(),
                        children: Vec::new(),
                    };
                    let mut fragment = ResultFragment::default();
                    if let Some(uses) = self.source.attribute(n, None, "use-attribute-sets") {
                        for token in uses.split_whitespace() {
                            let key = self.stylesheet_qname_key(n, token)?;
                            self.expand_attribute_set(ctx, &key, &mut fragment, &mut Vec::new())?;
                        }
                    }
                    fragment.append(self.child_sequence(ctx, n, vars)?);
                    fragment.consume_into_element(&mut element)?;
                    Ok(ResultFragment::node(element))
                }
                Some(XmlNodeKind::Document) => self.child_sequence(ctx, n, vars),
                Some(
                    XmlNodeKind::Text | XmlNodeKind::Comment | XmlNodeKind::ProcessingInstruction,
                ) => Ok(copy_source_xnode(&document, ctx.node, false)),
                _ => Ok(ResultFragment::default()),
            },
            XNode::Attribute { .. } => {
                let declaration = match ctx.node {
                    XNode::Attribute { owner, index, .. } => document
                        .element(owner)
                        .and_then(|element| element.attributes.get(index))
                        .and_then(|attribute| {
                            attribute
                                .name
                                .prefix
                                .clone()
                                .zip(attribute.name.namespace.clone())
                        }),
                    _ => None,
                };
                Ok(ResultFragment::attribute(
                    source_name(&document, ctx.node),
                    string_value(&document, ctx.node),
                    declaration,
                ))
            }
            XNode::Namespace { .. } => Ok(copy_source_xnode(&document, ctx.node, false)),
        }
    }

    fn number_avt<'b>(
        &'b self,
        instruction: usize,
        attribute: &str,
        default: &str,
        ctx: ExecContext<'_, 'b>,
        vars: &BTreeMap<String, Value>,
    ) -> Result<String, XsltError> {
        let raw = self
            .source
            .attribute(instruction, None, attribute)
            .unwrap_or(default);
        self.eval_avt(raw, ctx, vars)
    }

    fn optional_number_avt<'b>(
        &'b self,
        instruction: usize,
        attribute: &str,
        ctx: ExecContext<'_, 'b>,
        vars: &BTreeMap<String, Value>,
    ) -> Result<Option<String>, XsltError> {
        let Some(raw) = self.source.attribute(instruction, None, attribute) else {
            return Ok(None);
        };
        Ok(Some(self.eval_avt(raw, ctx, vars)?))
    }

    /// Inserts a formatted number. Spec: XSLT 1.0 §7.7 and §7.7.1.
    fn number_instruction<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        instruction: usize,
        vars: &BTreeMap<String, Value>,
    ) -> Result<ResultFragment, XsltError> {
        let level = self
            .source
            .attribute(instruction, None, "level")
            .unwrap_or("single");
        if !matches!(level, "single" | "multiple" | "any") {
            return Err(XsltError::new(format!(
                "unsupported xsl:number level {level}"
            )));
        }
        let count_pattern = self.source.attribute(instruction, None, "count");
        let from_pattern = self.source.attribute(instruction, None, "from");
        let format = self.number_avt(instruction, "format", "1", ctx, vars)?;
        let lang = self.optional_number_avt(instruction, "lang", ctx, vars)?;
        let letter_value = self.optional_number_avt(instruction, "letter-value", ctx, vars)?;
        if let Some(value) = letter_value.as_deref()
            && !matches!(value, "alphabetic" | "traditional")
        {
            return Err(XsltError::new(format!(
                "unsupported xsl:number letter-value {value}"
            )));
        }
        let grouping = self.number_grouping(instruction, ctx, vars)?;
        let numbers = if let Some(value_select) = self.source.attribute(instruction, None, "value")
        {
            let value = self
                .eval_at(ctx, value_select, ctx.node, ctx.pos, vars)?
                .number(ctx.docs);
            vec![positive_xsl_integer(xpath_round(value))?]
        } else {
            self.number_sequence(ctx, vars, level, count_pattern, from_pattern)?
        };
        let text = format_xsl_numbers(
            &numbers,
            &format,
            letter_value.as_deref(),
            lang.as_deref(),
            grouping,
        )?;
        Ok(ResultFragment::text(text, false))
    }

    fn number_grouping<'b>(
        &'b self,
        instruction: usize,
        ctx: ExecContext<'_, 'b>,
        vars: &BTreeMap<String, Value>,
    ) -> Result<Option<(char, usize)>, XsltError> {
        let separator = self
            .source
            .attribute(instruction, None, "grouping-separator");
        let size = self.source.attribute(instruction, None, "grouping-size");
        // Spec: XSLT 1.0 §7.7.1. If only one of the two attributes is present, ignore it.
        let (Some(separator), Some(size)) = (separator, size) else {
            return Ok(None);
        };
        let separator = self.eval_avt(separator, ctx, vars)?;
        let size = self.eval_avt(size, ctx, vars)?;
        let mut chars = separator.chars();
        let Some(separator) = chars.next() else {
            return Err(XsltError::new(
                "xsl:number grouping-separator must be one character",
            ));
        };
        if chars.next().is_some() {
            return Err(XsltError::new(
                "xsl:number grouping-separator must be one character",
            ));
        }
        let size = size
            .parse::<usize>()
            .map_err(|_| XsltError::new("xsl:number grouping-size must be a positive integer"))?;
        if size == 0 {
            return Err(XsltError::new(
                "xsl:number grouping-size must be a positive integer",
            ));
        }
        Ok(Some((separator, size)))
    }

    fn number_sequence<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        vars: &BTreeMap<String, Value>,
        level: &str,
        count_pattern: Option<&str>,
        from_pattern: Option<&str>,
    ) -> Result<Vec<usize>, XsltError> {
        let current = ctx.node;
        if level == "any" {
            return self.number_any(ctx, vars, count_pattern, from_pattern);
        }
        let from_node = if let Some(pattern) = from_pattern {
            let mut parent = xnode_parent(&ctx.doc_of(current), current);
            let mut found = None;
            while let Some(node) = parent {
                if self.node_matches_count(ctx, vars, node, Some(pattern), current)? {
                    found = Some(node);
                    break;
                }
                parent = xnode_parent(&ctx.doc_of(node), node);
            }
            let Some(found) = found else {
                return Ok(Vec::new());
            };
            Some(found)
        } else {
            None
        };
        if level == "single" {
            let mut node = Some(current);
            while let Some(candidate) = node {
                if from_node == Some(candidate) {
                    break;
                }
                if self.node_matches_count(ctx, vars, candidate, count_pattern, current)? {
                    let number =
                        1 + self.preceding_count(ctx, vars, candidate, count_pattern, current)?;
                    return Ok(vec![number]);
                }
                node = xnode_parent(&ctx.doc_of(candidate), candidate);
            }
            return Ok(Vec::new());
        }
        let mut chain = Vec::new();
        let mut node = Some(current);
        while let Some(candidate) = node {
            if from_node == Some(candidate) {
                break;
            }
            chain.push(candidate);
            node = xnode_parent(&ctx.doc_of(candidate), candidate);
        }
        chain.reverse();
        let mut numbers = Vec::new();
        for candidate in chain {
            if self.node_matches_count(ctx, vars, candidate, count_pattern, current)? {
                numbers
                    .push(1 + self.preceding_count(ctx, vars, candidate, count_pattern, current)?);
            }
        }
        Ok(numbers)
    }

    fn number_any<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        vars: &BTreeMap<String, Value>,
        count_pattern: Option<&str>,
        from_pattern: Option<&str>,
    ) -> Result<Vec<usize>, XsltError> {
        let current = ctx.node;
        let end = match current {
            XNode::Tree { index, .. } => index,
            XNode::Attribute { owner, .. } | XNode::Namespace { owner, .. } => owner,
        };
        // Spec: XSLT 1.0 §7.7. `from` is the nearest preceding match. Nodes after it are
        // counted. No such node means the count starts at the beginning of the tree.
        // Zero formats as an empty string.
        let mut start = 0_usize;
        let document = ctx.doc();
        if let Some(pattern) = from_pattern
            && end > 0
        {
            for index in (0..end).rev() {
                if self.node_matches_count(
                    ctx,
                    vars,
                    XNode::at(current.doc_id(), index),
                    Some(pattern),
                    current,
                )? {
                    start = index.saturating_add(1);
                    break;
                }
            }
        }
        let mut count = 0_usize;
        for index in start..=end {
            if document.node_kind(index).is_none() {
                continue;
            }
            if self.node_matches_count(
                ctx,
                vars,
                XNode::at(current.doc_id(), index),
                count_pattern,
                current,
            )? {
                count += 1;
            }
        }
        if count == 0 {
            Ok(Vec::new())
        } else {
            Ok(vec![count])
        }
    }

    fn node_matches_count<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        vars: &BTreeMap<String, Value>,
        node: XNode,
        pattern: Option<&str>,
        current: XNode,
    ) -> Result<bool, XsltError> {
        if let Some(pattern) = pattern {
            self.pattern_matches(ctx, node, pattern, vars)
        } else {
            Ok(same_number_node(&ctx.doc_of(current), node, current))
        }
    }

    fn preceding_count<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        vars: &BTreeMap<String, Value>,
        node: XNode,
        pattern: Option<&str>,
        current: XNode,
    ) -> Result<usize, XsltError> {
        let mut count = 0_usize;
        let document = ctx.doc_of(node);
        match node {
            XNode::Tree { index, .. } => {
                let Some(parent) = document.parent(index) else {
                    return Ok(0);
                };
                for sibling in document.children(parent) {
                    if *sibling == index {
                        break;
                    }
                    if self.node_matches_count(ctx, vars, node.child(*sibling), pattern, current)? {
                        count += 1;
                    }
                }
            }
            XNode::Attribute { owner, index, .. } => {
                for candidate in 0..index {
                    if self.node_matches_count(
                        ctx,
                        vars,
                        node.attribute_in(owner, candidate),
                        pattern,
                        current,
                    )? {
                        count += 1;
                    }
                }
            }
            XNode::Namespace { .. } => {}
        }
        Ok(count)
    }

    /// Applies the next imported template for the current node and mode.
    ///
    /// Spec: XSLT 1.0 §5.6. Only rules imported into the stylesheet that contains the
    /// current template rule are considered. No match yields an empty result.
    fn apply_imports<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        node: usize,
    ) -> Result<ResultFragment, XsltError> {
        if self
            .source
            .children(node)
            .iter()
            .any(|child| self.source.element(*child).is_some())
        {
            return Err(XsltError::new("xsl:apply-imports must be empty"));
        }
        let Some(rule) = ctx.current_rule else {
            return Err(XsltError::new(
                "xsl:apply-imports has no current template rule",
            ));
        };
        let mut best: Option<&Template> = None;
        for template in &self.templates {
            if template.mode.as_deref() != ctx.mode {
                continue;
            }
            if template.precedence < rule.import_floor || template.precedence >= rule.precedence {
                continue;
            }
            if self.pattern_matches(ctx, ctx.node, &template.pattern, ctx.globals)?
                && best.is_none_or(|incumbent| template_outranks(template, incumbent))
            {
                best = Some(template);
            }
        }
        let Some(template) = best else {
            return Ok(ResultFragment::default());
        };
        let next = CurrentRule {
            precedence: template.precedence,
            import_floor: template.import_floor,
        };
        self.sequence(ctx.with_rule(Some(next)), template.node, &BTreeMap::new())
    }

    fn instruction<'b>(
        &'b self,
        ctx: ExecContext<'_, 'b>,
        n: usize,
        vars: &mut BTreeMap<String, Value>,
    ) -> Result<ResultFragment, XsltError> {
        if let Some(text) = self.source.text(n) {
            return Ok(ResultFragment::text(text, false));
        }
        let (xsl, local) = {
            let Some(el) = self.source.element(n) else {
                return Ok(ResultFragment::default());
            };
            (
                el.name.namespace.as_deref() == Some("http://www.w3.org/1999/XSL/Transform"),
                el.name.local.as_str(),
            )
        };
        if !xsl {
            return self.literal_element(ctx, n, vars);
        }
        match local {
            "apply-imports" => self.apply_imports(ctx, n),
            "apply-templates" => self.apply_templates_instruction(ctx, n, vars),
            "value-of" => {
                let select = self
                    .source
                    .attribute(n, None, "select")
                    .ok_or_else(|| XsltError::new("value-of lacks select"))?;
                let value = self
                    .eval_at(ctx, select, ctx.node, ctx.pos, vars)?
                    .string(ctx.docs);
                let disable = self
                    .source
                    .attribute(n, None, "disable-output-escaping")
                    .is_some_and(|v| v == "yes");
                Ok(ResultFragment::text(value, disable))
            }
            "copy-of" => {
                let select = self
                    .source
                    .attribute(n, None, "select")
                    .ok_or_else(|| XsltError::new("copy-of lacks select"))?;
                match self.eval_at(ctx, select, ctx.node, ctx.pos, vars)? {
                    Value::Nodes(nodes) => {
                        let mut out = ResultFragment::default();
                        for node in nodes {
                            if matches!(node, XNode::Attribute { .. }) {
                                let source_doc = ctx.doc_of(node);
                                let declaration = match node {
                                    XNode::Attribute { owner, index, .. } => source_doc
                                        .element(owner)
                                        .and_then(|element| element.attributes.get(index))
                                        .and_then(|attribute| {
                                            attribute
                                                .name
                                                .prefix
                                                .clone()
                                                .zip(attribute.name.namespace.clone())
                                        }),
                                    _ => None,
                                };
                                out.append(ResultFragment::attribute(
                                    source_name(&source_doc, node),
                                    string_value(&source_doc, node),
                                    declaration,
                                ));
                            } else {
                                out.append(copy_source_xnode(&ctx.doc_of(node), node, true));
                            }
                        }
                        Ok(out)
                    }
                    Value::ResultTreeFragment(fragment) => fragment.copy_nodes(),
                    value => Ok(ResultFragment::text(value.string(ctx.docs), false)),
                }
            }
            "for-each" => {
                let select = self
                    .source
                    .attribute(n, None, "select")
                    .ok_or_else(|| XsltError::new("for-each lacks select"))?;
                let Value::Nodes(nodes) = self.eval_at(ctx, select, ctx.node, ctx.pos, vars)?
                else {
                    return Err(XsltError::new("xsl:for-each select is not a node-set"));
                };
                let nodes = self.sort_nodes(ctx, n, nodes, vars)?;
                let total = nodes.len().max(1);
                let mut out = ResultFragment::default();
                for (idx, node) in nodes.into_iter().enumerate() {
                    let item_pos = EvalPosition {
                        position: idx + 1,
                        size: total,
                    };
                    out.append(self.child_sequence(
                        ctx.with_node(node, item_pos).with_rule(None),
                        n,
                        vars,
                    )?);
                }
                Ok(out)
            }
            "if" => {
                let test = self
                    .source
                    .attribute(n, None, "test")
                    .ok_or_else(|| XsltError::new("if lacks test"))?;
                if self.eval_at(ctx, test, ctx.node, ctx.pos, vars)?.boolean() {
                    self.child_sequence(ctx, n, vars)
                } else {
                    Ok(ResultFragment::default())
                }
            }
            "text" => {
                let text = self.source.string_value(n);
                let disable = self
                    .source
                    .attribute(n, None, "disable-output-escaping")
                    .is_some_and(|v| v == "yes");
                Ok(ResultFragment::text(text, disable))
            }
            "choose" => {
                let mut otherwise = None;
                for child in self.source.children(n) {
                    let Some(child_el) = self.source.element(*child) else {
                        continue;
                    };
                    if child_el.name.namespace.as_deref()
                        != Some("http://www.w3.org/1999/XSL/Transform")
                    {
                        continue;
                    }
                    match child_el.name.local.as_str() {
                        "when" => {
                            let test = self
                                .source
                                .attribute(*child, None, "test")
                                .ok_or_else(|| XsltError::new("xsl:when lacks test"))?;
                            if self.eval_at(ctx, test, ctx.node, ctx.pos, vars)?.boolean() {
                                return self.child_sequence(ctx, *child, vars);
                            }
                        }
                        "otherwise" => otherwise = Some(*child),
                        _ => {}
                    }
                }
                otherwise.map_or_else(
                    || Ok(ResultFragment::default()),
                    |child| self.child_sequence(ctx, child, vars),
                )
            }
            "call-template" => {
                let name = self
                    .source
                    .attribute(n, None, "name")
                    .ok_or_else(|| XsltError::new("xsl:call-template lacks name"))?;
                let template = self
                    .named_templates
                    .get(name)
                    .copied()
                    .ok_or_else(|| XsltError::new(format!("unknown named template {name}")))?;
                let passed_params = self.with_params(ctx, n, vars)?;
                self.sequence(ctx, template, &passed_params)
            }
            "element" => self.element_instruction(ctx, n, vars),
            "attribute" => {
                let name_avt = self
                    .source
                    .attribute(n, None, "name")
                    .ok_or_else(|| XsltError::new("xsl:attribute lacks name"))?;
                let name = self.eval_avt(name_avt, ctx, vars)?;
                let (prefix, local) = split_valid_qname(&name)?;
                if name == "xmlns" || prefix == Some("xmlns") {
                    return Err(XsltError::new(
                        "xsl:attribute cannot directly create namespace declarations",
                    ));
                }
                // Spec: XSLT 1.0 §7.1.3. The default namespace is not used by an unprefixed
                // attribute QName. A `namespace` attribute overrides lexical prefix binding.
                let namespace =
                    if let Some(namespace_avt) = self.source.attribute(n, None, "namespace") {
                        let uri = self.eval_avt(namespace_avt, ctx, vars)?;
                        if uri.is_empty() { None } else { Some(uri) }
                    } else if let Some(prefix) = prefix {
                        Some(self.stylesheet_namespace(n, Some(prefix)).ok_or_else(|| {
                            XsltError::new(format!(
                                "xsl:attribute QName {name} uses an unbound namespace prefix"
                            ))
                        })?)
                    } else {
                        None
                    };
                let (resolved_name, declaration) = match (prefix, namespace) {
                    (Some(prefix), Some(uri)) => {
                        let declared_prefix = prefix.to_owned();
                        (name, Some((declared_prefix, uri)))
                    }
                    (Some(_), None) => {
                        return Err(XsltError::new(format!(
                            "xsl:attribute QName {name} uses an unbound namespace prefix"
                        )));
                    }
                    (None, None) => (name, None),
                    (None, Some(uri)) => {
                        let prefix = self.preferred_stylesheet_prefix(n, &uri);
                        (qname(Some(&prefix), local), Some((prefix, uri)))
                    }
                };
                let value = self.child_sequence(ctx, n, vars)?.text_value()?;
                Ok(ResultFragment::attribute(resolved_name, value, declaration))
            }
            "message" => {
                // Spec: XSLT 1.0 §13. `terminate="yes"` terminates processing.
                if self.source.attribute(n, None, "terminate") == Some("yes") {
                    return Err(XsltError::new("xsl:message terminated the transformation"));
                }
                Ok(ResultFragment::default())
            }
            "sort" | "with-param" => Ok(ResultFragment::default()),
            "comment" => {
                let text = self.child_sequence(ctx, n, vars)?.text_value()?;
                if text.contains("--") || text.ends_with('-') {
                    return Err(XsltError::new("xsl:comment generated invalid comment data"));
                }
                Ok(ResultFragment::node(ResultNode::Comment(text)))
            }
            "processing-instruction" => {
                let name_avt = self
                    .source
                    .attribute(n, None, "name")
                    .ok_or_else(|| XsltError::new("xsl:processing-instruction lacks name"))?;
                let target = self.eval_avt(name_avt, ctx, vars)?;
                let data = self.child_sequence(ctx, n, vars)?.text_value()?;
                if target.eq_ignore_ascii_case("xml") || data.contains("?>") {
                    return Err(XsltError::new(
                        "invalid processing-instruction target or data",
                    ));
                }
                Ok(ResultFragment::node(ResultNode::ProcessingInstruction {
                    target,
                    data,
                }))
            }
            "copy" => self.copy_instruction(ctx, n, vars),
            "number" => self.number_instruction(ctx, n, vars),
            "fallback" => self.child_sequence(ctx, n, vars),
            "variable" | "param" => {
                let name = self
                    .source
                    .attribute(n, None, "name")
                    .ok_or_else(|| XsltError::new("variable lacks name"))?
                    .to_owned();
                if local == "variable" || !vars.contains_key(&name) {
                    let value = if let Some(select) = self.source.attribute(n, None, "select") {
                        self.eval_at(ctx, select, ctx.node, ctx.pos, vars)?
                    } else {
                        Value::ResultTreeFragment(self.child_sequence(ctx, n, vars)?)
                    };
                    vars.insert(name, value);
                }
                Ok(ResultFragment::default())
            }
            other => Err(XsltError::new(format!(
                "unsupported or unknown XSLT instruction xsl:{other}"
            ))),
        }
    }
}

fn split_pattern_union(pattern: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut square = 0usize;
    let mut paren = 0usize;
    let mut quote = None;
    for (index, ch) in pattern.char_indices() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (None, '\'' | '"') => quote = Some(ch),
            (None, '[') => square += 1,
            (None, ']') => square = square.saturating_sub(1),
            (None, '(') => paren += 1,
            (None, ')') => paren = paren.saturating_sub(1),
            (None, '|') if square == 0 && paren == 0 => {
                parts.push(&pattern[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&pattern[start..]);
    parts
}

fn has_top_level_char(pattern: &str, needle: char) -> bool {
    let mut square = 0usize;
    let mut paren = 0usize;
    let mut quote = None;
    for ch in pattern.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (None, '\'' | '"') => quote = Some(ch),
            (None, '[') => {
                if needle == '[' && square == 0 && paren == 0 {
                    return true;
                }
                square += 1;
            }
            (None, ']') => square = square.saturating_sub(1),
            (None, '(') => paren += 1,
            (None, ')') => paren = paren.saturating_sub(1),
            (None, c) if c == needle && square == 0 && paren == 0 => return true,
            _ => {}
        }
    }
    false
}

/// XSLT 1.0 §5.5 default template priority for a single non-union pattern alternative.
///
/// - `/` -> `-0.5`
/// - Multi-step path (`a/b`, `/a`, `//a`), predicates (`a[1]`), or `id(...)`/`key(...)` -> `0.5`
/// - Qualified name (`a`, `p:a`, `@a`, `child::a`, `attribute::a`) or
///   `processing-instruction('target')` -> `0.0`
/// - Namespace wildcard (`p:*`, `@p:*`, `child::p:*`, `attribute::p:*`) -> `-0.25`
/// - Wildcard or node-type test (`*`, `@*`, `node()`, `text()`, `comment()`,
///   `processing-instruction()`) -> `-0.5`
fn default_single_pattern_priority(alternative: &str) -> f64 {
    let alternative = alternative.trim();
    if alternative == "/" {
        return -0.5;
    }
    if has_top_level_char(alternative, '/') || has_top_level_char(alternative, '[') {
        return 0.5;
    }
    let step = alternative
        .strip_prefix("child::")
        .or_else(|| alternative.strip_prefix("attribute::"))
        .or_else(|| alternative.strip_prefix('@'))
        .unwrap_or(alternative)
        .trim();
    if step == "*"
        || matches!(
            step,
            "node()" | "text()" | "comment()" | "processing-instruction()"
        )
    {
        -0.5
    } else if step.strip_suffix(":*").is_some_and(valid_ncname) {
        -0.25
    } else if (step.starts_with("processing-instruction(") && step.ends_with(')'))
        || split_valid_qname(step).is_ok()
    {
        0.0
    } else {
        0.5
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn xpath_and_xslt_smoke() -> Result<(), String> {
        if evaluate_xpath("<a><b>x</b><b>y</b></a>", "count(/a/b)").map_err(|e| e.to_string())?
            != XPathResult::Number(2.0)
        {
            return Err("bad count".into());
        }
        let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="/"><out><xsl:value-of select="/in/item"/></out></xsl:template></xsl:stylesheet>"#;
        let mut x = XsltStylesheet::compile(ss).map_err(|e| e.to_string())?;
        let out = x
            .transform("<in><item>hello</item></in>", &BTreeMap::new())
            .map_err(|e| e.to_string())?;
        if !out.contains("hello") {
            return Err(format!("bad output {out}"));
        }
        Ok(())
    }
}
