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
//! A fragment parsed for an element in the null namespace or in a namespace this
//! crate does not model (`create_element_ns_uri` with any URI other than the
//! canonical HTML, SVG, and `MathML` URIs) runs HTML tree construction with that
//! element as the context: foreign content keeps the context namespace, no SVG or
//! `MathML` name adjustments apply, and integration points do not exist. HTML start
//! tags in that content still produce HTML elements, and an `<svg>` or `<math>`
//! subtree inside an HTML element is real SVG or `MathML` (WHATWG HTML §13.4,
//! §13.2.6.5). The parser records a token's tag name as the element local name
//! verbatim, so the import keeps `p:child` as one local name rather than splitting
//! a prefix, matching `Element.innerHTML` in a browser.

use ae_base::NodeSlot;
use ae_html::{
    Attribute, FragmentContext, FragmentNamespace, HtmlDocument, HtmlParserOptions, Namespace,
    NodeKind as ArenaNodeKind, parse_document, parse_fragment_context_with_options,
};

use crate::document::{Document, NodeKind};
use crate::error::DomError;
use crate::forms::LiveFormState;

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

/// Spec: W3C DOM Parsing & Serialization §2.2 (XML text node escaping).
fn escape_xml_text(data: &str, out: &mut String) {
    for character in data.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(character),
        }
    }
}

/// Spec: W3C DOM Parsing & Serialization §2.2 (XML attribute value escaping).
fn escape_xml_attribute(data: &str, out: &mut String) {
    for character in data.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#9;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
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
    // Spec: WHATWG HTML §13.4. An element the parser created inside an
    // arbitrary-namespace fragment context keeps that exact namespace; its local
    // name is the token's tag name verbatim (no qualified-name split).
    let created = match element.namespace_uri {
        Some(atom) => {
            let uri = source.resolve_atom(atom).ok_or(DomError::InvalidNode)?;
            document.import_element_ns_uri(uri, tag)?
        }
        None => document.create_element_ns(element.namespace, tag)?,
    };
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
    // WHATWG HTML §13.2.6.4.4. The parser stores declarative shadow children
    // on a separate fragment, never among the host's ordinary children.
    if let Some(shadow) = element.shadow_root {
        let root = document.attach_shadow(
            created,
            crate::ShadowOptions {
                mode: shadow.mode,
                delegates_focus: shadow.delegates_focus,
                slot_assignment: shadow.slot_assignment,
                clonable: shadow.clonable,
                serializable: shadow.serializable,
            },
        )?;
        push_children(source, shadow.root, Some(root), pending);
    }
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
        self.quirks_mode = parsed.document.quirks_mode();
        Ok(())
    }

    /// Replaces `element`'s children with the parsed `html` fragment.
    ///
    /// The fragment is parsed in `element`'s namespace, tag, and attribute context,
    /// so `<table>` foster parenting, `<select>` filtering, SVG/MathML foreign
    /// content, and an arbitrary-namespace or null-namespace receiver behave as in a
    /// browser. Existing children are removed through the normal remove machinery, so
    /// mutation records, live ranges, and the document selection are updated. Parsing
    /// happens before any mutation: markup that cannot be imported leaves the old
    /// children in place.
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
        // Fragment context. The parser switches on the receiver's namespace, keeps
        // an arbitrary or null namespace on the elements it creates there, and reads
        // the receiver's attributes for integration-point decisions (an
        // `annotation-xml` with `encoding="text/html"`, for example).
        let namespace = match self.columns.namespace[index] {
            Some(Namespace::Html) => FragmentNamespace::Html,
            Some(Namespace::Svg) => FragmentNamespace::Svg,
            Some(Namespace::MathMl) => FragmentNamespace::MathMl,
            None => FragmentNamespace::Other(self.columns.namespace_uri[index].as_deref()),
        };
        let context_tag = self.columns.local_name[index]
            .clone()
            .ok_or(DomError::InvalidNode)?;
        let context_attributes = self.attribute_pairs(element)?;
        let attribute_refs: Vec<(&str, &str)> = context_attributes
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let context = FragmentContext {
            namespace,
            tag: &context_tag,
            attributes: &attribute_refs,
        };
        let parsed = parse_fragment_context_with_options(context, html, FRAGMENT_OPTIONS)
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

    /// Replaces `target_node`'s (`Element` or `ShadowRoot`) children with the
    /// parsed `html` fragment while allowing declarative shadow roots.
    ///
    /// Spec: WHATWG HTML §13.2.6.4 (`Element.setHTMLUnsafe` / `ShadowRoot.setHTMLUnsafe`).
    ///
    /// # Errors
    /// Returns [`DomError`] if `target_node` is not an `Element` or `ShadowRoot`, or if
    /// arena capacity is exceeded while importing parsed nodes.
    pub fn set_html_unsafe(&mut self, target_node: NodeSlot, html: &str) -> Result<(), DomError> {
        let index = self.must(target_node)?;
        let context_element = match self.columns.kind[index] {
            NodeKind::Element => target_node,
            NodeKind::ShadowRoot => self.columns.host[index].ok_or(DomError::InvalidNode)?,
            _ => return Err(DomError::TypeMismatch),
        };
        let ctx_index = self.require_element(context_element)?;
        let namespace = match self.columns.namespace[ctx_index] {
            Some(Namespace::Html) => FragmentNamespace::Html,
            Some(Namespace::Svg) => FragmentNamespace::Svg,
            Some(Namespace::MathMl) => FragmentNamespace::MathMl,
            None => FragmentNamespace::Other(self.columns.namespace_uri[ctx_index].as_deref()),
        };
        let context_tag = self.columns.local_name[ctx_index]
            .clone()
            .ok_or(DomError::InvalidNode)?;
        let context_attributes = self.attribute_pairs(context_element)?;
        let attribute_refs: Vec<(&str, &str)> = context_attributes
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let context = FragmentContext {
            namespace,
            tag: &context_tag,
            attributes: &attribute_refs,
        };
        let unsafe_options = HtmlParserOptions {
            scripting_enabled: true,
            iframe_srcdoc: false,
            allow_declarative_shadow_roots: true,
        };
        let parsed = parse_fragment_context_with_options(context, html, unsafe_options)
            .map_err(|_| DomError::Capacity)?;
        let imported = import_children(&parsed.document, parsed.document.root(), self, false)?;
        let target = if self.columns.kind[index] == NodeKind::Element {
            self.columns
                .template
                .get(index)
                .copied()
                .flatten()
                .unwrap_or(target_node)
        } else {
            target_node
        };
        while let Some(child) = self.first_child(target)? {
            self.remove_child(target, child)?;
        }
        for node in imported {
            self.append_child(target, node)?;
        }
        Ok(())
    }

    /// Parses `html` relative to `context_node` and returns a new
    /// `DocumentFragment` containing the parsed nodes.
    ///
    /// Spec: DOM Parsing & Serialization §6 / WHATWG HTML §13.5
    /// (`Range.prototype.createContextualFragment(string)`).
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] if `context_node` is stale, or
    /// [`DomError::Capacity`] if the arena cannot hold the parsed nodes.
    pub fn create_contextual_fragment(
        &mut self,
        context_node: Option<NodeSlot>,
        is_html_document: bool,
        html: &str,
    ) -> Result<NodeSlot, DomError> {
        let mut element: Option<NodeSlot> = None;
        if let Some(node) = context_node {
            let index = self.must(node)?;
            element = match self.columns.kind[index] {
                NodeKind::Element => Some(node),
                NodeKind::Text | NodeKind::Comment | NodeKind::ProcessingInstruction => {
                    self.parent(node)?.filter(|&parent| {
                        self.must(parent)
                            .is_ok_and(|pi| self.columns.kind[pi] == NodeKind::Element)
                    })
                }
                NodeKind::Document
                | NodeKind::DocumentFragment
                | NodeKind::ShadowRoot
                | NodeKind::DocumentType
                | NodeKind::Vacant => None,
            };
        }
        // DOM Parsing §6 step 3: if element is null, or an HTML `html` element
        // in an HTML document, parse with an HTML `body` context element.
        let use_body_context = match element {
            None => true,
            Some(el) => {
                let idx = self.require_element(el)?;
                is_html_document
                    && self.columns.namespace[idx] == Some(Namespace::Html)
                    && self.columns.local_name[idx].as_deref() == Some("html")
            }
        };
        let parsed = if use_body_context {
            let context = FragmentContext {
                namespace: FragmentNamespace::Html,
                tag: "body",
                attributes: &[],
            };
            parse_fragment_context_with_options(context, html, FRAGMENT_OPTIONS)
                .map_err(|_| DomError::Capacity)?
        } else {
            let el = element.ok_or(DomError::InvalidNode)?;
            let idx = self.require_element(el)?;
            let namespace = match self.columns.namespace[idx] {
                Some(Namespace::Html) => FragmentNamespace::Html,
                Some(Namespace::Svg) => FragmentNamespace::Svg,
                Some(Namespace::MathMl) => FragmentNamespace::MathMl,
                None => FragmentNamespace::Other(self.columns.namespace_uri[idx].as_deref()),
            };
            let context_tag = self.columns.local_name[idx]
                .clone()
                .ok_or(DomError::InvalidNode)?;
            let context_attributes = self.attribute_pairs(el)?;
            let attribute_refs: Vec<(&str, &str)> = context_attributes
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str()))
                .collect();
            let context = FragmentContext {
                namespace,
                tag: &context_tag,
                attributes: &attribute_refs,
            };
            parse_fragment_context_with_options(context, html, FRAGMENT_OPTIONS)
                .map_err(|_| DomError::Capacity)?
        };
        let fragment = self.create_document_fragment()?;
        let imported = import_children(&parsed.document, parsed.document.root(), self, false)?;
        for node in imported {
            self.append_child(fragment, node)?;
        }
        Ok(fragment)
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
        self.serialize_into(&self.children(parent), &mut out, None)?;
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
            NodeKind::Element => self.serialize_into(&[node], &mut out, None)?,
            NodeKind::Document | NodeKind::DocumentFragment | NodeKind::ShadowRoot => {
                self.serialize_into(&self.children(node), &mut out, None)?;
            }
            NodeKind::Text
            | NodeKind::ProcessingInstruction
            | NodeKind::Comment
            | NodeKind::DocumentType
            | NodeKind::Vacant => {
                return Err(DomError::TypeMismatch);
            }
        }
        Ok(out)
    }

    /// Serializes the whole document, doctype included, with the live state of
    /// its form controls, so that parsing the result restores the page a user
    /// left. Page script cannot observe or influence this.
    ///
    /// Spec: WHATWG HTML §13.3 for the markup and §7.4.6.1 for persisted user
    /// state.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a corrupt tree or
    /// [`DomError::Capacity`].
    pub fn session_html(&self) -> Result<String, DomError> {
        let mut out = String::new();
        let mut forms = LiveFormState::default();
        self.serialize_into(&self.children(self.root()), &mut out, Some(&mut forms))?;
        Ok(out)
    }

    /// Serializes `node` using the XML serialization algorithm.
    ///
    /// Spec: W3C DOM Parsing & Serialization §2.2 / §4 (`XMLSerializer.serializeToString`).
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot.
    pub fn serialize_xml(&self, node: NodeSlot) -> Result<String, DomError> {
        let mut out = String::new();
        self.serialize_xml_node(node, None, &mut out)?;
        Ok(out)
    }

    #[allow(clippy::too_many_lines)]
    fn serialize_xml_node(
        &self,
        slot: NodeSlot,
        inherited_ns: Option<&str>,
        out: &mut String,
    ) -> Result<(), DomError> {
        let index = self.must(slot)?;
        match self.columns.kind[index] {
            NodeKind::Document | NodeKind::DocumentFragment | NodeKind::ShadowRoot => {
                for child in self.children(slot) {
                    self.serialize_xml_node(child, inherited_ns, out)?;
                }
            }
            NodeKind::DocumentType => {
                self.serialize_doctype(index, out)?;
            }
            NodeKind::Text if self.columns.cdata[index] => {
                // Spec: W3C DOM Parsing & Serialization §3.2 — a CDATA section
                // serializes verbatim between the section markers; the parser
                // never lets `]]>` inside the data.
                let data = self.columns.text[index]
                    .as_deref()
                    .ok_or(DomError::InvalidNode)?;
                out.push_str("<![CDATA[");
                out.push_str(data);
                out.push_str("]]>");
            }
            NodeKind::Text => {
                let data = self.columns.text[index]
                    .as_deref()
                    .ok_or(DomError::InvalidNode)?;
                escape_xml_text(data, out);
            }
            NodeKind::ProcessingInstruction => {
                let target = self.columns.local_name[index]
                    .as_deref()
                    .ok_or(DomError::InvalidNode)?;
                let data = self.columns.comment[index]
                    .as_deref()
                    .ok_or(DomError::InvalidNode)?;
                out.push_str("<?");
                out.push_str(target);
                if !data.is_empty() {
                    out.push(' ');
                    out.push_str(data);
                }
                out.push_str("?>");
            }
            NodeKind::Comment => {
                let data = self.columns.comment[index]
                    .as_deref()
                    .ok_or(DomError::InvalidNode)?;
                out.push_str("<!--");
                out.push_str(data);
                out.push_str("-->");
            }
            NodeKind::Element => {
                let tag = self.element_qualified_name_inner(index)?;
                let elem_ns = self.element_namespace_uri(slot)?;
                let prefix = self.columns.prefix[index].as_deref();
                let attrs = self.attribute_pairs(slot)?;
                let has_explicit_xmlns = attrs.iter().any(|(name, _)| name == "xmlns");
                let prefix_decl_name = prefix.map(|p| format!("xmlns:{p}"));
                let has_explicit_prefix_xmlns = prefix_decl_name
                    .as_deref()
                    .is_some_and(|decl| attrs.iter().any(|(name, _)| name == decl));
                out.push('<');
                out.push_str(&tag);
                let next_ns = if let Some(p_decl) = prefix_decl_name.as_deref() {
                    if !has_explicit_prefix_xmlns && let Some(ns) = elem_ns {
                        out.push(' ');
                        out.push_str(p_decl);
                        out.push_str("=\"");
                        escape_xml_attribute(ns, out);
                        out.push('"');
                    }
                    inherited_ns
                } else {
                    if !has_explicit_xmlns && elem_ns != inherited_ns {
                        out.push_str(" xmlns=\"");
                        if let Some(ns) = elem_ns {
                            escape_xml_attribute(ns, out);
                        }
                        out.push('"');
                    }
                    elem_ns
                };
                for (name, value) in &attrs {
                    out.push(' ');
                    out.push_str(name);
                    out.push_str("=\"");
                    escape_xml_attribute(value, out);
                    out.push('"');
                }
                let children = self.children(slot);
                if children.is_empty() {
                    out.push_str("/>");
                } else {
                    out.push('>');
                    for child in children {
                        self.serialize_xml_node(child, next_ns, out)?;
                    }
                    out.push_str("</");
                    out.push_str(&tag);
                    out.push('>');
                }
            }
            NodeKind::Vacant => return Err(DomError::InvalidNode),
        }
        Ok(())
    }

    /// Appends the serialization of `roots` and their subtrees to `out`.
    ///
    /// With `forms`, controls are written with their live state.
    fn serialize_into(
        &self,
        roots: &[NodeSlot],
        out: &mut String,
        mut forms: Option<&mut LiveFormState>,
    ) -> Result<(), DomError> {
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
                    self.serialize_node(slot, out, &mut steps, forms.as_deref_mut())?;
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
        forms: Option<&mut LiveFormState>,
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
            NodeKind::ProcessingInstruction => {
                let target = self.columns.local_name[index]
                    .as_deref()
                    .ok_or(DomError::InvalidNode)?;
                let data = self.columns.comment[index]
                    .as_deref()
                    .ok_or(DomError::InvalidNode)?;
                out.push_str("<?");
                out.push_str(target);
                out.push(' ');
                out.push_str(data);
                out.push('>');
            }
            NodeKind::Comment => {
                let data = self.columns.comment[index]
                    .as_deref()
                    .ok_or(DomError::InvalidNode)?;
                out.push_str("<!--");
                out.push_str(data);
                out.push_str("-->");
            }
            NodeKind::Element => self.serialize_element(slot, index, out, steps, forms)?,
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
        forms: Option<&mut LiveFormState>,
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
        let mut attributes = self.attribute_pairs(slot)?;
        let live_text = match forms {
            Some(forms) => self.write_live_form_state(slot, &mut attributes, forms)?,
            None => None,
        };
        for (name, value) in attributes {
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
        if let Some(text) = live_text {
            // The parser drops one line feed that directly follows the start tag.
            if text.starts_with('\n') {
                out.push('\n');
            }
            escape_text(&text, out);
            out.push_str("</");
            out.push_str(&tag);
            out.push('>');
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Spec: WHATWG HTML §13.4 — an element in an arbitrary namespace parses its
    /// markup as foreign content that keeps that namespace, including the verbatim
    /// token tag name as local name.
    #[test]
    fn arbitrary_namespace_fragment_keeps_namespace_and_local_names() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let host = document.create_element_ns_uri(Some("urn:example"), "ex:root")?;
        let root = document.root();
        document.append_child(root, host)?;
        document.set_inner_html(
            host,
            "<figure></figure><font color=x></font><p:child p:a=1>t</p:child>",
        )?;

        let children = document.children(host);
        assert_eq!(children.len(), 3);
        assert_eq!(
            document.element_namespace_uri(children[0])?,
            Some("urn:example")
        );
        assert_eq!(document.element_local_name(children[0])?, "figure");
        assert_eq!(
            document.element_namespace_uri(children[1])?,
            Some(Namespace::Html.as_uri())
        );
        // A colon stays in the local name; the parser does not split a prefix.
        assert_eq!(document.element_local_name(children[2])?, "p:child");
        assert_eq!(document.element_prefix(children[2])?, None);
        assert_eq!(
            document.element_namespace_uri(children[2])?,
            Some("urn:example")
        );
        assert_eq!(
            document.inner_html(host)?,
            "<figure></figure><font color=\"x\"></font><p:child p:a=\"1\">t</p:child>"
        );
        Ok(())
    }

    /// Spec: WHATWG HTML §13.4 — the null namespace context is foreign content and
    /// its element namespace URI stays `None` (the null namespace).
    #[test]
    fn null_namespace_fragment_context_is_foreign_content() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let host = document.create_element_ns_uri(None, "root")?;
        let root = document.root();
        document.append_child(root, host)?;
        document.set_inner_html(host, "<figure>x</figure>")?;

        let figure = document.children(host)[0];
        assert_eq!(document.element_local_name(figure)?, "figure");
        assert_eq!(document.element_namespace_uri(figure)?, None);
        assert_eq!(document.inner_html(host)?, "<figure>x</figure>");
        Ok(())
    }

    /// Spec: WHATWG HTML §13.4 — the receiver's attributes decide integration points,
    /// so `annotation-xml` with `encoding="text/html"` parses its content as HTML.
    #[test]
    fn fragment_context_attributes_select_html_integration_point() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let host =
            document.create_element_ns_uri(Some(Namespace::MathMl.as_uri()), "annotation-xml")?;
        let root = document.root();
        document.append_child(root, host)?;

        document.set_inner_html(host, "<figure></figure>")?;
        let figure = document.children(host)[0];
        assert_eq!(
            document.element_namespace_uri(figure)?,
            Some(Namespace::MathMl.as_uri())
        );

        document.set_attribute(host, "encoding", "text/html")?;
        document.set_inner_html(host, "<figure></figure>")?;
        let figure = document.children(host)[0];
        assert_eq!(
            document.element_namespace_uri(figure)?,
            Some(Namespace::Html.as_uri())
        );
        Ok(())
    }

    /// Spec: WHATWG HTML §13.4, §13.2.6.5 — an `<svg>` subtree inside an HTML child
    /// of a generic-namespace fragment re-enters real SVG content.
    #[test]
    fn arbitrary_namespace_fragment_html_subtree_enters_svg() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let host = document.create_element_ns_uri(Some("urn:example"), "ex:root")?;
        let root = document.root();
        document.append_child(root, host)?;
        document.set_inner_html(
            host,
            "<div><svg viewBox=\"0 0 1 1\"><rect></rect></svg></div>",
        )?;

        let div = document.children(host)[0];
        assert_eq!(
            document.element_namespace_uri(div)?,
            Some(Namespace::Html.as_uri())
        );
        let svg = document.children(div)[0];
        assert_eq!(
            document.element_namespace_uri(svg)?,
            Some(Namespace::Svg.as_uri())
        );
        assert_eq!(document.attribute(svg, "viewBox")?, Some("0 0 1 1"));
        let rect = document.children(svg)[0];
        assert_eq!(
            document.element_namespace_uri(rect)?,
            Some(Namespace::Svg.as_uri())
        );
        Ok(())
    }

    /// Spec: WHATWG HTML §13.2.6.5 (adjust foreign attributes) — prefixed attributes
    /// in a generic-namespace fragment keep their namespace identity on import.
    #[test]
    fn arbitrary_namespace_fragment_keeps_foreign_attribute_prefixes() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let host = document.create_element_ns_uri(Some("urn:example"), "ex:root")?;
        let root = document.root();
        document.append_child(root, host)?;
        document.set_inner_html(host, "<p:child xlink:href=\"#a\" p:a=\"1\">t</p:child>")?;

        let child = document.children(host)[0];
        assert_eq!(document.element_local_name(child)?, "p:child");
        assert_eq!(
            document.get_attribute_ns(child, Some("http://www.w3.org/1999/xlink"), "href")?,
            Some("#a")
        );
        assert!(
            document
                .attribute_names(child)?
                .iter()
                .any(|name| name == "xlink:href")
        );
        assert_eq!(document.attribute(child, "p:a")?, Some("1"));
        Ok(())
    }
}
