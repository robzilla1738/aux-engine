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

use ae_xml::{XmlDocument, XmlParser};

mod xpath;
use xpath::{XNode, XPathValue, evaluate_xpath_expression, string_value};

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
        for &binding in &self.top_level_bindings {
            let is_param = self
                .source
                .element(binding)
                .is_some_and(|e| e.name.local == "param");
            let Some(name) = self.source.attribute(binding, None, "name") else {
                continue;
            };
            if vars.contains_key(name) && is_param {
                continue;
            }
            let value = if let Some(select) = self.source.attribute(binding, None, "select") {
                eval_expression(select, &doc, 0, &vars, &self.namespaces)?
            } else {
                Value::String(self.source.string_value(binding))
            };
            vars.entry(name.to_owned()).or_insert(value);
        }
        for key in &self.key_definitions {
            for node in 0..doc.node_count() {
                if doc.element(node).is_none() || !pattern_matches(&doc, node, &key.pattern) {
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
        let body = self.apply(&doc, 0, None, &mut vars)?;
        if self.output_method == "xml" && !self.omit_xml_declaration {
            Ok(format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n{body}"
            ))
        } else {
            Ok(body)
        }
    }
    fn apply_xnode(
        &self,
        doc: &XmlDocument,
        node: XNode,
        mode: Option<&str>,
        vars: &mut BTreeMap<String, Value>,
    ) -> Result<String, XsltError> {
        match node {
            XNode::Tree(index) => self.apply(doc, index, mode, vars),
            XNode::Attribute { .. } | XNode::Namespace { .. } => Ok(string_value(doc, node)),
        }
    }

    fn apply(
        &self,
        doc: &XmlDocument,
        node: usize,
        mode: Option<&str>,
        vars: &mut BTreeMap<String, Value>,
    ) -> Result<String, XsltError> {
        let mut best: Option<&Template> = None;
        for t in &self.templates {
            if t.mode.as_deref() != mode {
                continue;
            }
            if pattern_matches(doc, node, &t.pattern)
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
        if self.depth.get() >= 32 {
            return Err(XsltError::new("XSLT template recursion limit exceeded"));
        }
        self.depth.set(self.depth.get() + 1);
        let _guard = RecursionGuard { depth: &self.depth };
        let mut out = String::new();
        for c in doc.children(node) {
            if doc.element(*c).is_some() {
                out.push_str(&self.apply(doc, *c, mode, vars)?);
            } else {
                out.push_str(&doc.string_value(*c));
            }
        }
        Ok(out)
    }
    fn sequence(
        &self,
        doc: &XmlDocument,
        context: usize,
        template_node: usize,
        mode: Option<&str>,
        vars: &mut BTreeMap<String, Value>,
    ) -> Result<String, XsltError> {
        if self.depth.get() >= 32 {
            return Err(XsltError::new("XSLT template recursion limit exceeded"));
        }
        self.depth.set(self.depth.get() + 1);
        let _guard = RecursionGuard { depth: &self.depth };
        let saved_vars = vars.clone();
        let mut out = String::new();
        let mut error = None;
        for &n in self.source.children(template_node) {
            match self.instruction(doc, context, n, mode, vars) {
                Ok(fragment) => out.push_str(&fragment),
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
        context: usize,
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
                &eval_expression(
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
        context: usize,
        parent: usize,
        mode: Option<&str>,
        vars: &mut BTreeMap<String, Value>,
    ) -> Result<String, XsltError> {
        let saved_vars = vars.clone();
        let mut out = String::new();
        let mut error = None;
        for c in self.source.children(parent) {
            if self.source.element(*c).is_some_and(|e| {
                e.name.namespace.as_deref() == Some("http://www.w3.org/1999/XSL/Transform")
                    && matches!(e.name.local.as_str(), "sort" | "with-param")
            }) {
                continue;
            }
            match self.instruction(doc, context, *c, mode, vars) {
                Ok(fragment) => out.push_str(&fragment),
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
            let XNode::Tree(tree_node) = node else {
                return Err(XsltError::new(
                    "xsl:sort over attribute or namespace nodes is unsupported",
                ));
            };
            let mut keys = Vec::new();
            for sort in &sorts {
                let select = self.source.attribute(*sort, None, "select").unwrap_or(".");
                let value =
                    eval_expression(select, doc, tree_node, vars, &self.namespaces)?.string(doc);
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
        context: usize,
        instruction_node: usize,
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
                eval_expression(select, doc, context, &scoped, &self.namespaces)?
            } else {
                Value::String(self.source.string_value(*child))
            };
            scoped.insert(name.to_owned(), value);
        }
        Ok(scoped)
    }

    fn instruction(
        &self,
        doc: &XmlDocument,
        context: usize,
        n: usize,
        mode: Option<&str>,
        vars: &mut BTreeMap<String, Value>,
    ) -> Result<String, XsltError> {
        if let Some(t) = self.source.text(n) {
            return Ok(escape_text(t));
        }
        let Some(el) = self.source.element(n).cloned() else {
            return Ok(String::new());
        };
        let xsl = el.name.namespace.as_deref() == Some("http://www.w3.org/1999/XSL/Transform");
        if !xsl {
            let q = qname(el.name.prefix.as_deref(), &el.name.local);
            let mut out = format!("<{q}");
            for (prefix, uri) in &el.namespace_declarations {
                if let Some(uri) = uri {
                    let xmlns = prefix
                        .as_ref()
                        .map_or_else(|| "xmlns".to_owned(), |p| format!("xmlns:{p}"));
                    let _ = write!(out, " {xmlns}=\"{}\"", escape_attr(uri));
                }
            }
            for a in &el.attributes {
                let name = qname(a.name.prefix.as_deref(), &a.name.local);
                let _ = write!(
                    out,
                    " {name}=\"{}\"",
                    escape_attr(&self.eval_avt(&a.value, doc, context, vars)?)
                );
            }
            out.push('>');
            out.push_str(&self.child_sequence(doc, context, n, mode, vars)?);
            return Ok(out + &format!("</{q}>"));
        }
        match el.name.local.as_str() {
            "apply-templates" => {
                let sel = self.source.attribute(n, None, "select").unwrap_or("node()");
                let nodes = if sel == "node()" {
                    doc.children(context)
                        .iter()
                        .map(|x| XNode::Tree(*x))
                        .collect()
                } else {
                    match eval_expression(sel, doc, context, vars, &self.namespaces)? {
                        Value::Nodes(x) => x,
                        _ => Vec::new(),
                    }
                };
                let m = self.source.attribute(n, None, "mode");
                let nodes = self.sort_nodes(doc, n, nodes, vars)?;
                let mut scoped = self.with_params(doc, context, n, vars)?;
                let mut o = String::new();
                for x in nodes {
                    o.push_str(&self.apply_xnode(doc, x, m, &mut scoped)?);
                }
                Ok(o)
            }
            "value-of" => {
                let select = self
                    .source
                    .attribute(n, None, "select")
                    .ok_or_else(|| XsltError::new("value-of lacks select"))?;
                let value =
                    eval_expression(select, doc, context, vars, &self.namespaces)?.string(doc);
                if self
                    .source
                    .attribute(n, None, "disable-output-escaping")
                    .is_some_and(|v| v == "yes")
                {
                    Ok(value)
                } else {
                    Ok(escape_text(&value))
                }
            }
            "copy-of" => {
                let select = self
                    .source
                    .attribute(n, None, "select")
                    .ok_or_else(|| XsltError::new("copy-of lacks select"))?;
                match eval_expression(select, doc, context, vars, &self.namespaces)? {
                    Value::Nodes(ns) => Ok(ns.iter().map(|x| serialize_xnode(doc, *x)).collect()),
                    v => Ok(v.string(doc)),
                }
            }
            "for-each" => {
                let select = self
                    .source
                    .attribute(n, None, "select")
                    .ok_or_else(|| XsltError::new("for-each lacks select"))?;
                let Value::Nodes(ns) =
                    eval_expression(select, doc, context, vars, &self.namespaces)?
                else {
                    return Ok(String::new());
                };
                let ns = self.sort_nodes(doc, n, ns, vars)?;
                let mut o = String::new();
                for x in ns {
                    let XNode::Tree(context_node) = x else {
                        return Err(XsltError::new(
                            "for-each over attribute or namespace nodes is not supported in XSLT result construction",
                        ));
                    };
                    o.push_str(&self.child_sequence(doc, context_node, n, mode, vars)?);
                }
                Ok(o)
            }
            "if" => {
                let test = self
                    .source
                    .attribute(n, None, "test")
                    .ok_or_else(|| XsltError::new("if lacks test"))?;
                if eval_expression(test, doc, context, vars, &self.namespaces)?.boolean() {
                    let mut o = String::new();
                    for c in self.source.children(n) {
                        o.push_str(&self.instruction(doc, context, *c, mode, vars)?);
                    }
                    Ok(o)
                } else {
                    Ok(String::new())
                }
            }
            "text" => {
                let text = self.source.string_value(n);
                if self
                    .source
                    .attribute(n, None, "disable-output-escaping")
                    .is_some_and(|v| v == "yes")
                {
                    Ok(text)
                } else {
                    Ok(escape_text(&text))
                }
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
                            if eval_expression(test, doc, context, vars, &self.namespaces)?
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
                    || Ok(String::new()),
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
                let mut scoped = self.with_params(doc, context, n, vars)?;
                self.sequence(doc, context, template, mode, &mut scoped)
            }
            "element" => {
                let name_avt = self
                    .source
                    .attribute(n, None, "name")
                    .ok_or_else(|| XsltError::new("xsl:element lacks name"))?;
                let name = self.eval_avt(name_avt, doc, context, vars)?;
                let mut out = format!("<{name}");
                for child in self.source.children(n) {
                    if self.source.element(*child).is_some_and(|e| {
                        e.name.local == "attribute"
                            && e.name.namespace.as_deref()
                                == Some("http://www.w3.org/1999/XSL/Transform")
                    }) {
                        let attr_avt = self
                            .source
                            .attribute(*child, None, "name")
                            .ok_or_else(|| XsltError::new("xsl:attribute lacks name"))?;
                        let attr = self.eval_avt(attr_avt, doc, context, vars)?;
                        let value = self.child_sequence(doc, context, *child, mode, vars)?;
                        let _ = write!(out, " {attr}=\"{}\"", escape_attr(&value));
                    }
                }
                out.push('>');
                for child in self.source.children(n) {
                    if self.source.element(*child).is_some_and(|e| {
                        e.name.local == "attribute"
                            && e.name.namespace.as_deref()
                                == Some("http://www.w3.org/1999/XSL/Transform")
                    }) {
                        continue;
                    }
                    out.push_str(&self.instruction(doc, context, *child, mode, vars)?);
                }
                let _ = write!(out, "</{name}>");
                Ok(out)
            }
            "attribute" | "message" => Ok(String::new()),
            "comment" => {
                let text = self.child_sequence(doc, context, n, mode, vars)?;
                if text.contains("--") || text.ends_with('-') {
                    return Err(XsltError::new("xsl:comment generated invalid comment data"));
                }
                Ok(format!("<!--{text}-->"))
            }
            "processing-instruction" => {
                let name_avt = self
                    .source
                    .attribute(n, None, "name")
                    .ok_or_else(|| XsltError::new("xsl:processing-instruction lacks name"))?;
                let target = self.eval_avt(name_avt, doc, context, vars)?;
                let data = self.child_sequence(doc, context, n, mode, vars)?;
                if target.eq_ignore_ascii_case("xml") || data.contains("?>") {
                    return Err(XsltError::new(
                        "invalid processing-instruction target or data",
                    ));
                }
                Ok(format!("<?{target} {data}?>"))
            }
            "copy" => {
                let Some(current) = doc.element(context) else {
                    return self.child_sequence(doc, context, n, mode, vars);
                };
                let q = qname(current.name.prefix.as_deref(), &current.name.local);
                let mut out = format!("<{q}");
                for a in &current.attributes {
                    let name = qname(a.name.prefix.as_deref(), &a.name.local);
                    let _ = write!(out, " {name}=\"{}\"", escape_attr(&a.value));
                }
                out.push('>');
                out.push_str(&self.child_sequence(doc, context, n, mode, vars)?);
                let _ = write!(out, "</{q}>");
                Ok(out)
            }
            "number" => {
                if let Some(value_select) = self.source.attribute(n, None, "value") {
                    let value =
                        eval_expression(value_select, doc, context, vars, &self.namespaces)?
                            .number(doc);
                    return Ok(xpath::xpath_number_string(value));
                }
                let mut position = 1usize;
                if let Some(parent) = doc.parent(context)
                    && let Some(current) = doc.element(context)
                {
                    position = doc
                        .children(parent)
                        .iter()
                        .filter(|sibling| {
                            doc.element(**sibling)
                                .is_some_and(|e| e.name == current.name)
                        })
                        .position(|x| *x == context)
                        .map_or(1, |x| x + 1);
                }
                Ok(position.to_string())
            }
            "fallback" => self.child_sequence(doc, context, n, mode, vars),
            "variable" | "param" => {
                let name = self
                    .source
                    .attribute(n, None, "name")
                    .ok_or_else(|| XsltError::new("variable lacks name"))?
                    .to_owned();
                if el.name.local == "variable" || !vars.contains_key(&name) {
                    let v = if let Some(sel) = self.source.attribute(n, None, "select") {
                        eval_expression(sel, doc, context, vars, &self.namespaces)?
                    } else {
                        Value::String(self.source.string_value(n))
                    };
                    vars.insert(name, v);
                }
                Ok(String::new())
            }
            other => Err(XsltError::new(format!(
                "unsupported or unknown XSLT instruction xsl:{other}"
            ))),
        }
    }
}

fn default_pattern_priority(pattern: &str) -> f64 {
    let pattern = pattern.trim();
    if pattern == "/" || pattern.contains("node()") || pattern.contains("text()") || pattern == "*"
    {
        -0.5
    } else if pattern.contains('/') || pattern.contains('[') {
        0.5
    } else {
        0.0
    }
}

fn node_matches(doc: &XmlDocument, node: usize, test: &str) -> bool {
    if test == "node()" {
        return true;
    }
    if test == "text()" {
        return doc.text(node).is_some();
    }
    let Some(element) = doc.element(node) else {
        return false;
    };
    if test == "*" {
        return true;
    }
    if let Some(prefix) = test.strip_suffix(":*") {
        return element.name.prefix.as_deref() == Some(prefix);
    }
    let (prefix, local) = test
        .split_once(':')
        .map_or((None, test), |(p, l)| (Some(p), l));
    element.name.local == local && prefix.is_none_or(|p| element.name.prefix.as_deref() == Some(p))
}

fn pattern_matches(doc: &XmlDocument, node: usize, pat: &str) -> bool {
    if pat.split('|').count() > 1 {
        return pat
            .split('|')
            .any(|part| pattern_matches(doc, node, part.trim()));
    }
    if pat == "/" {
        return node == 0;
    }
    let pat = pat.trim().trim_start_matches("//");
    let name = pat.rsplit('/').next().unwrap_or(pat);
    if !node_matches(doc, node, name.strip_prefix("child::").unwrap_or(name)) {
        return false;
    }
    // Match a simple ancestor chain when the pattern uses parent steps (`a/b`).
    let steps: Vec<&str> = pat.split('/').filter(|x| !x.is_empty()).collect();
    if steps.len() <= 1 {
        return true;
    }
    let mut current = Some(node);
    for step in steps.iter().rev() {
        let Some(n) = current else { return false };
        if !node_matches(doc, n, step) {
            return false;
        }
        current = doc.parent(n);
    }
    true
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
