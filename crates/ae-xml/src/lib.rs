#![forbid(unsafe_code)]

//! Streaming namespace-aware XML 1.0 and XHTML parsing for Aux Engine.
//!
//! Spec: XML 1.0 Fifth Edition, Namespaces in XML 1.0, and XHTML 1.0.

use std::collections::HashMap;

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
}

impl XmlDocument {
    fn new() -> Self {
        Self {
            nodes: vec![OutputNode::Document],
            children: vec![Vec::new()],
            parent: vec![None],
            root_element: None,
        }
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
            None => None,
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

/// Pull XML parser over a UTF-8 string input.
#[derive(Debug)]
pub struct XmlParser<'a> {
    input: &'a str,
    pos: usize,
    events: std::collections::VecDeque<XmlEvent>,
    open: Vec<OpenElement>,
    entities: HashMap<String, String>,
    expansion_bytes: usize,
    entity_depth: usize,
    max_expansion_bytes: usize,
    document: XmlDocument,
    current_node: usize,
    started: bool,
    ended: bool,
    root_seen: bool,
}

impl<'a> XmlParser<'a> {
    /// Creates a parser. The default entity expansion bound is 4 MiB.
    #[must_use]
    pub fn new(input: &'a str) -> Self {
        Self {
            input: input.strip_prefix('\u{feff}').unwrap_or(input),
            pos: 0,
            events: std::collections::VecDeque::default(),
            open: Vec::new(),
            entities: HashMap::new(),
            expansion_bytes: 0,
            entity_depth: 0,
            max_expansion_bytes: 4 * 1024 * 1024,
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
        self.skip_misc()?;
        if self.pos >= self.input.len() {
            if let Some(open) = self.open.last() {
                return Err(self.err(format!("unclosed element <{}>", open.qname)));
            }
            self.ended = true;
            return Ok(Some(XmlEvent::EndDocument));
        }
        if self.open.is_empty() && self.root_seen {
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
    }
    fn skip_misc(&mut self) -> Result<(), XmlError> {
        loop {
            self.skip_ws();
            if self.starts("<!--") {
                self.comment()?;
                continue;
            }
            if self.starts("<?") {
                self.pi()?;
                continue;
            }
            return Ok(());
        }
    }
    fn name_start(c: char) -> bool {
        c == '_' || c == ':' || c.is_ascii_alphabetic() || c > '\u{7f}'
    }
    fn name_char(c: char) -> bool {
        Self::name_start(c) || c.is_ascii_digit() || matches!(c, '-' | '.' | '\u{b7}')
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

    fn xml_decl(&mut self) -> Result<(), XmlError> {
        if self.pos == 0 && self.starts("<?xml") {
            let end = self.input[self.pos..]
                .find("?>")
                .ok_or_else(|| self.err("unterminated XML declaration"))?;
            let body = &self.input[self.pos + 5..self.pos + end];
            if !body.starts_with([' ', '\t', '\r', '\n']) {
                return Err(self.err("invalid XML declaration"));
            }
            let trimmed = body.trim_start();
            if !(trimmed.starts_with("version=\"1.0\"") || trimmed.starts_with("version='1.0'")) {
                return Err(self.err("XML declaration must specify version 1.0"));
            }
            self.pos += end + 2;
        }
        Ok(())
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
                    self.comment()?;
                } else if self.starts("<?") {
                    self.pi()?;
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

    fn entity_decl(&mut self) -> Result<(), XmlError> {
        self.pos += 8;
        self.skip_ws();
        if self.consume("%") {
            self.skip_ws();
        }
        let name = self.take_name()?;
        self.skip_ws();
        if self.input[self.pos..].starts_with(['\'', '"']) {
            let value = self.literal()?;
            self.entities.entry(name).or_insert(value);
        } else {
            while self.pos < self.input.len() && !self.consume(">") {
                self.pos += self.input[self.pos..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
            }
            return Ok(());
        }
        self.skip_ws();
        if !self.consume(">") {
            return Err(self.err("unterminated entity declaration"));
        }
        Ok(())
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
            self.skip_ws();
            if self.consume("/>") {
                return self.finish_start(qname, raw_attrs, true, local_ns);
            }
            if self.consume(">") {
                return self.finish_start(qname, raw_attrs, false, local_ns);
            }
            if self.pos >= self.input.len() {
                return Err(self.err("unterminated start tag"));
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
            let value = Self::normalize_newlines(&self.expand_text(&raw, false)?)
                .replace(['\t', '\n'], " ");
            if Self::invalid_text(&value) {
                return Err(self.err("invalid XML character in attribute"));
            }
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
            if aname == "xmlns" {
                let ns = if value.is_empty() {
                    None
                } else {
                    Some(value.clone())
                };
                local_ns.insert(String::new(), ns.clone());
                namespace_declarations.push((None, ns));
            } else if let Some(prefix) = aname.strip_prefix("xmlns:") {
                let ns = if value.is_empty() {
                    None
                } else {
                    Some(value.clone())
                };
                local_ns.insert(prefix.to_owned(), ns.clone());
                namespace_declarations.push((Some(prefix.to_owned()), ns));
            }
        }
        let (eprefix, elocal) = Self::split_qname(&qname).map_err(|m| self.err(m))?;
        let ens = match &eprefix {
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
                Some(p) if p == "xml" => Some("http://www.w3.org/XML/1998/namespace".to_owned()),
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

    fn normalize_newlines(text: &str) -> String {
        text.replace("\r\n", "\n").replace('\r', "\n")
    }

    fn expand_char_reference(&mut self, body: &str) -> Result<String, XmlError> {
        let value = if let Some(hex) = body.strip_prefix("#x").or_else(|| body.strip_prefix("#X")) {
            u32::from_str_radix(hex, 16).ok()
        } else {
            body.strip_prefix('#').and_then(|x| x.parse::<u32>().ok())
        };
        let Some(value) = value.and_then(char::from_u32) else {
            return Err(self.err("invalid character reference"));
        };
        if !Self::valid_xml_char(value) {
            return Err(self.err("character reference is not a valid XML character"));
        }
        Ok(value.to_string())
    }

    fn expand_text(&mut self, text: &str, in_entity: bool) -> Result<String, XmlError> {
        let mut out = String::new();
        let mut rest = text;
        while let Some(i) = rest.find('&') {
            out.push_str(&rest[..i]);
            rest = &rest[i + 1..];
            let end = rest
                .find(';')
                .ok_or_else(|| self.err("unterminated reference"))?;
            let body = &rest[..end];
            rest = &rest[end + 1..];
            let expanded = match body {
                "amp" => "&".to_owned(),
                "lt" => "<".to_owned(),
                "gt" => ">".to_owned(),
                "apos" => "'".to_owned(),
                "quot" => "\"".to_owned(),
                _ if body.starts_with('#') => self.expand_char_reference(body)?,
                _ => {
                    let Some(v) = self.entities.get(body).cloned() else {
                        return Err(self.err(format!("undefined entity &{body};")));
                    };
                    let _ = in_entity;
                    if self.entity_depth >= 32 {
                        return Err(self.err("entity recursion limit exceeded"));
                    }
                    self.entity_depth += 1;
                    let expanded = self.expand_text(&v, true);
                    self.entity_depth = self.entity_depth.saturating_sub(1);
                    let expanded = expanded?;
                    self.expansion_bytes += expanded.len();
                    if self.expansion_bytes > self.max_expansion_bytes {
                        return Err(self.err("entity expansion limit exceeded"));
                    }
                    expanded
                }
            };
            out.push_str(&expanded);
        }
        out.push_str(rest);
        Ok(out)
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
        let raw = &self.input[start..self.pos];
        if raw.contains("]]>") {
            return Err(XmlError {
                message: "]]> in character data".into(),
                position: start,
            });
        }
        let text = Self::normalize_newlines(&self.expand_text(raw, false)?);
        if Self::invalid_text(&text) {
            return Err(XmlError {
                message: "invalid XML character".into(),
                position: start,
            });
        }
        if self.open.is_empty() && !text.chars().all(|c| matches!(c, ' ' | '\t' | '\r' | '\n')) {
            return Err(XmlError {
                message: "text outside document element".into(),
                position: start,
            });
        }
        if self.open.is_empty() {
            return Ok(XmlEvent::Text(text));
        }
        self.document
            .add_node(self.current_node, OutputNode::Text(text.clone()));
        Ok(XmlEvent::Text(text))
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
        let data = Self::normalize_newlines(&data);
        if data.contains("--") || data.ends_with('-') {
            return Err(self.err("-- in XML comment"));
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
        let data = Self::normalize_newlines(&self.scan_until("]]>", "CDATA section")?);
        if Self::invalid_text(&data) {
            return Err(self.err("invalid XML character in CDATA"));
        }
        self.document
            .add_node(self.current_node, OutputNode::Text(data.clone()));
        Ok(XmlEvent::Cdata(data))
    }
    fn pi(&mut self) -> Result<XmlEvent, XmlError> {
        self.pos += 2;
        let target = self.take_name()?;
        if target.eq_ignore_ascii_case("xml") {
            return Err(self.err("reserved processing instruction target"));
        }
        self.skip_ws();
        let data = self.scan_until("?>", "processing instruction")?;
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
