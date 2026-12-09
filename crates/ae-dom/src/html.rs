//! `innerHTML`/`outerHTML` fragment parsing and serialization for the `SoA` DOM.
//!
//! Parsing delegates to [`ae_html::parse_fragment_with_options`], so namespace
//! selection, foster parenting, foreign content, and text coalescing match document
//! parsing. The resulting arena is imported node by node into the `SoA` columns.
//!
//! Serialization is implemented here because `ae-html`'s serializer walks its own
//! arena; this module walks the `SoA` columns with the same WHATWG HTML §13.3
//! algorithm.
//!
//! Spec: WHATWG HTML §13.2.6.4 (parsing HTML fragments), §13.3 (serializing HTML
//! fragments); WHATWG DOM §4.6 (`Element.innerHTML`, `Element.outerHTML`).
//!
//! # Template contents
//!
//! An HTML `<template>` element stores its parsed children in an inert
//! `DocumentFragment` (WHATWG HTML §4.12.3, template contents), exposed through
//! [`Document::template_contents`]. `set_inner_html`, `inner_html`, `outer_html`,
//! `textContent`, and cloning all follow that fragment, so template markup is never
//! silently dropped.
//!
//! # Unsupported input
//!
//! `ae-html` can tokenize `<?target data?>` processing instructions; the `SoA` DOM
//! has no processing-instruction node kind, so importing one is
//! [`DomError::NotSupported`] rather than a rewrite into a comment. Declarative
//! shadow roots are disabled while parsing a fragment: `ae-html`'s fragment
//! algorithm attaches a `shadowrootmode` template's contents to the synthetic
//! context element, which is not part of the returned fragment, so enabling it
//! would drop markup. Such templates parse as ordinary templates and keep their
//! contents.
//!
//! # Arbitrary namespaces
//!
//! An element created with [`ae_html::Namespace`] (`HTML`, `SVG`, `MathML`)
//! parses and serializes through the three foreign-content modes. An element created by
//! [`crate::Document::create_element_ns_uri`] with any other URI, or with the
//! null namespace, serializes with its qualified name and prefix (WHATWG
//! HTML §13.3), but a fragment parse still uses HTML tree construction because
//! `ae-html` has no arbitrary-namespace mode. Markup written into such an
//! element's `innerHTML` therefore does not round-trip a foreign prefix.

use ae_base::NodeSlot;
use ae_html::{
    Attribute, HtmlDocument, HtmlParserOptions, Namespace, NodeKind as ArenaNodeKind,
    parse_document, parse_fragment_with_options,
};

use crate::document::{Document, NodeKind};
use crate::error::DomError;

/// HTML void elements, which serialize without an end tag.
///
/// Spec: WHATWG HTML §13.3.
const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input",
    "keygen", "link", "meta", "param", "source", "track", "wbr",
];

/// HTML elements whose child text serializes without escaping.
///
/// Spec: WHATWG HTML §13.3. `noscript` is included because this data model has no
/// per-node scripting flag and the parser runs with scripting enabled.
const RAW_TEXT_ELEMENTS: &[&str] = &[
    "iframe",
    "noembed",
    "noframes",
    "noscript",
    "plaintext",
    "script",
    "style",
    "xmp",
];

/// Fragment parsing options used by `set_inner_html`.
///
/// Scripting is on (matching a document with scripting enabled) and declarative
/// shadow roots are off so their markup stays reachable in the returned fragment.
const FRAGMENT_OPTIONS: HtmlParserOptions = HtmlParserOptions {
    scripting_enabled: true,
    iframe_srcdoc: false,
    allow_declarative_shadow_roots: false,
};

/// Appends `data` to `out`, escaping the characters that would otherwise be markup.
///
/// Spec: WHATWG HTML §13.3.
fn escape_text(data: &str, out: &mut String) {
    for character in data.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(character),
        }
    }
}

fn escape_attribute(data: &str, out: &mut String) {
    for character in data.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(character),
        }
    }
}

fn qualified_attribute_name(
    source: &HtmlDocument,
    attribute: &Attribute,
) -> Result<String, DomError> {
    let local = source
        .resolve_atom(attribute.local_name)
        .ok_or(DomError::InvalidNode)?;
    match attribute.prefix {
        Some(prefix) => {
            let prefix = source.resolve_atom(prefix).ok_or(DomError::InvalidNode)?;
            Ok(format!("{prefix}:{local}"))
        }
        None => Ok(local.to_owned()),
    }
}

fn attach(
    document: &mut Document,
    parent: Option<NodeSlot>,
    node: NodeSlot,
    top_level: &mut Vec<NodeSlot>,
) -> Result<(), DomError> {
    if let Some(parent) = parent {
        document.append_child(parent, node)?;
    } else {
        top_level.push(node);
    }
    Ok(())
}

fn push_children(
    source: &HtmlDocument,
    parent: NodeSlot,
    destination: Option<NodeSlot>,
    pending: &mut Vec<(NodeSlot, Option<NodeSlot>)>,
) {
    for child in source.children(parent).into_iter().rev() {
        pending.push((child, destination));
    }
}

fn import_element_into(
    source: &HtmlDocument,
    element: &ae_html::ElementData,
    source_slot: NodeSlot,
    destination_parent: Option<NodeSlot>,
    document: &mut Document,
    pending: &mut Vec<(NodeSlot, Option<NodeSlot>)>,
    top_level: &mut Vec<NodeSlot>,
) -> Result<(), DomError> {
    let tag = source
        .resolve_atom(element.tag)
        .ok_or(DomError::InvalidNode)?;
    let created = document.create_element_ns(element.namespace, tag)?;
    for attribute in &element.attributes {
        let name = qualified_attribute_name(source, attribute)?;
        let prefix = match attribute.prefix {
            Some(prefix) => Some(source.resolve_atom(prefix).ok_or(DomError::InvalidNode)?),
            None => None,
        };
        let local = source
            .resolve_atom(attribute.local_name)
            .ok_or(DomError::InvalidNode)?;
        // Parser-adjusted foreign attributes (`xlink:*`, `xml:*`, `xmlns*`)
        // keep their namespace identity so `getAttributeNS` can find them.
        if attribute.namespace == ae_html::AttrNamespace::None {
            document.write_attribute_raw(created, &name, &attribute.value)?;
        } else {
            document.write_attribute_ns_raw(
                created,
                attribute.namespace.as_uri(),
                prefix,
                local,
                &attribute.value,
            )?;
        }
    }
    attach(document, destination_parent, created, top_level)?;
    if let Some(contents) = element.template_contents {
        let destination = document
            .template_contents(created)?
            .ok_or(DomError::InvalidNode)?;
        push_children(source, contents, Some(destination), pending);
    }
    push_children(source, source_slot, Some(created), pending);
    Ok(())
}

/// Imports every child of `root` as detached `SoA` nodes, in document order.
///
/// The returned slots are not attached to any parent; the caller decides where the
/// parsed children land. Iterative so hostile nesting cannot exhaust the stack.
///
/// `document_level` admits a `<!DOCTYPE>` child, which only a document parse can
/// produce; a fragment parse that yields one stays [`DomError::NotSupported`] so the
/// fragment importer never invents a doctype the caller did not ask for.
fn import_children(
    source: &HtmlDocument,
    root: NodeSlot,
    document: &mut Document,
    document_level: bool,
) -> Result<Vec<NodeSlot>, DomError> {
    let mut top_level = Vec::new();
    let mut pending: Vec<(NodeSlot, Option<NodeSlot>)> = source
        .children(root)
        .into_iter()
        .rev()
        .map(|child| (child, None))
        .collect();
    while let Some((source_slot, destination_parent)) = pending.pop() {
        let node = source.node(source_slot).ok_or(DomError::InvalidNode)?;
        match &node.kind {
            ArenaNodeKind::Element(element) => import_element_into(
                source,
                element,
                source_slot,
                destination_parent,
                document,
                &mut pending,
                &mut top_level,
            )?,
            ArenaNodeKind::Text(text) => {
                let created = document.create_text(text)?;
                attach(document, destination_parent, created, &mut top_level)?;
            }
            ArenaNodeKind::Comment(data) => {
                let created = document.create_comment(data)?;
                attach(document, destination_parent, created, &mut top_level)?;
            }
            ArenaNodeKind::Document | ArenaNodeKind::DocumentFragment => {
                push_children(source, source_slot, destination_parent, &mut pending);
            }
            ArenaNodeKind::Doctype(data) if document_level && destination_parent.is_none() => {
                let created = document.create_document_type(
                    data.name.as_deref().unwrap_or(""),
                    data.public_id.as_deref().unwrap_or(""),
                    data.system_id.as_deref().unwrap_or(""),
                )?;
                attach(document, destination_parent, created, &mut top_level)?;
            }
            ArenaNodeKind::Doctype(_) | ArenaNodeKind::ProcessingInstruction { .. } => {
                return Err(DomError::NotSupported);
            }
        }
    }
    Ok(top_level)
}

/// One pending serialization step.
enum SerializeStep {
    /// Serialize a node and, for elements, its children.
    Node(NodeSlot),
    /// Emit an end tag for an element that was already opened.
    EndTag(String),
}

impl Document {
    /// Replaces the document's children with the parse of a complete `text/html`
    /// document.
    ///
    /// The input is parsed by `ae-html`'s document algorithm, so the `<html>`,
    /// `<head>`, and `<body>` elements and their attributes, `<title>`, comments,
    /// text, and the `<!DOCTYPE>` are all real nodes. Parsing is side-effect free:
    /// no script runs, no subresource is fetched, and no custom element upgrade is
    /// performed beyond the definition work `create_element_ns` already does.
    /// Existing children are removed only after the parse succeeds, so markup that
    /// cannot be imported leaves the old tree in place.
    ///
    /// Spec: WHATWG HTML §13.2.6 (tree construction), WHATWG DOM §4.6
    /// (`Document` children).
    ///
    /// # Errors
    /// Returns [`DomError::Capacity`] when the parse or the import exhausts table
    /// capacity, [`DomError::NotSupported`] for a node kind the `SoA` DOM cannot
    /// represent (a processing instruction), or a hierarchy error if the parser
    /// output cannot be attached to the document.
    pub fn set_document_html(&mut self, html: &str) -> Result<(), DomError> {
        let parsed = parse_document(html).map_err(|_| DomError::Capacity)?;
        let imported = import_children(&parsed.document, parsed.document.root(), self, true)?;
        while let Some(child) = self.first_child(self.root())? {
            self.remove_child(self.root(), child)?;
        }
        for node in imported {
            self.append_child(self.root(), node)?;
        }
        Ok(())
    }

    /// Replaces `element`'s children with the parsed `html` fragment.
    ///
    /// The fragment is parsed in `element`'s namespace and tag context, so
    /// `<table>` foster parenting, `<select>` filtering, and SVG/MathML foreign
    /// content behave as in a document. Existing children are removed through the
    /// normal remove machinery, so mutation records, live ranges, and the document
    /// selection are updated. Parsing happens before any mutation: markup that
    /// cannot be imported leaves the old children in place.
    ///
    /// A `<template>` receiver uses its template contents, not its light children.
    ///
    /// Spec: WHATWG DOM §4.6, `Element.innerHTML` setter; WHATWG HTML §13.2.6.4
    /// (fragment parsing) and §13.2.6.1 (replace all).
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `element` is not an element,
    /// [`DomError::InvalidNode`] for a stale slot, [`DomError::NotSupported`] for
    /// processing-instruction input, or a capacity error.
    pub fn set_inner_html(&mut self, element: NodeSlot, html: &str) -> Result<(), DomError> {
        let index = self.require_element(element)?;
        // Fragment context. `ae-html` models the HTML, SVG, and MathML
        // namespaces; an element in the null or an arbitrary namespace parses
        // its markup with HTML rules here, so a foreign prefix in the input is
        // not reconstructed as an arbitrary-namespace element.
        let namespace = self.columns.namespace[index].unwrap_or(Namespace::Html);
        let context_tag = self.columns.local_name[index]
            .clone()
            .ok_or(DomError::InvalidNode)?;
        let parsed = parse_fragment_with_options(namespace, &context_tag, html, FRAGMENT_OPTIONS)
            .map_err(|_| DomError::Capacity)?;
        let imported = import_children(&parsed.document, parsed.document.root(), self, false)?;
        let target = self
            .columns
            .template
            .get(index)
            .copied()
            .flatten()
            .unwrap_or(element);
        while let Some(child) = self.first_child(target)? {
            self.remove_child(target, child)?;
        }
        for node in imported {
            self.append_child(target, node)?;
        }
        Ok(())
    }

    /// Serializes `element`'s children as HTML.
    ///
    /// Text escapes `&`, U+00A0 (as `&nbsp;`), `<`, and `>`. Attribute values escape
    /// `&`, U+00A0, and `"`. Comments serialize as `<!--data-->`. HTML void elements
    /// have no end tag; `script` and `style` text is emitted without escaping.
    /// A `<template>` receiver serializes its template contents.
    ///
    /// Spec: WHATWG HTML §13.3 (serializing HTML fragments), WHATWG DOM §4.6,
    /// `Element.innerHTML` getter.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `element` is not an element,
    /// [`DomError::InvalidNode`] for a stale slot, or [`DomError::Capacity`].
    pub fn inner_html(&self, element: NodeSlot) -> Result<String, DomError> {
        let index = self.require_element(element)?;
        let parent = self
            .columns
            .template
            .get(index)
            .copied()
            .flatten()
            .unwrap_or(element);
        let mut out = String::new();
        self.serialize_into(&self.children(parent), &mut out)?;
        Ok(out)
    }

    /// Serializes `node` as HTML.
    ///
    /// Elements include their own start and end tags. A document, document fragment,
    /// or shadow root serializes its children (WHATWG HTML §13.3); other node kinds
    /// have no `outerHTML` form, matching the DOM where the attribute exists only on
    /// `Element`, and return [`DomError::TypeMismatch`].
    ///
    /// Spec: WHATWG DOM §4.6, `Element.outerHTML` getter; WHATWG HTML §13.3.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] for a text, comment, or doctype node,
    /// [`DomError::InvalidNode`] for a stale slot, or [`DomError::Capacity`].
    pub fn outer_html(&self, node: NodeSlot) -> Result<String, DomError> {
        let index = self.must(node)?;
        let mut out = String::new();
        match self.columns.kind[index] {
            NodeKind::Element => self.serialize_into(&[node], &mut out)?,
            NodeKind::Document | NodeKind::DocumentFragment | NodeKind::ShadowRoot => {
                self.serialize_into(&self.children(node), &mut out)?;
            }
            NodeKind::Text | NodeKind::Comment | NodeKind::DocumentType | NodeKind::Vacant => {
                return Err(DomError::TypeMismatch);
            }
        }
        Ok(out)
    }

    /// Appends the serialization of `roots` and their subtrees to `out`.
    fn serialize_into(&self, roots: &[NodeSlot], out: &mut String) -> Result<(), DomError> {
        let mut steps: Vec<SerializeStep> = roots
            .iter()
            .rev()
            .map(|slot| SerializeStep::Node(*slot))
            .collect();
        while let Some(step) = steps.pop() {
            match step {
                SerializeStep::EndTag(tag) => {
                    out.push_str("</");
                    out.push_str(&tag);
                    out.push('>');
                }
                SerializeStep::Node(slot) => {
                    self.serialize_node(slot, out, &mut steps)?;
                }
            }
        }
        Ok(())
    }

    fn serialize_node(
        &self,
        slot: NodeSlot,
        out: &mut String,
        steps: &mut Vec<SerializeStep>,
    ) -> Result<(), DomError> {
        let index = self.must(slot)?;
        match self.columns.kind[index] {
            NodeKind::Document | NodeKind::DocumentFragment | NodeKind::ShadowRoot => {
                push_serialize_children(self.children(slot), steps);
            }
            NodeKind::DocumentType => {
                self.serialize_doctype(index, out)?;
            }
            NodeKind::Text => {
                let data = self.columns.text[index]
                    .as_deref()
                    .ok_or(DomError::InvalidNode)?;
                if self.raw_text_parent(index)? {
                    out.push_str(data);
                } else {
                    escape_text(data, out);
                }
            }
            NodeKind::Comment => {
                let data = self.columns.comment[index]
                    .as_deref()
                    .ok_or(DomError::InvalidNode)?;
                out.push_str("<!--");
                out.push_str(data);
                out.push_str("-->");
            }
            NodeKind::Element => self.serialize_element(slot, index, out, steps)?,
            NodeKind::Vacant => return Err(DomError::InvalidNode),
        }
        Ok(())
    }

    fn serialize_element(
        &self,
        slot: NodeSlot,
        index: usize,
        out: &mut String,
        steps: &mut Vec<SerializeStep>,
    ) -> Result<(), DomError> {
        // Spec: WHATWG HTML §13.3. An element in the HTML, SVG, or MathML
        // namespace serializes with its local name; every other namespace (the
        // null namespace and arbitrary URIs) serializes with its qualified name,
        // so a `createElementNS('urn:x', 'p:div')` element keeps its prefix.
        let tag = if matches!(
            self.columns.namespace[index],
            Some(Namespace::Html | Namespace::Svg | Namespace::MathMl)
        ) {
            self.columns.local_name[index]
                .clone()
                .ok_or(DomError::InvalidNode)?
        } else {
            self.element_qualified_name_inner(index)?
        };
        out.push('<');
        out.push_str(&tag);
        for (name, value) in self.attribute_pairs(slot)? {
            out.push(' ');
            out.push_str(&name);
            out.push_str("=\"");
            escape_attribute(&value, out);
            out.push('"');
        }
        out.push('>');
        if self.is_void(index) {
            return Ok(());
        }
        steps.push(SerializeStep::EndTag(tag));
        let children = self.columns.template.get(index).copied().flatten();
        push_serialize_children(self.children(children.unwrap_or(slot)), steps);
        Ok(())
    }

    fn serialize_doctype(&self, index: usize, out: &mut String) -> Result<(), DomError> {
        let doctype = self.columns.doctype[index]
            .as_ref()
            .ok_or(DomError::InvalidNode)?;
        out.push_str("<!DOCTYPE ");
        out.push_str(&doctype.name);
        if !doctype.public_id.is_empty() {
            out.push_str(" PUBLIC \"");
            out.push_str(&doctype.public_id);
            out.push('"');
        }
        if !doctype.system_id.is_empty() {
            if doctype.public_id.is_empty() {
                out.push_str(" SYSTEM");
            }
            out.push_str(" \"");
            out.push_str(&doctype.system_id);
            out.push('"');
        }
        out.push('>');
        Ok(())
    }

    fn is_void(&self, index: usize) -> bool {
        if self.columns.namespace[index] != Some(Namespace::Html) {
            return false;
        }
        self.columns.local_name[index]
            .as_deref()
            .is_some_and(|name| VOID_ELEMENTS.contains(&name))
    }

    fn raw_text_parent(&self, index: usize) -> Result<bool, DomError> {
        let Some(parent) = self.columns.parent[index] else {
            return Ok(false);
        };
        let parent_index = self.must(parent)?;
        if self.columns.namespace[parent_index] != Some(Namespace::Html) {
            return Ok(false);
        }
        Ok(self.columns.local_name[parent_index]
            .as_deref()
            .is_some_and(|name| RAW_TEXT_ELEMENTS.contains(&name)))
    }
}

fn push_serialize_children(children: Vec<NodeSlot>, steps: &mut Vec<SerializeStep>) {
    for child in children.into_iter().rev() {
        steps.push(SerializeStep::Node(child));
    }
}
