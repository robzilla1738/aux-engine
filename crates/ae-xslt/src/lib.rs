#![forbid(unsafe_code)]
// XPath expressions and XSLT instructions are direct spec-algorithm match dispatchers; numeric
// coercions are required because XPath 1.0 exposes only IEEE-754 doubles.
#![allow(clippy::too_many_lines, clippy::cast_precision_loss)]

//! Pure-safe-Rust `XPath` 1.0 and XSLT 1.0 processing for Aux Engine.
//!
//! The implementation is owned by Aux Engine and operates directly on the strict `ae-xml` tree.
//! It implements the `XPath` node-set/scalar coercion model, location paths, predicates, core
//! functions, template matching, modes, variables/parameters, AVTs, copying, sorting, and keys.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fmt::Write;

use ae_xml::{XmlDocument, XmlNodeKind, XmlParser};

mod xpath;
use xpath::{XNode, XPathValue, evaluate_xpath_expression, string_value, xslt_pattern_matches};

/// XPath/XSLT processing error.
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

fn eval_expression(
    input: &str,
    doc: &XmlDocument,
    context: usize,
    vars: &BTreeMap<String, Value>,
    namespaces: &BTreeMap<String, String>,
) -> Result<Value, XsltError> {
    evaluate_xpath_expression(doc, input, XNode::Tree(context), vars, namespaces)
}

fn eval_xnode_expression(
    input: &str,
    doc: &XmlDocument,
    context: XNode,
    vars: &BTreeMap<String, Value>,
    namespaces: &BTreeMap<String, String>,
) -> Result<Value, XsltError> {
    evaluate_xpath_expression(doc, input, context, vars, namespaces)
}

fn context_tree_node(context: XNode) -> usize {
    match context {
        XNode::Tree(index) => index,
        XNode::Attribute { owner, .. } | XNode::Namespace { owner, .. } => owner,
    }
}

fn source_name(doc: &XmlDocument, node: XNode) -> String {
    match node {
        XNode::Tree(index) => doc.element(index).map_or_else(String::new, |e| {
            qname(e.name.prefix.as_deref(), &e.name.local)
        }),
        XNode::Attribute { owner, index } => doc
            .element(owner)
            .and_then(|e| e.attributes.get(index))
            .map_or_else(String::new, |a| {
                qname(a.name.prefix.as_deref(), &a.name.local)
            }),
        XNode::Namespace { owner, index } => doc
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

fn copy_source_xnode(doc: &XmlDocument, node: XNode, deep: bool) -> ResultFragment {
    if !deep {
        return match node {
            XNode::Tree(index) => match doc.node_kind(index) {
                Some(XmlNodeKind::Element) => {
                    let Some(element) = doc.element(index) else {
                        return ResultFragment::default();
                    };
                    ResultFragment::node(ResultNode::Element {
                        name: qname(element.name.prefix.as_deref(), &element.name.local),
                        namespace_declarations: element.namespace_declarations.clone(),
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
                ResultFragment::attribute(source_name(doc, node), string_value(doc, node))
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
                XNode::Tree(index) => match doc.node_kind(index) {
                    Some(XmlNodeKind::Element) => {
                        let Some(element) = doc.element(index) else {
                            continue;
                        };
                        stack.push(PartialResultElement {
                            name: qname(element.name.prefix.as_deref(), &element.name.local),
                            namespace_declarations: element.namespace_declarations.clone(),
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
                            work.push(CopyWork::Node(XNode::Tree(*child)));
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
    escape_text(input).replace('"', "&quot;")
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
    Attribute { name: String, value: String },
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

    fn attribute(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            events: vec![ResultEvent::Attribute {
                name: name.into(),
                value: value.into(),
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
            attributes,
            children,
            ..
        } = element
        else {
            return Err(XsltError::new("internal result node is not an element"));
        };
        for event in self.events {
            match event {
                ResultEvent::Attribute { name, value } => {
                    if !children.is_empty() {
                        return Err(XsltError::new(
                            "xsl:attribute cannot be generated after element content",
                        ));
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
                let Some(uri) = uri else { continue };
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
            for child in children {
                serialize_result_node(
                    child,
                    method,
                    out,
                    raw_text || (method == "html" && matches!(name.as_str(), "script" | "style")),
                );
            }
            let html_void = method == "html"
                && matches!(
                    name.as_str(),
                    "area"
                        | "base"
                        | "br"
                        | "col"
                        | "embed"
                        | "hr"
                        | "img"
                        | "input"
                        | "link"
                        | "meta"
                        | "param"
                        | "source"
                        | "track"
                        | "wbr"
                );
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
                let _ = write!(out, "<?{target}?>");
            } else {
                let _ = write!(out, "<?{target} {data}?>");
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
        XNode::Tree(index) => serialize_node(doc, index),
        XNode::Attribute { owner, index } => doc
            .element(owner)
            .and_then(|e| e.attributes.get(index))
            .map_or_else(String::new, |a| a.value.clone()),
        XNode::Namespace { owner, index } => doc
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
    let doc = XmlParser::parse_document(source_xml).map_err(|e| XsltError::new(e.to_string()))?;
    let variables = BTreeMap::new();
    let mut namespaces = BTreeMap::new();
    collect_document_namespaces(&doc, 0, &mut namespaces);
    match evaluate_xpath_expression(&doc, expression, XNode::Tree(0), &variables, &namespaces)? {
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
    name: String,
    pattern: String,
    use_expression: String,
}

#[derive(Debug, Clone)]
struct Template {
    pattern: String,
    mode: Option<String>,
    priority: f64,
    node: usize,
    order: usize,
}
/// Compiled XSLT stylesheet.
#[derive(Debug)]
pub struct XsltStylesheet {
    templates: Vec<Template>,
    named_templates: BTreeMap<String, usize>,
    key_definitions: Vec<KeyDefinition>,
    top_level_bindings: Vec<usize>,
    source: XmlDocument,
    namespaces: BTreeMap<String, String>,
    output_method: String,
    omit_xml_declaration: bool,
    depth: Cell<usize>,
}

struct RecursionGuard<'a> {
    depth: &'a Cell<usize>,
}
impl Drop for RecursionGuard<'_> {
    fn drop(&mut self) {
        self.depth.set(self.depth.get().saturating_sub(1));
    }
}

impl XsltStylesheet {
    /// Compiles a strict XML XSLT stylesheet.
    ///
    /// # Errors
    /// Returns an error for malformed XML or stylesheet structure.
    pub fn compile(stylesheet_xml: &str) -> Result<Self, XsltError> {
        let doc =
            XmlParser::parse_document(stylesheet_xml).map_err(|e| XsltError::new(e.to_string()))?;
        let root = doc
            .root_element()
            .ok_or_else(|| XsltError::new("stylesheet lacks document element"))?;
        let mut templates = Vec::new();
        let mut named_templates = BTreeMap::new();
        let mut key_definitions = Vec::new();
        let mut top_level_bindings = Vec::new();
        let mut output_method = "xml".to_owned();
        let mut omit_xml_declaration = false;
        for (order, &n) in doc.children(root).iter().enumerate() {
            let Some(el) = doc.element(n) else { continue };
            if el.name.namespace.as_deref() != Some("http://www.w3.org/1999/XSL/Transform") {
                continue;
            }
            match el.name.local.as_str() {
                "template" => {
                    if let Some(name) = doc.attribute(n, None, "name") {
                        named_templates.insert(name.to_owned(), n);
                    }
                    if let Some(m) = doc.attribute(n, None, "match") {
                        let priority = doc
                            .attribute(n, None, "priority")
                            .and_then(|x| x.parse().ok())
                            .unwrap_or_else(|| default_pattern_priority(m));
                        templates.push(Template {
                            pattern: m.into(),
                            mode: doc.attribute(n, None, "mode").map(str::to_owned),
                            priority,
                            node: n,
                            order,
                        });
                    }
                }
                "key" => {
                    if let (Some(name), Some(pattern), Some(use_expression)) = (
                        doc.attribute(n, None, "name"),
                        doc.attribute(n, None, "match"),
                        doc.attribute(n, None, "use"),
                    ) {
                        key_definitions.push(KeyDefinition {
                            name: name.to_owned(),
                            pattern: pattern.to_owned(),
                            use_expression: use_expression.to_owned(),
                        });
                    }
                }
                "variable" | "param" => top_level_bindings.push(n),
                "output" => {
                    doc.attribute(n, None, "method")
                        .unwrap_or("xml")
                        .clone_into(&mut output_method);
                    if !matches!(output_method.as_str(), "xml" | "html" | "text")
                        && !output_method.contains(':')
                    {
                        return Err(XsltError::new(format!(
                            "unsupported xsl:output method {output_method}"
                        )));
                    }
                    omit_xml_declaration = doc
                        .attribute(n, None, "omit-xml-declaration")
                        .is_some_and(|v| v == "yes");
                }
                _ => {}
            }
        }
        let mut namespaces = BTreeMap::new();
        collect_stylesheet_namespaces(&doc, root, &mut namespaces);
        Ok(Self {
            templates,
            named_templates,
            key_definitions,
            top_level_bindings,
            source: doc,
            namespaces,
            output_method,
            omit_xml_declaration,
            depth: Cell::new(0),
        })
    }
    /// Transforms XML using templates, parameters, modes, variables, and literal result elements.
    ///
    /// # Errors
    /// Returns an error for malformed input or evaluation failures.
    pub fn transform(
        &mut self,
        source_xml: &str,
        parameters: &BTreeMap<String, String>,
    ) -> Result<String, XsltError> {
        let doc =
            XmlParser::parse_document(source_xml).map_err(|e| XsltError::new(e.to_string()))?;
        let mut vars: BTreeMap<String, Value> = parameters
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
        for name in global_names {
            self.resolve_global_variable(&doc, &name, &mut vars, &mut Vec::new())?;
        }
        for key in &self.key_definitions {
            for node in 0..doc.node_count() {
                if doc.element(node).is_none()
                    || !xslt_pattern_matches(
                        &doc,
                        XNode::Tree(node),
                        &key.pattern,
                        &vars,
                        &self.namespaces,
                    )?
                {
                    continue;
                }
                let value =
                    eval_expression(&key.use_expression, &doc, node, &vars, &self.namespaces)?;
                let values = match value {
                    Value::Nodes(nodes) => nodes
                        .iter()
                        .map(|n| string_value(&doc, *n))
                        .collect::<Vec<_>>(),
                    other => vec![other.string(&doc)],
                };
                for item in values {
                    vars.entry(format!("\u{1}xslt-key:{}:{item}", key.name))
                        .or_insert_with(|| Value::Nodes(Vec::new()));
                    if let Some(Value::Nodes(nodes)) =
                        vars.get_mut(&format!("\u{1}xslt-key:{}:{item}", key.name))
                    {
                        nodes.push(XNode::Tree(node));
                    }
                }
            }
        }
        let fragment = self.apply_xnode(&doc, XNode::Tree(0), None, &mut vars)?;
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
    /// Finds a top-level variable or parameter binding by `QName` string.
    fn global_binding_named(&self, name: &str) -> Option<usize> {
        self.top_level_bindings
            .iter()
            .copied()
            .find(|binding| self.source.attribute(*binding, None, "name") == Some(name))
    }

    /// Scans `XPath` expressions and AVT-containing attributes for `$name` tokens. The scan is
    /// deliberately conservative: a false positive only causes another top-level binding to be
    /// resolved earlier, while a false negative would incorrectly reject legal forward references.
    fn scan_variable_tokens(text: &str, out: &mut Vec<String>) {
        let bytes = text.as_bytes();
        let mut pos = 0usize;
        while pos < bytes.len() {
            if bytes[pos] != b'$' {
                pos += 1;
                continue;
            }
            pos += 1;
            let start = pos;
            while pos < bytes.len()
                && (bytes[pos].is_ascii_alphanumeric()
                    || matches!(bytes[pos], b'_' | b'-' | b'.' | b':'))
            {
                pos += 1;
            }
            if pos > start {
                let name = &text[start..pos];
                if !out.iter().any(|x| x == name) {
                    out.push(name.to_owned());
                }
            }
        }
    }

    fn node_is_within(&self, ancestor: usize, mut node: usize) -> bool {
        if node == ancestor {
            return true;
        }
        while let Some(parent) = self.source.parent(node) {
            if parent == ancestor {
                return true;
            }
            node = parent;
        }
        false
    }

    fn global_binding_dependencies(&self, binding: usize) -> Vec<String> {
        let mut out = Vec::new();
        for node in 0..self.source.node_count() {
            if !self.node_is_within(binding, node) {
                continue;
            }
            if let Some(element) = self.source.element(node) {
                for attribute in &element.attributes {
                    Self::scan_variable_tokens(&attribute.value, &mut out);
                }
            }
        }
        out
    }

    fn instantiate_global_binding(
        &self,
        doc: &XmlDocument,
        binding: usize,
        vars: &mut BTreeMap<String, Value>,
    ) -> Result<Value, XsltError> {
        if let Some(select) = self.source.attribute(binding, None, "select") {
            eval_expression(select, doc, 0, vars, &self.namespaces)
        } else {
            let fragment = self.child_sequence(doc, XNode::Tree(0), binding, None, vars)?;
            Ok(Value::ResultTreeFragment(fragment))
        }
    }

    /// Resolves top-level variables lazily in dependency order. XSLT top-level variables are in
    /// scope throughout the stylesheet, including in lexically earlier declarations; circular
    /// dependencies remain errors.
    fn resolve_global_variable(
        &self,
        doc: &XmlDocument,
        name: &str,
        vars: &mut BTreeMap<String, Value>,
        resolving: &mut Vec<String>,
    ) -> Result<Value, XsltError> {
        if let Some(value) = vars.get(name) {
            return Ok(value.clone());
        }
        let Some(binding) = self.global_binding_named(name) else {
            return Err(XsltError::new(format!("undefined XPath variable ${name}")));
        };
        if resolving.iter().any(|x| x == name) {
            return Err(XsltError::new(format!(
                "circular top-level variable dependency involving ${name}"
            )));
        }
        resolving.push(name.to_owned());
        let mut result = None;
        for dependency in self.global_binding_dependencies(binding) {
            if dependency != name
                && self.global_binding_named(&dependency).is_some()
                && !vars.contains_key(&dependency)
                && let Err(error) = self.resolve_global_variable(doc, &dependency, vars, resolving)
            {
                result = Some(Err(error));
                break;
            }
        }
        if result.is_none() {
            result = Some(self.instantiate_global_binding(doc, binding, vars));
        }
        resolving.pop();
        let Some(value_result) = result else {
            return Err(XsltError::new(
                "top-level variable resolution produced no value",
            ));
        };
        let value = value_result?;
        vars.insert(name.to_owned(), value.clone());
        Ok(value)
    }

    fn apply_xnode(
        &self,
        doc: &XmlDocument,
        node: XNode,
        mode: Option<&str>,
        vars: &mut BTreeMap<String, Value>,
    ) -> Result<ResultFragment, XsltError> {
        let mut best: Option<&Template> = None;
        for t in &self.templates {
            if t.mode.as_deref() != mode {
                continue;
            }
            if xslt_pattern_matches(doc, node, &t.pattern, vars, &self.namespaces)?
                && best.is_none_or(|b| {
                    t.priority > b.priority
                        || (t.priority.total_cmp(&b.priority) == std::cmp::Ordering::Equal
                            && t.order >= b.order)
                })
            {
                best = Some(t);
            }
        }
        if let Some(t) = best {
            return self.sequence(doc, node, t.node, mode, vars);
        }
        if self.depth.get() >= 64 {
            return Err(XsltError::new("XSLT template recursion limit exceeded"));
        }
        self.depth.set(self.depth.get() + 1);
        let _guard = RecursionGuard { depth: &self.depth };
        match node {
            XNode::Tree(index) => match doc.node_kind(index) {
                Some(XmlNodeKind::Document | XmlNodeKind::Element) => {
                    let mut out = ResultFragment::default();
                    for child in doc.children(index) {
                        out.append(self.apply_xnode(doc, XNode::Tree(*child), mode, vars)?);
                    }
                    Ok(out)
                }
                Some(XmlNodeKind::Text) => {
                    Ok(ResultFragment::text(doc.text(index).unwrap_or(""), false))
                }
                Some(
                    XmlNodeKind::Comment
                    | XmlNodeKind::ProcessingInstruction
                    | XmlNodeKind::Doctype,
                )
                | None => Ok(ResultFragment::default()),
            },
            XNode::Attribute { .. } | XNode::Namespace { .. } => {
                Ok(ResultFragment::text(string_value(doc, node), false))
            }
        }
    }

    fn sequence(
        &self,
        doc: &XmlDocument,
        context: XNode,
        template_node: usize,
        mode: Option<&str>,
        vars: &mut BTreeMap<String, Value>,
    ) -> Result<ResultFragment, XsltError> {
        if self.depth.get() >= 64 {
            return Err(XsltError::new("XSLT template recursion limit exceeded"));
        }
        self.depth.set(self.depth.get() + 1);
        let _guard = RecursionGuard { depth: &self.depth };
        let saved_vars = vars.clone();
        let mut out = ResultFragment::default();
        let mut error = None;
        for &n in self.source.children(template_node) {
            match self.instruction(doc, context, n, mode, vars) {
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
    fn eval_avt(
        &self,
        input: &str,
        doc: &XmlDocument,
        context: XNode,
        vars: &BTreeMap<String, Value>,
    ) -> Result<String, XsltError> {
        let mut out = String::new();
        let mut rest = input;
        while let Some(p) = rest.find('{') {
            out.push_str(&rest[..p]);
            if rest[p..].starts_with("{{") {
                out.push('{');
                rest = &rest[p + 2..];
                continue;
            }
            let Some(e) = rest[p..].find('}') else {
                return Err(XsltError::new("unterminated attribute value template"));
            };
            out.push_str(
                &eval_xnode_expression(
                    &rest[p + 1..p + e],
                    doc,
                    context,
                    &vars.clone(),
                    &self.namespaces,
                )?
                .string(doc),
            );
            rest = &rest[p + e + 1..];
        }
        out.push_str(rest.replace("}}", "}").as_str());
        Ok(out)
    }

    fn child_sequence(
        &self,
        doc: &XmlDocument,
        context: XNode,
        parent: usize,
        mode: Option<&str>,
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
            match self.instruction(doc, context, *c, mode, vars) {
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

    fn sort_nodes(
        &self,
        doc: &XmlDocument,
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
        let mut keyed = Vec::new();
        for node in nodes.drain(..) {
            let mut keys = Vec::new();
            for sort in &sorts {
                let select = self.source.attribute(*sort, None, "select").unwrap_or(".");
                let value =
                    eval_xnode_expression(select, doc, node, vars, &self.namespaces)?.string(doc);
                let numeric = self
                    .source
                    .attribute(*sort, None, "data-type")
                    .is_some_and(|v| v == "number");
                let descending = self
                    .source
                    .attribute(*sort, None, "order")
                    .is_some_and(|v| v == "descending");
                keys.push((value, numeric, descending));
            }
            keyed.push((keys, node));
        }
        keyed.sort_by(|a, b| {
            for ((av, numeric, descending), (bv, _, _)) in a.0.iter().zip(b.0.iter()) {
                let ordering = if *numeric {
                    let an = av.trim().parse::<f64>().unwrap_or(f64::NAN);
                    let bn = bv.trim().parse::<f64>().unwrap_or(f64::NAN);
                    an.partial_cmp(&bn).unwrap_or(std::cmp::Ordering::Equal)
                } else {
                    av.cmp(bv)
                };
                if ordering != std::cmp::Ordering::Equal {
                    return if *descending {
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

    fn with_params(
        &self,
        doc: &XmlDocument,
        context: XNode,
        instruction_node: usize,
        mode: Option<&str>,
        vars: &BTreeMap<String, Value>,
    ) -> Result<BTreeMap<String, Value>, XsltError> {
        let mut scoped = vars.clone();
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
                eval_xnode_expression(select, doc, context, &scoped, &self.namespaces)?
            } else {
                Value::ResultTreeFragment(self.child_sequence(
                    doc,
                    context,
                    *child,
                    mode,
                    &mut scoped,
                )?)
            };
            scoped.insert(name.to_owned(), value);
        }
        Ok(scoped)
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

    fn instruction(
        &self,
        doc: &XmlDocument,
        context: XNode,
        n: usize,
        mode: Option<&str>,
        vars: &mut BTreeMap<String, Value>,
    ) -> Result<ResultFragment, XsltError> {
        if let Some(text) = self.source.text(n) {
            return Ok(ResultFragment::text(text, false));
        }
        let Some(el) = self.source.element(n).cloned() else {
            return Ok(ResultFragment::default());
        };
        let xsl = el.name.namespace.as_deref() == Some("http://www.w3.org/1999/XSL/Transform");
        if !xsl {
            let name = qname(el.name.prefix.as_deref(), &el.name.local);
            let mut attributes = Vec::new();
            for attr in &el.attributes {
                let attr_name = qname(attr.name.prefix.as_deref(), &attr.name.local);
                let value = self.eval_avt(&attr.value, doc, context, vars)?;
                attributes.push((attr_name, value));
            }
            let mut element = ResultNode::Element {
                name,
                namespace_declarations: el.namespace_declarations.clone(),
                attributes,
                children: Vec::new(),
            };
            self.child_sequence(doc, context, n, mode, vars)?
                .consume_into_element(&mut element)?;
            return Ok(ResultFragment::node(element));
        }
        match el.name.local.as_str() {
            "apply-templates" => {
                let select = self.source.attribute(n, None, "select").unwrap_or("node()");
                let nodes = if select == "node()" {
                    {
                        let tree = context_tree_node(context);
                        doc.children(tree)
                            .iter()
                            .map(|child| XNode::Tree(*child))
                            .collect()
                    }
                } else {
                    match eval_xnode_expression(select, doc, context, vars, &self.namespaces)? {
                        Value::Nodes(nodes) => nodes,
                        _ => Vec::new(),
                    }
                };
                let selected_mode = self.source.attribute(n, None, "mode");
                let nodes = self.sort_nodes(doc, n, nodes, vars)?;
                let mut scoped = self.with_params(doc, context, n, mode, vars)?;
                let mut out = ResultFragment::default();
                for node in nodes {
                    out.append(self.apply_xnode(doc, node, selected_mode, &mut scoped)?);
                }
                Ok(out)
            }
            "value-of" => {
                let select = self
                    .source
                    .attribute(n, None, "select")
                    .ok_or_else(|| XsltError::new("value-of lacks select"))?;
                let value = eval_xnode_expression(select, doc, context, vars, &self.namespaces)?
                    .string(doc);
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
                match eval_xnode_expression(select, doc, context, vars, &self.namespaces)? {
                    Value::Nodes(nodes) => {
                        let mut out = ResultFragment::default();
                        for node in nodes {
                            if matches!(node, XNode::Attribute { .. }) {
                                out.append(ResultFragment::attribute(
                                    source_name(doc, node),
                                    string_value(doc, node),
                                ));
                            } else {
                                out.append(copy_source_xnode(doc, node, true));
                            }
                        }
                        Ok(out)
                    }
                    Value::ResultTreeFragment(fragment) => fragment.copy_nodes(),
                    value => Ok(ResultFragment::text(value.string(doc), false)),
                }
            }
            "for-each" => {
                let select = self
                    .source
                    .attribute(n, None, "select")
                    .ok_or_else(|| XsltError::new("for-each lacks select"))?;
                let Value::Nodes(nodes) =
                    eval_xnode_expression(select, doc, context, vars, &self.namespaces)?
                else {
                    return Err(XsltError::new("xsl:for-each select is not a node-set"));
                };
                let nodes = self.sort_nodes(doc, n, nodes, vars)?;
                let mut out = ResultFragment::default();
                for node in nodes {
                    out.append(self.child_sequence(doc, node, n, mode, vars)?);
                }
                Ok(out)
            }
            "if" => {
                let test = self
                    .source
                    .attribute(n, None, "test")
                    .ok_or_else(|| XsltError::new("if lacks test"))?;
                if eval_xnode_expression(test, doc, context, vars, &self.namespaces)?.boolean() {
                    self.child_sequence(doc, context, n, mode, vars)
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
                            if eval_xnode_expression(test, doc, context, vars, &self.namespaces)?
                                .boolean()
                            {
                                return self.child_sequence(doc, context, *child, mode, vars);
                            }
                        }
                        "otherwise" => otherwise = Some(*child),
                        _ => {}
                    }
                }
                otherwise.map_or_else(
                    || Ok(ResultFragment::default()),
                    |child| self.child_sequence(doc, context, child, mode, vars),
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
                let mut scoped = self.with_params(doc, context, n, mode, vars)?;
                self.sequence(doc, context, template, mode, &mut scoped)
            }
            "element" => {
                let name_avt = self
                    .source
                    .attribute(n, None, "name")
                    .ok_or_else(|| XsltError::new("xsl:element lacks name"))?;
                let name = self.eval_avt(name_avt, doc, context, vars)?;
                let (prefix, _) = split_valid_qname(&name)?;
                let namespace =
                    if let Some(namespace_avt) = self.source.attribute(n, None, "namespace") {
                        let uri = self.eval_avt(namespace_avt, doc, context, vars)?;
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
                self.child_sequence(doc, context, n, mode, vars)?
                    .consume_into_element(&mut element)?;
                Ok(ResultFragment::node(element))
            }
            "attribute" => {
                let name_avt = self
                    .source
                    .attribute(n, None, "name")
                    .ok_or_else(|| XsltError::new("xsl:attribute lacks name"))?;
                let name = self.eval_avt(name_avt, doc, context, vars)?;
                let (prefix, _) = split_valid_qname(&name)?;
                if name == "xmlns" || prefix == Some("xmlns") {
                    return Err(XsltError::new(
                        "xsl:attribute cannot directly create namespace declarations",
                    ));
                }
                if prefix.is_some() && self.stylesheet_namespace(n, prefix).is_none() {
                    return Err(XsltError::new(format!(
                        "xsl:attribute QName {name} uses an unbound namespace prefix"
                    )));
                }
                let value = self
                    .child_sequence(doc, context, n, mode, vars)?
                    .text_value()?;
                Ok(ResultFragment::attribute(name, value))
            }
            "message" | "sort" | "with-param" => Ok(ResultFragment::default()),
            "comment" => {
                let text = self
                    .child_sequence(doc, context, n, mode, vars)?
                    .text_value()?;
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
                let target = self.eval_avt(name_avt, doc, context, vars)?;
                let data = self
                    .child_sequence(doc, context, n, mode, vars)?
                    .text_value()?;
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
            "copy" => match context {
                XNode::Tree(index) => match doc.node_kind(index) {
                    Some(XmlNodeKind::Element) => {
                        let current = doc
                            .element(index)
                            .ok_or_else(|| XsltError::new("xsl:copy element kind mismatch"))?;
                        let mut element = ResultNode::Element {
                            name: qname(current.name.prefix.as_deref(), &current.name.local),
                            namespace_declarations: current.namespace_declarations.clone(),
                            attributes: Vec::new(),
                            children: Vec::new(),
                        };
                        self.child_sequence(doc, context, n, mode, vars)?
                            .consume_into_element(&mut element)?;
                        Ok(ResultFragment::node(element))
                    }
                    Some(XmlNodeKind::Document) => self.child_sequence(doc, context, n, mode, vars),
                    Some(
                        XmlNodeKind::Text
                        | XmlNodeKind::Comment
                        | XmlNodeKind::ProcessingInstruction,
                    ) => Ok(copy_source_xnode(doc, context, false)),
                    _ => Ok(ResultFragment::default()),
                },
                XNode::Attribute { .. } => Ok(ResultFragment::attribute(
                    source_name(doc, context),
                    string_value(doc, context),
                )),
                XNode::Namespace { .. } => Ok(copy_source_xnode(doc, context, false)),
            },
            "number" => {
                if let Some(value_select) = self.source.attribute(n, None, "value") {
                    let value =
                        eval_xnode_expression(value_select, doc, context, vars, &self.namespaces)?
                            .number(doc);
                    return Ok(ResultFragment::text(
                        xpath::xpath_number_string(value),
                        false,
                    ));
                }
                let mut position = 1usize;
                let tree_context = context_tree_node(context);
                if let Some(parent) = doc.parent(tree_context)
                    && let Some(current) = doc.element(tree_context)
                {
                    position = doc
                        .children(parent)
                        .iter()
                        .filter(|sibling| {
                            doc.element(**sibling)
                                .is_some_and(|e| e.name == current.name)
                        })
                        .position(|x| *x == tree_context)
                        .map_or(1, |x| x + 1);
                }
                Ok(ResultFragment::text(position.to_string(), false))
            }
            "fallback" => self.child_sequence(doc, context, n, mode, vars),
            "variable" | "param" => {
                let name = self
                    .source
                    .attribute(n, None, "name")
                    .ok_or_else(|| XsltError::new("variable lacks name"))?
                    .to_owned();
                if el.name.local == "variable" || !vars.contains_key(&name) {
                    let value = if let Some(select) = self.source.attribute(n, None, "select") {
                        eval_xnode_expression(select, doc, context, vars, &self.namespaces)?
                    } else {
                        Value::ResultTreeFragment(self.child_sequence(doc, context, n, mode, vars)?)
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

fn final_pattern_step(pattern: &str) -> &str {
    let mut last = 0usize;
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
            (None, '/') if square == 0 && paren == 0 => last = index + 1,
            _ => {}
        }
    }
    &pattern[last..]
}

/// XSLT 1.0 §5.5 default template priority.
fn default_pattern_priority(pattern: &str) -> f64 {
    split_pattern_union(pattern.trim())
        .iter()
        .map(|alternative| {
            let alternative = alternative.trim();
            if alternative == "/" {
                return -0.5;
            }
            if alternative.contains('[') {
                return 0.5;
            }
            let step = final_pattern_step(alternative).trim();
            let step = step
                .strip_prefix("child::")
                .or_else(|| step.strip_prefix("attribute::"))
                .or_else(|| step.strip_prefix('@'))
                .unwrap_or(step);
            if step == "*"
                || step.ends_with(":*")
                || matches!(
                    step,
                    "node()" | "text()" | "comment()" | "processing-instruction()"
                )
            {
                -0.5
            } else if step.starts_with("processing-instruction(") || split_valid_qname(step).is_ok()
            {
                0.0
            } else {
                0.5
            }
        })
        .fold(f64::NEG_INFINITY, f64::max)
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
