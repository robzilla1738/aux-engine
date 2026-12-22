//! WHATWG HTML fragment serialization.
//!
//! Spec: WHATWG HTML §13.3 (serializing HTML fragments).

use ae_base::NodeSlot;

use crate::dom::{HtmlDocument, Namespace, NodeKind};

const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input",
    "keygen", "link", "meta", "param", "source", "track", "wbr",
];

const RAW_TEXT_ELEMENTS: &[&str] = &[
    "iframe",
    "noembed",
    "noframes",
    "plaintext",
    "script",
    "style",
    "xmp",
];

fn escape_text(input: &str, out: &mut String) {
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

fn escape_attribute(input: &str, out: &mut String) {
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}

fn is_void(document: &HtmlDocument, slot: NodeSlot) -> bool {
    document
        .element_name(slot)
        .is_some_and(|(ns, tag)| ns == Namespace::Html && VOID_ELEMENTS.contains(&tag))
}

fn raw_text_parent(document: &HtmlDocument, slot: NodeSlot) -> bool {
    document.element_name(slot).is_some_and(|(ns, tag)| {
        ns == Namespace::Html
            && (RAW_TEXT_ELEMENTS.contains(&tag)
                || (tag == "noscript" && document.scripting_enabled()))
    })
}

fn serialize_node(document: &HtmlDocument, root: NodeSlot, out: &mut String) {
    enum Task<'a> {
        Enter(NodeSlot),
        Close(&'a str),
    }

    let mut stack = vec![Task::Enter(root)];
    while let Some(task) = stack.pop() {
        match task {
            Task::Close(tag) => {
                out.push_str("</");
                out.push_str(tag);
                out.push('>');
            }
            Task::Enter(slot) => {
                let Some(node) = document.node(slot) else {
                    continue;
                };
                match &node.kind {
                    NodeKind::Document | NodeKind::DocumentFragment => {
                        for child in document.children(slot).into_iter().rev() {
                            stack.push(Task::Enter(child));
                        }
                    }
                    NodeKind::Doctype(doctype) => {
                        out.push_str("<!DOCTYPE ");
                        if let Some(name) = &doctype.name {
                            out.push_str(name);
                        }
                        if let Some(public_id) = &doctype.public_id {
                            out.push_str(" PUBLIC \"");
                            out.push_str(public_id);
                            out.push('"');
                        }
                        if let Some(system_id) = &doctype.system_id {
                            if doctype.public_id.is_none() {
                                out.push_str(" SYSTEM");
                            }
                            out.push_str(" \"");
                            out.push_str(system_id);
                            out.push('"');
                        }
                        out.push('>');
                    }
                    NodeKind::Comment(data) => {
                        out.push_str("<!--");
                        out.push_str(data);
                        out.push_str("-->");
                    }
                    NodeKind::ProcessingInstruction { target, data } => {
                        out.push_str("<?");
                        out.push_str(target);
                        out.push(' ');
                        out.push_str(data);
                        out.push_str("?>");
                    }
                    NodeKind::Text(text) => {
                        if node
                            .parent
                            .is_some_and(|parent| raw_text_parent(document, parent))
                        {
                            out.push_str(text);
                        } else {
                            escape_text(text, out);
                        }
                    }
                    NodeKind::Element(element) => {
                        let tag = document.resolve_atom(element.tag).unwrap_or("");
                        out.push('<');
                        out.push_str(tag);
                        for attr in &element.attributes {
                            out.push(' ');
                            if let Some(prefix) =
                                attr.prefix.and_then(|atom| document.resolve_atom(atom))
                            {
                                out.push_str(prefix);
                                out.push(':');
                            }
                            let local = document.resolve_atom(attr.local_name).unwrap_or("");
                            out.push_str(local);
                            out.push_str("=\"");
                            escape_attribute(&attr.value, out);
                            out.push('"');
                        }
                        out.push('>');
                        if is_void(document, slot) {
                            continue;
                        }
                        stack.push(Task::Close(tag));
                        let children_root = element.template_contents.unwrap_or(slot);
                        for child in document.children(children_root).into_iter().rev() {
                            stack.push(Task::Enter(child));
                        }
                    }
                }
            }
        }
    }
}

/// Serializes the children of `slot` using the HTML fragment serialization algorithm.
///
/// Spec: WHATWG HTML §13.3.
#[must_use]
pub fn serialize_children(document: &HtmlDocument, slot: NodeSlot) -> String {
    let mut out = String::new();
    serialize_children_into(document, slot, &mut out);
    out
}

/// Appends serialized children of `slot` to `out`.
///
/// Spec: WHATWG HTML §13.3.
pub fn serialize_children_into(document: &HtmlDocument, slot: NodeSlot, out: &mut String) {
    for child in document.children(slot) {
        serialize_node(document, child, out);
    }
}

/// Serializes `slot` itself (equivalent to DOM `outerHTML` for elements).
///
/// Spec: WHATWG HTML §13.3.
#[must_use]
pub fn serialize_node_html(document: &HtmlDocument, slot: NodeSlot) -> String {
    let mut out = String::new();
    serialize_node(document, slot, &mut out);
    out
}

/// Serializes every child of the document or fragment root.
///
/// Spec: WHATWG HTML §13.3.
#[must_use]
pub fn serialize_document(document: &HtmlDocument) -> String {
    serialize_children(document, document.root())
}
