#![forbid(unsafe_code)]

//! Streaming namespace-aware XML 1.0 and XHTML parsing for Aux Engine.
//!
//! Spec: XML 1.0 Fifth Edition, Namespaces in XML 1.0, and XHTML 1.0.

mod xhtml_entities;

use std::borrow::Cow;
use std::collections::HashMap;

use xhtml_entities::XHTML_ENTITIES;

/// XML fatal well-formedness error with byte position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlError {
    pub message: String,
    pub position: usize,
}

impl core::fmt::Display for XmlError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "XML well-formedness error at byte {}: {}",
            self.position, self.message
        )
    }
}
impl std::error::Error for XmlError {}

/// Expanded name used after namespace processing.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct XmlName {
    pub namespace: Option<String>,
    pub prefix: Option<String>,
    pub local: String,
}

/// XML attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlAttribute {
    pub name: XmlName,
    pub value: String,
}

/// Pull-parser event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XmlEvent {
    StartDocument,
    EndDocument,
    StartElement {
        name: XmlName,
        attributes: Vec<XmlAttribute>,
    },
    EndElement {
        name: XmlName,
    },
    Text(String),
    Cdata(String),
    Comment(String),
    ProcessingInstruction {
        target: String,
        data: String,
    },
    Doctype {
        name: String,
        public_id: Option<String>,
        system_id: Option<String>,
    },
}

/// Classification of a node in an [`XmlDocument`] tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XmlNodeKind {
    Document,
    Element,
    Text,
    Comment,
    ProcessingInstruction,
    Doctype,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OutputNode {
    Document,
    Element(XmlElement),
    Text(String),
    Comment(String),
    Pi {
        target: String,
        data: String,
    },
    Doctype {
        name: String,
        public_id: Option<String>,
        system_id: Option<String>,
    },
    /// Text node removed by XSLT whitespace stripping (XSLT 1.0 §3.4).
    Removed,
}

/// XML element node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlElement {
    pub name: XmlName,
    pub attributes: Vec<XmlAttribute>,
    /// Namespace declarations lexically present on this element as `(prefix, namespace)` pairs.
    /// `None` as prefix denotes the default namespace declaration.
    pub namespace_declarations: Vec<(Option<String>, Option<String>)>,
}

/// Owned XML tree used by XSLT and embedders needing random access.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlDocument {
    nodes: Vec<OutputNode>,
    children: Vec<Vec<usize>>,
    parent: Vec<Option<usize>>,
    root_element: Option<usize>,
    /// System identifiers of unparsed entities, in declaration order. The first declaration wins.
    unparsed_entities: HashMap<String, String>,
}

impl XmlDocument {
    fn new() -> Self {
        Self {
            nodes: vec![OutputNode::Document],
            children: vec![Vec::new()],
            parent: vec![None],
            root_element: None,
            unparsed_entities: HashMap::new(),
        }
    }

    /// URI of an unparsed entity declared in this document's DTD.
    ///
    /// Spec: XML 1.0 unparsed entity, exposed to XSLT as `unparsed-entity-uri()`.
    /// The value is the system identifier as written. Absent names have no URI.
    #[must_use]
    pub fn unparsed_entity_uri(&self, name: &str) -> Option<&str> {
        self.unparsed_entities.get(name).map(String::as_str)
    }
    fn add_node(&mut self, parent: usize, node: OutputNode) -> usize {
        let id = self.nodes.len();
        self.nodes.push(node);
        self.children.push(Vec::new());
        self.parent.push(Some(parent));
        if let Some(list) = self.children.get_mut(parent) {
            list.push(id);
        }
        id
    }
    /// Document node index (always zero).
    #[must_use]
    pub const fn document_node(&self) -> usize {
        0
    }
    /// Root element index, if the document is well formed.
    #[must_use]
    pub const fn root_element(&self) -> Option<usize> {
        self.root_element
    }
    /// Children in document order.
    #[must_use]
    pub fn children(&self, node: usize) -> &[usize] {
        self.children.get(node).map_or(&[], Vec::as_slice)
    }
    /// Parent node index.
    #[must_use]
    pub fn parent(&self, node: usize) -> Option<usize> {
        self.parent.get(node).copied().flatten()
    }
    /// Element payload.
    #[must_use]
    pub fn element(&self, node: usize) -> Option<&XmlElement> {
        match self.nodes.get(node) {
            Some(OutputNode::Element(el)) => Some(el),
            _ => None,
        }
    }
    /// Text payload.
    #[must_use]
    pub fn text(&self, node: usize) -> Option<&str> {
        match self.nodes.get(node) {
            Some(OutputNode::Text(t)) => Some(t),
            _ => None,
        }
    }
    /// Classifies a tree node.
    #[must_use]
    pub fn node_kind(&self, node: usize) -> Option<XmlNodeKind> {
        match self.nodes.get(node) {
            Some(OutputNode::Document) => Some(XmlNodeKind::Document),
            Some(OutputNode::Element(_)) => Some(XmlNodeKind::Element),
            Some(OutputNode::Text(_)) => Some(XmlNodeKind::Text),
            Some(OutputNode::Comment(_)) => Some(XmlNodeKind::Comment),
            Some(OutputNode::Pi { .. }) => Some(XmlNodeKind::ProcessingInstruction),
            Some(OutputNode::Doctype { .. }) => Some(XmlNodeKind::Doctype),
            Some(OutputNode::Removed) | None => None,
        }
    }
    /// Comment data if `node` is a comment.
    #[must_use]
    pub fn comment(&self, node: usize) -> Option<&str> {
        match self.nodes.get(node) {
            Some(OutputNode::Comment(data)) => Some(data),
            _ => None,
        }
    }
    /// Processing-instruction target and data if `node` is a processing instruction.
    #[must_use]
    pub fn processing_instruction(&self, node: usize) -> Option<(&str, &str)> {
        match self.nodes.get(node) {
            Some(OutputNode::Pi { target, data }) => Some((target, data)),
            _ => None,
        }
    }
    /// Number of nodes ever allocated in this tree. Node indices are stable and document-ordered.
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Removes text nodes that XSLT whitespace stripping excluded from the tree.
    ///
    /// Spec: XSLT 1.0 §3.4. Removed nodes keep their index slot but no longer appear as
    /// children, have no node kind, and contribute no text to string-values.
    pub fn strip_text_nodes(&mut self, nodes: &[usize]) {
        for &node in nodes {
            if !matches!(self.nodes.get(node), Some(OutputNode::Text(_))) {
                continue;
            }
            if let Some(Some(parent)) = self.parent.get(node).copied()
                && let Some(children) = self.children.get_mut(parent)
            {
                children.retain(|&child| child != node);
            }
            if let Some(slot) = self.parent.get_mut(node) {
                *slot = None;
            }
            if let Some(slot) = self.nodes.get_mut(node) {
                *slot = OutputNode::Removed;
            }
        }
    }

    /// Concatenated descendant text.
    #[must_use]
    pub fn string_value(&self, node: usize) -> String {
        let mut out = String::new();
        self.collect_text(node, &mut out);
        out
    }
    fn collect_text(&self, node: usize, out: &mut String) {
        if let Some(text) = self.text(node) {
            out.push_str(text);
        }
        for &child in self.children(node) {
            self.collect_text(child, out);
        }
    }
    /// Finds an attribute by namespace/local name. Empty namespace means no namespace.
    #[must_use]
    pub fn attribute(&self, node: usize, namespace: Option<&str>, local: &str) -> Option<&str> {
        self.element(node)?
            .attributes
            .iter()
            .find(|attr| attr.name.local == local && attr.name.namespace.as_deref() == namespace)
            .map(|attr| attr.value.as_str())
    }
    /// All element descendants in document order.
    #[must_use]
    pub fn descendants(&self, node: usize) -> Vec<usize> {
        let mut out = Vec::new();
        self.collect_descendants(node, &mut out);
        out
    }
    fn collect_descendants(&self, node: usize, out: &mut Vec<usize>) {
        for &child in self.children(node) {
            if self.element(child).is_some() {
                out.push(child);
            }
            self.collect_descendants(child, out);
        }
    }
}

#[derive(Debug)]
struct OpenElement {
    qname: String,
    expanded: XmlName,
    node: usize,
    namespaces: HashMap<String, Option<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntityExpansionAccounting {
    Enabled,
    Preaccounted,
}

/// Spec: Namespaces in XML 1.0 §3 (Reserved Prefixes and Namespace Names).
const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NAMESPACE: &str = "http://www.w3.org/2000/xmlns/";

/// Classifies an attribute as a namespace declaration, or `Ok(None)` when it is a normal attribute.
///
/// Spec: Namespaces in XML 1.0 §3 and §6.2 (default-namespace undeclaration is allowed; prefix
/// undeclaration and the `xml` / `xmlns` bindings are not).
fn namespace_binding(
    aname: &str,
    value: &str,
) -> Result<Option<(String, Option<String>)>, &'static str> {
    if aname == "xmlns" {
        if value == XML_NAMESPACE || value == XMLNS_NAMESPACE {
            return Err("reserved namespace URI cannot be bound as default");
        }
        let ns = if value.is_empty() {
            None
        } else {
            Some(value.to_owned())
        };
        return Ok(Some((String::new(), ns)));
    }
    let Some(prefix) = aname.strip_prefix("xmlns:") else {
        return Ok(None);
    };
    if prefix.is_empty() || prefix.contains(':') {
        return Err("invalid namespace prefix declaration");
    }
    if prefix == "xmlns" {
        return Err("cannot declare xmlns prefix");
    }
    if value.is_empty() {
        return Err("XML Namespaces 1.0 forbids unbinding a non-default prefix");
    }
    if value == XMLNS_NAMESPACE {
        return Err("cannot bind prefix to xmlns namespace");
    }
    if prefix == "xml" && value != XML_NAMESPACE {
        return Err("xml prefix must be bound to XML namespace");
    }
    if prefix != "xml" && value == XML_NAMESPACE {
        return Err("only xml prefix may be bound to XML namespace");
    }
    Ok(Some((prefix.to_owned(), Some(value.to_owned()))))
}

/// End offset of a markup span that opens at `pos`, or the end of `text` if the closer is absent.
fn markup_span_end(text: &str, pos: usize, open: &str, close: &str) -> Option<usize> {
    let body = text[pos..].strip_prefix(open)?;
    Some(
        body.find(close)
            .map_or(text.len(), |i| pos + open.len() + i + close.len()),
    )
}

/// Returns whether the document type names a W3C XHTML DTD whose standard
/// entity sets a browser XML parser knows without fetching the external DTD.
///
/// Spec: XHTML 1.0 §A.2 (Entity Sets); XML 1.0 §4.4.2 permits a non-validating
/// processor to skip external parameter entities, but web XHTML documents rely
/// on these standard public identifiers rather than network access to w3.org.
fn is_xhtml_doctype(name: &str, public_id: Option<&str>, system_id: Option<&str>) -> bool {
    if name != "html" {
        return false;
    }
    if public_id.is_some_and(|id| id.starts_with("-//W3C//DTD XHTML ")) {
        return true;
    }
    system_id.is_some_and(|id| {
        id.starts_with("http://www.w3.org/TR/xhtml")
            || id.starts_with("https://www.w3.org/TR/xhtml")
            || id.starts_with("http://www.w3.org/2002/04/xhtml-math-svg/")
            || id.starts_with("https://www.w3.org/2002/04/xhtml-math-svg/")
    })
}

/// Pull XML parser over a UTF-8 string input.
#[derive(Debug)]
pub struct XmlParser<'a> {
    input: Cow<'a, str>,
    pos: usize,
    events: std::collections::VecDeque<XmlEvent>,
    open: Vec<OpenElement>,
    entities: HashMap<String, String>,
    parameter_entities: HashMap<String, String>,
    active_entities: Vec<String>,
    expansion_bytes: usize,
    entity_depth: usize,
    max_expansion_bytes: usize,
    entity_expansion_accounting: EntityExpansionAccounting,
    document: XmlDocument,
    current_node: usize,
    started: bool,
    ended: bool,
    root_seen: bool,
}

impl<'a> XmlParser<'a> {
    /// Creates a parser.
    ///
    /// The default expansion ceiling is 4 MiB of entity replacement text. A billion-laughs
    /// payload is a few hundred bytes of nested internal entities whose expanded form is
    /// exponential (the canonical attack exceeds 10^9 bytes). Cost is memoized on the entity
    /// graph, so that attack is rejected in polynomial time before a replacement tree is built
    /// (XML 1.0 §4.4–§4.5 inclusion, bounded so the process cannot be forced to materialize the
    /// expansion). 4 MiB is above ordinary internal-entity use — character entities and repeated
    /// boilerplate, typically kilobytes — and far below the attack, so a well-formed document
    /// that uses a reasonable number of entities still parses. The ceiling counts expanded
    /// replacement bytes, not source size. [`Self::set_entity_expansion_limit`] raises it when
    /// a caller intentionally expands more.
    #[must_use]
    pub fn new(input: &'a str) -> Self {
        let stripped = input.strip_prefix('\u{feff}').unwrap_or(input);
        let normalized = if stripped.contains('\r') {
            Cow::Owned(stripped.replace("\r\n", "\n").replace('\r', "\n"))
        } else {
            Cow::Borrowed(stripped)
        };
        Self {
            input: normalized,
            pos: 0,
            events: std::collections::VecDeque::default(),
            open: Vec::new(),
            entities: HashMap::new(),
            parameter_entities: HashMap::new(),
            active_entities: Vec::new(),
            expansion_bytes: 0,
            entity_depth: 0,
            max_expansion_bytes: 4 * 1024 * 1024,
            entity_expansion_accounting: EntityExpansionAccounting::Enabled,
            document: XmlDocument::new(),
            current_node: 0,
            started: false,
            ended: false,
            root_seen: false,
        }
    }

    /// Sets the maximum number of bytes produced by entity expansion.
    pub fn set_entity_expansion_limit(&mut self, bytes: usize) {
        self.max_expansion_bytes = bytes;
    }

    /// Parses the entire input into an owned namespace-aware tree.
    ///
    /// # Errors
    /// Returns an error for any XML well-formedness violation.
    pub fn parse_document(input: &'a str) -> Result<XmlDocument, XmlError> {
        let mut parser = Self::new(input);
        while parser.next_event()?.is_some() {}
        Ok(parser.document)
    }

    /// Parses XHTML. XHTML is XML; strict XML well-formedness is intentionally unchanged.
    ///
    /// # Errors
    /// Returns an error for any XML well-formedness violation.
    pub fn parse_xhtml(input: &'a str) -> Result<XmlDocument, XmlError> {
        Self::parse_document(input)
    }

    /// Returns the tree accumulated so far.
    #[must_use]
    pub const fn document(&self) -> &XmlDocument {
        &self.document
    }

    /// Pulls the next XML event, or `None` after end-document.
    ///
    /// # Errors
    /// Returns an error for any XML well-formedness violation.
    pub fn next_event(&mut self) -> Result<Option<XmlEvent>, XmlError> {
        if let Some(event) = self.events.pop_front() {
            return Ok(Some(event));
        }
        if self.ended {
            return Ok(None);
        }
        if !self.started {
            self.started = true;
            self.xml_decl()?;
            return Ok(Some(XmlEvent::StartDocument));
        }
        if self.open.is_empty() {
            // Whitespace in the prolog/epilog is Misc rather than character data. Comments and
            // processing instructions remain events and are never consumed here.
            self.skip_ws();
        }
        if self.pos >= self.input.len() {
            if let Some(open) = self.open.last() {
                return Err(self.err(format!("unclosed element <{}>", open.qname)));
            }
            // Spec: XML 1.0 §2.1 [1] document ::= prolog element Misc*
            if !self.root_seen {
                return Err(self.err("document lacks root element"));
            }
            self.ended = true;
            return Ok(Some(XmlEvent::EndDocument));
        }
        if self.open.is_empty()
            && self.root_seen
            && !self.input[self.pos..].starts_with("<!--")
            && !self.input[self.pos..].starts_with("<?")
        {
            return Err(self.err("content after document element"));
        }
        if self.input[self.pos..].starts_with("</") {
            return self.end_element().map(Some);
        }
        if self.input[self.pos..].starts_with("<!--") {
            return self.comment().map(Some);
        }
        if self.input[self.pos..].starts_with("<![CDATA[") {
            return self.cdata().map(Some);
        }
        if self.input[self.pos..].starts_with("<?") {
            return self.pi().map(Some);
        }
        if self.input[self.pos..].starts_with("<!DOCTYPE") {
            return self.doctype().map(Some);
        }
        if self.input[self.pos..].starts_with('<') {
            return self.start_element().map(Some);
        }
        self.text().map(Some)
    }

    fn err(&self, message: impl Into<String>) -> XmlError {
        XmlError {
            message: message.into(),
            position: self.pos,
        }
    }
    fn starts(&self, s: &str) -> bool {
        self.input.get(self.pos..).is_some_and(|x| x.starts_with(s))
    }
    fn consume(&mut self, s: &str) -> bool {
        if self.starts(s) {
            self.pos += s.len();
            true
        } else {
            false
        }
    }
    fn skip_ws(&mut self) {
        let _ = self.skip_ws_counted();
    }
    fn skip_ws_counted(&mut self) -> bool {
        let start = self.pos;
        while self.input[self.pos..]
            .chars()
            .next()
            .is_some_and(|c| matches!(c, ' ' | '\t' | '\r' | '\n'))
        {
            self.pos += self.input[self.pos..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
        }
        self.pos > start
    }
    fn charge_expansion_bytes(&mut self, bytes: usize) -> Result<(), XmlError> {
        self.expansion_bytes = self
            .expansion_bytes
            .checked_add(bytes)
            .ok_or_else(|| self.err("entity expansion limit exceeded"))?;
        if self.expansion_bytes > self.max_expansion_bytes {
            return Err(self.err("entity expansion limit exceeded"));
        }
        Ok(())
    }
    /// XML 1.0 Fifth Edition `[4] NameStartChar`.
    fn name_start(c: char) -> bool {
        matches!(c,
            ':' | 'A'..='Z' | '_' | 'a'..='z'
            | '\u{c0}'..='\u{d6}' | '\u{d8}'..='\u{f6}' | '\u{f8}'..='\u{2ff}'
            | '\u{370}'..='\u{37d}' | '\u{37f}'..='\u{1fff}'
            | '\u{200c}'..='\u{200d}' | '\u{2070}'..='\u{218f}'
            | '\u{2c00}'..='\u{2fef}' | '\u{3001}'..='\u{d7ff}'
            | '\u{f900}'..='\u{fdcf}' | '\u{fdf0}'..='\u{fffd}'
            | '\u{10000}'..='\u{effff}')
    }
    /// XML 1.0 Fifth Edition `[4a] NameChar`.
    fn name_char(c: char) -> bool {
        Self::name_start(c)
            || matches!(c,
                '-' | '.' | '0'..='9' | '\u{b7}'
                | '\u{300}'..='\u{36f}' | '\u{203f}'..='\u{2040}')
    }
    fn take_name(&mut self) -> Result<String, XmlError> {
        let start = self.pos;
        let mut chars = self.input[self.pos..].chars();
        let Some(first) = chars.next() else {
            return Err(self.err("expected XML name"));
        };
        if !Self::name_start(first) {
            return Err(self.err("expected XML name"));
        }
        self.pos += first.len_utf8();
        while let Some(c) = self.input[self.pos..].chars().next() {
            if !Self::name_char(c) {
                break;
            }
            self.pos += c.len_utf8();
        }
        Ok(self.input[start..self.pos].to_owned())
    }
    /// `SYSTEM` or `PUBLIC` external identifier. Returns the system literal.
    fn external_id(&mut self) -> Result<String, XmlError> {
        if self.consume("SYSTEM") {
            if !self.skip_ws_counted() {
                return Err(self.err("SYSTEM identifier lacks whitespace"));
            }
            return self.literal();
        }
        if self.consume("PUBLIC") {
            if !self.skip_ws_counted() {
                return Err(self.err("PUBLIC identifier lacks whitespace"));
            }
            let _public_id = self.literal()?;
            if !self.skip_ws_counted() {
                return Err(self.err("missing whitespace before system identifier"));
            }
            return self.literal();
        }
        Err(self.err("external entity declaration lacks SYSTEM or PUBLIC"))
    }

    fn literal(&mut self) -> Result<String, XmlError> {
        let quote = self.input[self.pos..]
            .chars()
            .next()
            .ok_or_else(|| self.err("expected quote"))?;
        if !matches!(quote, '\'' | '"') {
            return Err(self.err("expected quote"));
        }
        self.pos += 1;
        let start = self.pos;
        while self.pos < self.input.len() && !self.input[self.pos..].starts_with(quote) {
            self.pos += self.input[self.pos..]
                .chars()
                .next()
                .map_or(1, char::len_utf8);
        }
        if self.pos >= self.input.len() {
            return Err(self.err("unterminated literal"));
        }
        let value = self.input[start..self.pos].to_owned();
        self.pos += 1;
        Ok(value)
    }

    /// Installs the standard XHTML entity sets as if the external DTD subset
    /// had been read. Internal-subset declarations keep precedence because the
    /// catalog is inserted only for names not already declared.
    fn install_xhtml_entity_catalog(&mut self) {
        for (name, character) in XHTML_ENTITIES {
            self.entities
                .entry((*name).to_owned())
                .or_insert_with(|| character.to_string());
        }
    }

    fn xml_decl(&mut self) -> Result<(), XmlError> {
        let declaration = self.starts("<?xml")
            && self.input[self.pos + 5..]
                .chars()
                .next()
                .is_some_and(|c| matches!(c, ' ' | '\t' | '\r' | '\n' | '?'));
        if self.pos == 0 && declaration {
            let end = self.input[self.pos..]
                .find("?>")
                .ok_or_else(|| self.err("unterminated XML declaration"))?;
            let body = &self.input[self.pos + 5..self.pos + end];
            Self::validate_xml_decl_body(body).map_err(|message| XmlError {
                message,
                position: self.pos,
            })?;
            self.pos += end + 2;
        }
        Ok(())
    }

    fn validate_xml_decl_body(body: &str) -> Result<(), String> {
        fn space(input: &str, pos: &mut usize) -> bool {
            let start = *pos;
            while input[*pos..]
                .chars()
                .next()
                .is_some_and(|c| matches!(c, ' ' | '\t' | '\r' | '\n'))
            {
                *pos += input[*pos..].chars().next().map_or(0, char::len_utf8);
            }
            *pos > start
        }
        fn word(input: &str, pos: &mut usize, expected: &str) -> bool {
            if input[*pos..].starts_with(expected) {
                *pos += expected.len();
                true
            } else {
                false
            }
        }
        fn literal(input: &str, pos: &mut usize) -> Result<String, String> {
            let quote = input[*pos..]
                .chars()
                .next()
                .ok_or_else(|| "expected quoted XML declaration value".to_owned())?;
            if !matches!(quote, '\'' | '"') {
                return Err("expected quoted XML declaration value".to_owned());
            }
            *pos += 1;
            let start = *pos;
            while *pos < input.len() && !input[*pos..].starts_with(quote) {
                *pos += input[*pos..].chars().next().map_or(1, char::len_utf8);
            }
            if *pos >= input.len() {
                return Err("unterminated XML declaration value".to_owned());
            }
            let value = input[start..*pos].to_owned();
            *pos += 1;
            Ok(value)
        }
        let mut pos = 0usize;
        if !space(body, &mut pos) || !word(body, &mut pos, "version") {
            return Err("XML declaration must begin with version".to_owned());
        }
        space(body, &mut pos);
        if !word(body, &mut pos, "=") {
            return Err("XML declaration version lacks =".to_owned());
        }
        space(body, &mut pos);
        if literal(body, &mut pos)? != "1.0" {
            return Err("only XML version 1.0 is supported".to_owned());
        }

        // VersionInfo, the optional EncodingDecl, and the optional SDDecl are separate
        // grammatical tokens. XML requires whitespace before each of them; in particular
        // `version="1.0"standalone="yes"` is not a declaration.
        let mut token_separated = space(body, &mut pos);
        if token_separated && word(body, &mut pos, "encoding") {
            space(body, &mut pos);
            if !word(body, &mut pos, "=") {
                return Err("encoding declaration lacks =".to_owned());
            }
            space(body, &mut pos);
            let encoding = literal(body, &mut pos)?;
            let mut chars = encoding.chars();
            if !chars.next().is_some_and(|c| c.is_ascii_alphabetic())
                || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            {
                return Err("invalid encoding declaration name".to_owned());
            }
            token_separated = space(body, &mut pos);
            if pos < body.len() && !token_separated {
                return Err("missing whitespace after encoding declaration".to_owned());
            }
        }
        if pos < body.len() {
            if !token_separated {
                return Err("missing whitespace before standalone declaration".to_owned());
            }
            if !word(body, &mut pos, "standalone") {
                return Err("trailing content in XML declaration".to_owned());
            }
            space(body, &mut pos);
            if !word(body, &mut pos, "=") {
                return Err("standalone declaration lacks =".to_owned());
            }
            space(body, &mut pos);
            let standalone = literal(body, &mut pos)?;
            if !matches!(standalone.as_str(), "yes" | "no") {
                return Err("standalone must be yes or no".to_owned());
            }
            space(body, &mut pos);
        }
        if pos == body.len() {
            Ok(())
        } else {
            Err("trailing content in XML declaration".to_owned())
        }
    }

    fn doctype(&mut self) -> Result<XmlEvent, XmlError> {
        if self.root_seen || !self.open.is_empty() {
            return Err(self.err("DOCTYPE must precede document element"));
        }
        self.pos += 9;
        self.skip_ws();
        let name = self.take_name()?;
        self.skip_ws();
        let mut public_id = None;
        let mut system_id = None;
        if self.consume("PUBLIC") {
            self.skip_ws();
            public_id = Some(self.literal()?);
            self.skip_ws();
            system_id = Some(self.literal()?);
            self.skip_ws();
        } else if self.consume("SYSTEM") {
            self.skip_ws();
            system_id = Some(self.literal()?);
            self.skip_ws();
        }
        if self.consume("[") {
            loop {
                self.skip_ws();
                if self.consume("]") {
                    break;
                }
                if self.starts("<!ENTITY") {
                    self.entity_decl()?;
                } else if self.starts("<!--") {
                    self.dtd_comment()?;
                } else if self.starts("<?") {
                    self.dtd_pi()?;
                } else if self.starts("<") {
                    self.skip_markup_decl()?;
                } else {
                    return Err(self.err("invalid internal DTD subset"));
                }
            }
            self.skip_ws();
        }
        if !self.consume(">") {
            return Err(self.err("unterminated DOCTYPE"));
        }
        if is_xhtml_doctype(&name, public_id.as_deref(), system_id.as_deref()) {
            self.install_xhtml_entity_catalog();
        }
        let node = OutputNode::Doctype {
            name: name.clone(),
            public_id: public_id.clone(),
            system_id: system_id.clone(),
        };
        self.document.add_node(self.current_node, node);
        Ok(XmlEvent::Doctype {
            name,
            public_id,
            system_id,
        })
    }

    fn dtd_comment(&mut self) -> Result<(), XmlError> {
        self.pos += 4;
        let data = self.scan_until("-->", "comment")?;
        if data.contains("--") || data.ends_with('-') {
            return Err(self.err("-- in XML comment"));
        }
        if Self::invalid_text(&data) {
            return Err(self.err("invalid XML character in comment"));
        }
        Ok(())
    }

    /// Spec: XML 1.0 §2.6 [16] PI ::= '<?' PITarget (S (Char* - (Char* '?>' Char*)))? '?>'
    fn dtd_pi(&mut self) -> Result<(), XmlError> {
        self.pos += 2;
        let target = self.take_name()?;
        if target.eq_ignore_ascii_case("xml") {
            return Err(self.err("reserved processing instruction target"));
        }
        let had_ws = self.skip_ws_counted();
        let data = if self.consume("?>") {
            String::new()
        } else {
            if !had_ws {
                return Err(self.err("missing whitespace after processing instruction target"));
            }
            self.scan_until("?>", "processing instruction")?
        };
        if Self::invalid_text(&data) {
            return Err(self.err("invalid XML character in processing instruction"));
        }
        Ok(())
    }

    fn entity_decl(&mut self) -> Result<(), XmlError> {
        self.pos += 8;
        self.skip_ws();
        let parameter = self.consume("%");
        if parameter {
            if !self.input[self.pos..]
                .chars()
                .next()
                .is_some_and(|c| matches!(c, ' ' | '\t' | '\r' | '\n'))
            {
                return Err(self.err("parameter entity marker must be followed by whitespace"));
            }
            self.skip_ws();
        }
        let name = self.take_name()?;
        self.skip_ws();
        if self.input[self.pos..].starts_with(['\'', '"']) {
            let literal_value = self.literal()?;
            let replacement =
                self.construct_entity_replacement(&literal_value, 0, &mut Vec::new())?;
            if parameter {
                self.parameter_entities.entry(name).or_insert(replacement);
            } else if !self.document.unparsed_entities.contains_key(&name) {
                // The first declaration wins. An earlier unparsed entity keeps the name.
                self.entities.entry(name).or_insert(replacement);
            }
        } else {
            // External parsed entities are outside this parser's non-validating scope.
            // Unparsed entities (NDATA) record the system identifier and are never fetched.
            let system_id = self.external_id()?;
            self.skip_ws();
            if self.starts("NDATA") {
                if parameter {
                    return Err(self.err("parameter entity cannot declare NDATA"));
                }
                self.pos += 5;
                if !self.skip_ws_counted() {
                    return Err(self.err("NDATA must be followed by whitespace"));
                }
                let _notation = self.take_name()?;
                if !self.entities.contains_key(&name) {
                    self.document
                        .unparsed_entities
                        .entry(name)
                        .or_insert(system_id);
                }
            }
            self.skip_ws();
            if !self.consume(">") {
                return Err(self.err("unterminated entity declaration"));
            }
            return Ok(());
        }
        self.skip_ws();
        if !self.consume(">") {
            return Err(self.err("unterminated entity declaration"));
        }
        Ok(())
    }

    /// XML 1.0 §4.5: construct an internal entity's replacement text before it is included.
    /// Character references and parameter-entity references in the literal entity value are
    /// replaced here; general-entity references are deliberately left in place so they are
    /// bypassed at declaration time and expanded only when the entity itself is included.
    fn construct_entity_replacement(
        &mut self,
        literal_value: &str,
        depth: usize,
        visiting: &mut Vec<String>,
    ) -> Result<String, XmlError> {
        if depth >= 32 {
            return Err(self.err("parameter entity recursion limit exceeded"));
        }
        let mut out = String::new();
        let mut pos = 0usize;
        while pos < literal_value.len() {
            let rest = &literal_value[pos..];
            if let Some(after_percent) = rest.strip_prefix('%') {
                let Some(end) = after_percent.find(';') else {
                    return Err(self.err("unterminated parameter entity reference in entity value"));
                };
                let name = &after_percent[..end];
                if name.is_empty()
                    || !name.chars().next().is_some_and(Self::name_start)
                    || !name.chars().all(Self::name_char)
                {
                    return Err(self.err("invalid parameter entity reference name"));
                }
                if visiting.iter().any(|x| x == name) {
                    return Err(self.err(format!("recursive parameter entity %{name};")));
                }
                let replacement = self
                    .parameter_entities
                    .get(name)
                    .ok_or_else(|| self.err(format!("undefined parameter entity %{name};")))?
                    .clone();
                if !replacement.contains('%')
                    && self.expansion_bytes.saturating_add(replacement.len())
                        > self.max_expansion_bytes
                {
                    return Err(self.err("entity expansion limit exceeded"));
                }
                // References inside entity values are included in literal: unlike parameter
                // references between DTD declarations, no padding spaces are attached here.
                visiting.push(name.to_owned());
                let expanded =
                    self.construct_entity_replacement(&replacement, depth + 1, visiting)?;
                visiting.pop();
                out.push_str(&expanded);
                if out.len() > self.max_expansion_bytes {
                    return Err(self.err("entity expansion limit exceeded"));
                }
                pos += end + 2;
            } else if rest.starts_with('&') {
                let (body, next) =
                    Self::reference_body(literal_value, pos).map_err(|m| self.err(m))?;
                if body.starts_with('#') {
                    let mut clone = Self::new("");
                    let expanded = clone.expand_char_reference(&body)?;
                    if depth > 0 {
                        self.charge_expansion_bytes(expanded.len())?;
                    }
                    out.push_str(&expanded);
                } else {
                    // XML 1.0 §4.5: general-entity references in EntityValue are bypassed.
                    if depth > 0 {
                        self.charge_expansion_bytes(body.len() + 2)?;
                    }
                    out.push('&');
                    out.push_str(&body);
                    out.push(';');
                }
                pos = next;
            } else {
                let ch = rest
                    .chars()
                    .next()
                    .ok_or_else(|| self.err("truncated entity value"))?;
                if !Self::valid_xml_char(ch) {
                    return Err(self.err("invalid XML character in entity value"));
                }
                let ch_len = ch.len_utf8();
                if depth > 0 {
                    self.charge_expansion_bytes(ch_len)?;
                }
                out.push(ch);
                pos += ch_len;
            }
        }
        Ok(out)
    }

    fn skip_markup_decl(&mut self) -> Result<(), XmlError> {
        let mut quote = None;
        while self.pos < self.input.len() {
            let c = self.input[self.pos..]
                .chars()
                .next()
                .ok_or_else(|| self.err("truncated markup declaration"))?;
            self.pos += c.len_utf8();
            match (quote, c) {
                (None, '\'' | '"') => quote = Some(c),
                (Some(q), x) if x == q => quote = None,
                (None, '>') => return Ok(()),
                _ => {}
            }
        }
        Err(self.err("unterminated markup declaration"))
    }

    fn split_qname(qname: &str) -> Result<(Option<String>, String), String> {
        let parts: Vec<_> = qname.split(':').collect();
        match parts.as_slice() {
            [local] if !local.is_empty() => Ok((None, (*local).to_owned())),
            [prefix, local] if !prefix.is_empty() && !local.is_empty() => {
                Ok((Some((*prefix).to_owned()), (*local).to_owned()))
            }
            _ => Err(format!("invalid QName {qname}")),
        }
    }

    fn start_element(&mut self) -> Result<XmlEvent, XmlError> {
        if self.root_seen && self.open.is_empty() {
            return Err(self.err("multiple document elements"));
        }
        self.pos += 1;
        let qname = self.take_name()?;
        let mut raw_attrs = Vec::<(String, String)>::new();
        let local_ns = HashMap::new();
        loop {
            let had_ws = self.skip_ws_counted();
            if self.consume("/>") {
                return self.finish_start(qname, raw_attrs, true, local_ns);
            }
            if self.consume(">") {
                return self.finish_start(qname, raw_attrs, false, local_ns);
            }
            if self.pos >= self.input.len() {
                return Err(self.err("unterminated start tag"));
            }
            // Spec: XML 1.0 §3.1 [40] STag ::= '<' Name (S Attribute)* S? '>'
            if !had_ws {
                return Err(self.err("missing whitespace before attribute"));
            }
            let aname = self.take_name()?;
            self.skip_ws();
            if !self.consume("=") {
                return Err(self.err("expected = after attribute name"));
            }
            self.skip_ws();
            let quote_pos = self.pos;
            let raw = self.literal().map_err(|mut e| {
                e.position = quote_pos;
                e
            })?;
            if raw.contains('<') {
                return Err(self.err("literal < in attribute value"));
            }
            let value = self.expand_attribute_text(&raw, 0)?;
            if raw_attrs.iter().any(|(n, _)| n == &aname) {
                return Err(self.err("duplicate attribute"));
            }
            raw_attrs.push((aname, value));
        }
    }

    fn finish_start(
        &mut self,
        qname: String,
        raw_attrs: Vec<(String, String)>,
        empty: bool,
        mut local_ns: HashMap<String, Option<String>>,
    ) -> Result<XmlEvent, XmlError> {
        let inherited = self
            .open
            .last()
            .map_or_else(HashMap::new, |x| x.namespaces.clone());
        local_ns.extend(inherited);
        let mut attrs = Vec::new();
        let mut namespace_declarations = Vec::new();
        for (aname, value) in &raw_attrs {
            let Some((key, ns)) = namespace_binding(aname, value).map_err(|m| self.err(m))? else {
                continue;
            };
            let decl_prefix = if key.is_empty() {
                None
            } else {
                Some(key.clone())
            };
            local_ns.insert(key, ns.clone());
            namespace_declarations.push((decl_prefix, ns));
        }
        let (eprefix, elocal) = Self::split_qname(&qname).map_err(|m| self.err(m))?;
        let ens = match &eprefix {
            Some(p) if p == "xml" => Some(XML_NAMESPACE.to_owned()),
            Some(p) => local_ns.get(p).cloned().flatten(),
            None => local_ns.get("").cloned().flatten(),
        };
        if eprefix.is_some() && ens.is_none() {
            return Err(self.err("unbound element namespace prefix"));
        }
        let name = XmlName {
            namespace: ens,
            prefix: eprefix,
            local: elocal,
        };
        for (aname, value) in raw_attrs {
            if aname == "xmlns" || aname.starts_with("xmlns:") {
                continue;
            }
            let (prefix, local) = Self::split_qname(&aname).map_err(|m| self.err(m))?;
            let ns = match &prefix {
                Some(p) if p == "xml" => Some(XML_NAMESPACE.to_owned()),
                Some(p) => local_ns.get(p).cloned().flatten(),
                None => None,
            };
            if prefix.is_some() && ns.is_none() {
                return Err(self.err("unbound attribute namespace prefix"));
            }
            if attrs
                .iter()
                .any(|a: &XmlAttribute| a.name.local == local && a.name.namespace == ns)
            {
                return Err(self.err("duplicate expanded attribute"));
            }
            attrs.push(XmlAttribute {
                name: XmlName {
                    namespace: ns,
                    prefix,
                    local,
                },
                value,
            });
        }
        let element = XmlElement {
            name: name.clone(),
            attributes: attrs.clone(),
            namespace_declarations,
        };
        let node = self
            .document
            .add_node(self.current_node, OutputNode::Element(element));
        if self.open.is_empty() {
            self.root_seen = true;
            self.document.root_element = Some(node);
        }
        if empty {
            return Ok(XmlEvent::StartElement {
                name,
                attributes: attrs,
            }
            .and_end(self, node));
        }
        self.open.push(OpenElement {
            qname,
            expanded: name.clone(),
            node,
            namespaces: local_ns,
        });
        self.current_node = node;
        Ok(XmlEvent::StartElement {
            name,
            attributes: attrs,
        })
    }

    fn end_element(&mut self) -> Result<XmlEvent, XmlError> {
        self.pos += 2;
        let qname = self.take_name()?;
        self.skip_ws();
        if !self.consume(">") {
            return Err(self.err("unterminated end tag"));
        }
        let Some(open) = self.open.pop() else {
            return Err(self.err("end tag without start tag"));
        };
        if open.qname != qname {
            return Err(self.err(format!(
                "mismatched end tag </{qname}> for <{}>",
                open.qname
            )));
        }
        self.current_node = self.parent_node(open.node);
        Ok(XmlEvent::EndElement {
            name: open.expanded,
        })
    }
    fn parent_node(&self, node: usize) -> usize {
        self.document.parent(node).unwrap_or(0)
    }

    fn valid_xml_char(c: char) -> bool {
        matches!(c, '\t' | '\r' | '\n' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')
    }

    fn reference_body(text: &str, amp: usize) -> Result<(String, usize), String> {
        let rest = &text[amp + 1..];
        let Some(end) = rest.find(';') else {
            return Err("unterminated reference".to_owned());
        };
        Ok((rest[..end].to_owned(), amp + 1 + end + 1))
    }

    fn char_reference_text(body: &str) -> Result<String, XmlError> {
        let mut clone = Self::new("");
        clone.expand_char_reference(body)
    }

    fn account_reference_cost(
        &self,
        text: &str,
        amp: usize,
        depth: usize,
        visiting: &mut Vec<String>,
        cache: &mut HashMap<String, usize>,
    ) -> Result<(usize, usize), XmlError> {
        let (body, next) = Self::reference_body(text, amp).map_err(|m| self.err(m))?;
        let reference_cost = match body.as_str() {
            "amp" | "lt" | "gt" | "apos" | "quot" => 1,
            _ if body.starts_with('#') => Self::char_reference_text(&body)?.len(),
            name => {
                if visiting.iter().any(|x| x == name) {
                    return Err(self.err(format!("recursive entity &{name};")));
                }
                if let Some(cached) = cache.get(name) {
                    *cached
                } else {
                    let replacement = self
                        .entities
                        .get(name)
                        .ok_or_else(|| self.err(format!("undefined entity &{name};")))?
                        .clone();
                    visiting.push(name.to_owned());
                    let nested =
                        self.expansion_cost_text_impl(&replacement, depth + 1, visiting, cache)?;
                    visiting.pop();
                    cache.insert(name.to_owned(), nested);
                    nested
                }
            }
        };
        Ok((reference_cost, next))
    }

    /// Computes the fully expanded byte cost of references in entity replacement text without
    /// allocating that expansion. Entity costs are memoized, so exponential entity graphs are
    /// rejected in polynomial time rather than after exponential recursive work or allocation.
    ///
    /// Uses an XML-aware lexical scan that respects comments, CDATA sections, processing
    /// instructions, and quoted attribute values inside start tags so markers inside PIs or
    /// quotes can never mask entity references from accounting or cycle detection.
    fn expansion_cost_text_impl(
        &self,
        text: &str,
        depth: usize,
        visiting: &mut Vec<String>,
        cache: &mut HashMap<String, usize>,
    ) -> Result<usize, XmlError> {
        if depth >= 32 {
            return Err(self.err("entity recursion limit exceeded"));
        }
        let mut cost = 0usize;
        let mut pos = 0usize;
        while pos < text.len() {
            let rest = &text[pos..];
            if let Some(end) = markup_span_end(text, pos, "<!--", "-->")
                .or_else(|| markup_span_end(text, pos, "<![CDATA[", "]]>"))
                .or_else(|| markup_span_end(text, pos, "<?", "?>"))
                .or_else(|| markup_span_end(text, pos, "</", ">"))
            {
                cost = cost.saturating_add(end - pos);
                pos = end;
            } else if rest.starts_with("<!") {
                let start = pos;
                pos += 2;
                let mut quote: Option<u8> = None;
                while pos < text.len() {
                    let b = text.as_bytes()[pos];
                    pos += 1;
                    match (quote, b) {
                        (None, b'\'' | b'"') => quote = Some(b),
                        (Some(q), c) if c == q => quote = None,
                        (None, b'>') => break,
                        _ => {}
                    }
                }
                cost = cost.saturating_add(pos - start);
            } else if rest.starts_with('<') {
                pos += 1;
                cost = cost.saturating_add(1);
                let mut quote: Option<u8> = None;
                while pos < text.len() {
                    let b = text.as_bytes()[pos];
                    match (quote, b) {
                        (None, b'\'' | b'"') => {
                            quote = Some(b);
                            pos += 1;
                            cost = cost.saturating_add(1);
                        }
                        (None, b'>') => {
                            pos += 1;
                            cost = cost.saturating_add(1);
                            break;
                        }
                        (Some(q), c) if c == q => {
                            quote = None;
                            pos += 1;
                            cost = cost.saturating_add(1);
                        }
                        (Some(_), b'&') => {
                            let (reference_cost, next) =
                                self.account_reference_cost(text, pos, depth, visiting, cache)?;
                            cost = cost.saturating_add(reference_cost);
                            pos = next;
                        }
                        _ => {
                            let ch_len = text[pos..].chars().next().map_or(1, char::len_utf8);
                            pos += ch_len;
                            cost = cost.saturating_add(ch_len);
                        }
                    }
                }
            } else if rest.starts_with('&') {
                let (reference_cost, next) =
                    self.account_reference_cost(text, pos, depth, visiting, cache)?;
                cost = cost.saturating_add(reference_cost);
                pos = next;
            } else {
                let next = rest.find(['<', '&']).map_or(text.len(), |off| pos + off);
                cost = cost.saturating_add(next - pos);
                pos = next;
            }
            if self.expansion_bytes.saturating_add(cost) > self.max_expansion_bytes {
                return Err(self.err("entity expansion limit exceeded"));
            }
        }
        Ok(cost)
    }

    fn account_entity_expansion(&mut self, name: &str) -> Result<(), XmlError> {
        if self.entity_expansion_accounting == EntityExpansionAccounting::Preaccounted {
            return Ok(());
        }
        let replacement = self
            .entities
            .get(name)
            .ok_or_else(|| self.err(format!("undefined entity &{name};")))?
            .clone();
        let mut visiting = self.active_entities.clone();
        visiting.push(name.to_owned());
        let cost = self.expansion_cost_text_impl(
            &replacement,
            self.entity_depth,
            &mut visiting,
            &mut HashMap::new(),
        )?;
        self.charge_expansion_bytes(cost)
    }

    fn namespace_wrapper_attributes(&self) -> String {
        let mut out = String::new();
        let Some(open) = self.open.last() else {
            return out;
        };
        for (prefix, uri) in &open.namespaces {
            let Some(uri) = uri else { continue };
            let escaped = uri.replace('&', "&amp;").replace('"', "&quot;");
            if prefix.is_empty() {
                out.push_str(" xmlns=\"");
                out.push_str(&escaped);
                out.push('"');
            } else {
                out.push_str(" xmlns:");
                out.push_str(prefix);
                out.push_str("=\"");
                out.push_str(&escaped);
                out.push('"');
            }
        }
        out
    }

    fn clone_entity_tree_node(
        &mut self,
        source: &XmlDocument,
        source_node: usize,
        destination_parent: usize,
        events: &mut Vec<XmlEvent>,
    ) -> Result<(), XmlError> {
        enum Work {
            Node(usize, usize),
            End(XmlName),
        }
        let mut work = vec![Work::Node(source_node, destination_parent)];
        while let Some(item) = work.pop() {
            match item {
                Work::End(name) => events.push(XmlEvent::EndElement { name }),
                Work::Node(source_node, destination_parent) => {
                    match source.node_kind(source_node) {
                        Some(XmlNodeKind::Element) => {
                            let element = source
                                .element(source_node)
                                .ok_or_else(|| self.err("entity node kind mismatch"))?
                                .clone();
                            let name = element.name.clone();
                            let attributes = element.attributes.clone();
                            let dest = self
                                .document
                                .add_node(destination_parent, OutputNode::Element(element));
                            events.push(XmlEvent::StartElement {
                                name: name.clone(),
                                attributes,
                            });
                            work.push(Work::End(name));
                            for &child in source.children(source_node).iter().rev() {
                                work.push(Work::Node(child, dest));
                            }
                        }
                        Some(XmlNodeKind::Text) => {
                            let text = source.text(source_node).unwrap_or("").to_owned();
                            self.document
                                .add_node(destination_parent, OutputNode::Text(text.clone()));
                            events.push(XmlEvent::Text(text));
                        }
                        Some(XmlNodeKind::Comment) => {
                            let data = source.comment(source_node).unwrap_or("").to_owned();
                            self.document
                                .add_node(destination_parent, OutputNode::Comment(data.clone()));
                            events.push(XmlEvent::Comment(data));
                        }
                        Some(XmlNodeKind::ProcessingInstruction) => {
                            let (target, data) =
                                source.processing_instruction(source_node).ok_or_else(|| {
                                    self.err("entity processing instruction mismatch")
                                })?;
                            let target = target.to_owned();
                            let data = data.to_owned();
                            self.document.add_node(
                                destination_parent,
                                OutputNode::Pi {
                                    target: target.clone(),
                                    data: data.clone(),
                                },
                            );
                            events.push(XmlEvent::ProcessingInstruction { target, data });
                        }
                        _ => {
                            return Err(
                                self.err("DOCTYPE is not valid in entity replacement content")
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Reparse general entity replacement text as XML content. This intentionally does not
    /// flatten `<` into character data: replacement markup becomes real elements in both the
    /// event stream and the owned tree.
    fn entity_content_events(&mut self, name: &str) -> Result<Vec<XmlEvent>, XmlError> {
        if self.active_entities.iter().any(|x| x == name) {
            return Err(self.err(format!("recursive entity &{name};")));
        }
        if self.entity_depth >= 32 {
            return Err(self.err("entity recursion limit exceeded"));
        }
        self.account_entity_expansion(name)?;
        let replacement = self
            .entities
            .get(name)
            .ok_or_else(|| self.err(format!("undefined entity &{name};")))?
            .clone();
        let wrapper = format!(
            "<ae-entity-wrapper{}>{}</ae-entity-wrapper>",
            self.namespace_wrapper_attributes(),
            replacement
        );
        self.entity_depth += 1;
        self.active_entities.push(name.to_owned());
        let mut nested = XmlParser::new(&wrapper);
        nested.entities.clone_from(&self.entities);
        nested
            .parameter_entities
            .clone_from(&self.parameter_entities);
        nested.active_entities.clone_from(&self.active_entities);
        nested.entity_depth = self.entity_depth;
        nested.expansion_bytes = self.expansion_bytes;
        nested.max_expansion_bytes = self.max_expansion_bytes;
        nested.entity_expansion_accounting = EntityExpansionAccounting::Preaccounted;
        let mut parse_result = Ok(());
        while parse_result.is_ok() {
            match nested.next_event() {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(error) => {
                    parse_result = Err(error);
                    break;
                }
            }
        }
        self.active_entities.pop();
        self.entity_depth = self.entity_depth.saturating_sub(1);
        let fragment = parse_result
            .map(|()| nested.document)
            .map_err(|mut error| {
                error.message = format!(
                    "entity &{name}; replacement is not well-formed content: {}",
                    error.message
                );
                error
            })?;
        let wrapper_root = fragment
            .root_element()
            .ok_or_else(|| self.err("entity wrapper lacks root"))?;
        let mut events = Vec::new();
        for &child in fragment.children(wrapper_root) {
            self.clone_entity_tree_node(&fragment, child, self.current_node, &mut events)?;
        }
        Ok(events)
    }

    fn emit_content_text(
        &mut self,
        text: String,
        events: &mut Vec<XmlEvent>,
    ) -> Result<(), XmlError> {
        if text.is_empty() {
            return Ok(());
        }
        if Self::invalid_text(&text) {
            return Err(self.err("invalid XML character"));
        }
        if self.open.is_empty() {
            return Err(self.err("text outside document element"));
        }
        self.document
            .add_node(self.current_node, OutputNode::Text(text.clone()));
        events.push(XmlEvent::Text(text));
        Ok(())
    }

    fn content_events(&mut self, raw: &str) -> Result<Vec<XmlEvent>, XmlError> {
        let mut events = Vec::new();
        let mut pending = String::new();
        let mut pos = 0usize;
        while let Some(off) = raw[pos..].find('&') {
            let amp = pos + off;
            pending.push_str(&raw[pos..amp]);
            let (body, next) = Self::reference_body(raw, amp).map_err(|m| self.err(m))?;
            match body.as_str() {
                "amp" => pending.push('&'),
                "lt" => pending.push('<'),
                "gt" => pending.push('>'),
                "apos" => pending.push('\''),
                "quot" => pending.push('"'),
                _ if body.starts_with('#') => {
                    let mut clone = Self::new("");
                    pending.push_str(&clone.expand_char_reference(&body)?);
                }
                name => {
                    let flushed = std::mem::take(&mut pending);
                    self.emit_content_text(flushed, &mut events)?;
                    events.extend(self.entity_content_events(name)?);
                }
            }
            pos = next;
        }
        pending.push_str(&raw[pos..]);
        self.emit_content_text(pending, &mut events)?;
        if events.is_empty() {
            // Preserve streaming progress for an entity whose replacement is empty without
            // inventing character data in the tree.
            events.push(XmlEvent::Text(String::new()));
        }
        Ok(events)
    }

    /// Spec: XML 1.0 §3.1 (WFC: No `<` in Attribute Values) and §4.6 (Predefined Entities).
    fn expand_attribute_entity(&mut self, name: &str, depth: usize) -> Result<String, XmlError> {
        if self.active_entities.iter().any(|x| x == name) {
            return Err(self.err(format!("recursive entity &{name};")));
        }
        if self.entity_depth + depth >= 32 {
            return Err(self.err("entity recursion limit exceeded"));
        }
        self.account_entity_expansion(name)?;
        let replacement = self
            .entities
            .get(name)
            .ok_or_else(|| self.err(format!("undefined entity &{name};")))?
            .clone();
        if replacement.contains('<') {
            return Err(self.err("entity introduces < into an attribute value"));
        }
        self.active_entities.push(name.to_owned());
        let expanded = self.expand_attribute_text(&replacement, depth + 1);
        self.active_entities.pop();
        expanded
    }

    fn expand_attribute_text(&mut self, raw: &str, depth: usize) -> Result<String, XmlError> {
        if depth >= 32 {
            return Err(self.err("entity recursion limit exceeded"));
        }
        let mut out = String::new();
        let mut pos = 0usize;
        while pos < raw.len() {
            if raw[pos..].starts_with('&') {
                let (body, next) = Self::reference_body(raw, pos).map_err(|m| self.err(m))?;
                match body.as_str() {
                    "amp" => out.push('&'),
                    "lt" => out.push('<'),
                    "gt" => out.push('>'),
                    "apos" => out.push('\''),
                    "quot" => out.push('"'),
                    _ if body.starts_with('#') => {
                        let mut clone = Self::new("");
                        out.push_str(&clone.expand_char_reference(&body)?);
                    }
                    name => out.push_str(&self.expand_attribute_entity(name, depth)?),
                }
                pos = next;
            } else {
                let c = raw[pos..]
                    .chars()
                    .next()
                    .ok_or_else(|| self.err("truncated attribute text"))?;
                if matches!(c, ' ' | '\t' | '\n' | '\r') {
                    out.push(' ');
                } else {
                    out.push(c);
                }
                pos += c.len_utf8();
            }
        }
        if Self::invalid_text(&out) {
            return Err(self.err("invalid XML character in attribute"));
        }
        Ok(out)
    }

    fn expand_char_reference(&mut self, body: &str) -> Result<String, XmlError> {
        // Spec: XML 1.0 §4.1 [66] CharRef ::= '&#' [0-9]+ ';' | '&#x' [0-9a-fA-F]+ ';'.
        // The prefix is lowercase `x` only and no sign character is part of the grammar.
        let value = if let Some(hex) = body.strip_prefix("#x") {
            if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(self.err("invalid character reference"));
            }
            u32::from_str_radix(hex, 16).ok()
        } else if let Some(decimal) = body.strip_prefix('#') {
            if decimal.is_empty() || !decimal.bytes().all(|b| b.is_ascii_digit()) {
                return Err(self.err("invalid character reference"));
            }
            decimal.parse::<u32>().ok()
        } else {
            None
        };
        let Some(value) = value.and_then(char::from_u32) else {
            return Err(self.err("invalid character reference"));
        };
        if !Self::valid_xml_char(value) {
            return Err(self.err("character reference is not a valid XML character"));
        }
        Ok(value.to_string())
    }

    fn invalid_text(text: &str) -> bool {
        text.chars().any(|c| !Self::valid_xml_char(c))
    }

    fn text(&mut self) -> Result<XmlEvent, XmlError> {
        let start = self.pos;
        while self.pos < self.input.len() && !self.starts("<") {
            self.pos += self.input[self.pos..]
                .chars()
                .next()
                .map_or(1, char::len_utf8);
        }
        let raw = self.input[start..self.pos].to_owned();
        if raw.contains("]]>") {
            return Err(XmlError {
                message: "]]> in character data".into(),
                position: start,
            });
        }
        if self.open.is_empty() {
            return Err(XmlError {
                message: "text outside document element".into(),
                position: start,
            });
        }
        let mut events = self.content_events(&raw)?;
        let first = events.remove(0);
        for event in events {
            self.events.push_back(event);
        }
        Ok(first)
    }

    fn scan_until(&mut self, end: &str, kind: &str) -> Result<String, XmlError> {
        let start = self.pos;
        let Some(i) = self.input[self.pos..].find(end) else {
            return Err(self.err(format!("unterminated {kind}")));
        };
        self.pos += i + end.len();
        Ok(self.input[start..start + i].to_owned())
    }
    fn comment(&mut self) -> Result<XmlEvent, XmlError> {
        self.pos += 4;
        let data = self.scan_until("-->", "comment")?;
        if data.contains("--") || data.ends_with('-') {
            return Err(self.err("-- in XML comment"));
        }
        if Self::invalid_text(&data) {
            return Err(self.err("invalid XML character in comment"));
        }
        self.document
            .add_node(self.current_node, OutputNode::Comment(data.clone()));
        Ok(XmlEvent::Comment(data))
    }
    fn cdata(&mut self) -> Result<XmlEvent, XmlError> {
        if self.open.is_empty() {
            return Err(self.err("CDATA outside document element"));
        }
        self.pos += 9;
        let data = self.scan_until("]]>", "CDATA section")?;
        if Self::invalid_text(&data) {
            return Err(self.err("invalid XML character in CDATA"));
        }
        self.document
            .add_node(self.current_node, OutputNode::Text(data.clone()));
        Ok(XmlEvent::Cdata(data))
    }
    /// Spec: XML 1.0 §2.6 [16] PI ::= '<?' PITarget (S (Char* - (Char* '?>' Char*)))? '?>'
    fn pi(&mut self) -> Result<XmlEvent, XmlError> {
        self.pos += 2;
        let target = self.take_name()?;
        if target.eq_ignore_ascii_case("xml") {
            return Err(self.err("reserved processing instruction target"));
        }
        let had_ws = self.skip_ws_counted();
        let data = if self.consume("?>") {
            String::new()
        } else {
            if !had_ws {
                return Err(self.err("missing whitespace after processing instruction target"));
            }
            self.scan_until("?>", "processing instruction")?
        };
        if Self::invalid_text(&data) {
            return Err(self.err("invalid XML character in processing instruction"));
        }
        self.document.add_node(
            self.current_node,
            OutputNode::Pi {
                target: target.clone(),
                data: data.clone(),
            },
        );
        Ok(XmlEvent::ProcessingInstruction { target, data })
    }
}

trait EmptyElementEnd {
    fn and_end(self, parser: &mut XmlParser<'_>, node: usize) -> XmlEvent;
}
impl EmptyElementEnd for XmlEvent {
    fn and_end(self, parser: &mut XmlParser<'_>, node: usize) -> XmlEvent {
        if let XmlEvent::StartElement { name, .. } = &self {
            parser
                .events
                .push_back(XmlEvent::EndElement { name: name.clone() });
        }
        let parent = parser.parent_node(node);
        parser.current_node = parent;
        self
    }
}
