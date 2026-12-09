//! Embedder DOM host backed by an ordered set of [`ae_dom::Document`]s.
//!
//! Spec: WHATWG DOM §4 and WHATWG HTML §7.3. The runtime owns the documents and
//! the primary document's HTML skeleton (`html`/`body`); the JavaScript realm
//! receives only opaque `u64` handles.
//!
//! # Handle layout
//!
//! A handle packs a document index and a node slot:
//!
//! ```text
//! 63        48 47        32 31                0
//! +-----------+-------------+------------------+
//! | document  | generation  | index            |
//! +-----------+-------------+------------------+
//! ```
//!
//! `index` and `generation` are [`ae_base::NodeSlot`], so `ae-dom` still rejects
//! a stale slot instead of aliasing a reused row. The generation is truncated to
//! 16 bits: `ae-dom` compares the full 32-bit generation, so a truncated handle
//! can only answer `InvalidNode` once its slot has been recycled more than 65,535
//! times — it can never name a different live node.
//!
//! # Documents
//!
//! Document 0 is the realm document ([`RuntimeDomHost::new`]); `DOMParser` and
//! `document.implementation.createHTMLDocument` append further documents. A
//! create/query call routes by the document handle the VM passes (or by the
//! handle's own document, for node-scoped calls). Moving a node *between*
//! documents is document adoption, which `ae-dom` does not express; the host
//! reports `NotSupportedError` rather than corrupting either tree.
//!
//! Selector queries are answered by the [`selectors`] adapter, which projects the tree onto
//! `ae-style`'s `Element` trait and matches with `ae-css` selector lists.

use std::cell::{Ref, RefCell};
use std::rc::Rc;

use ae_base::NodeSlot;
use ae_dom::{Document, DomError};
use ae_js_vm::{AttributeName, AttributeValue, DomHost, DomHostError};
use ae_xml::{XmlDocument, XmlEvent, XmlName, XmlNodeKind, XmlParser};

mod selectors;

/// Bit position of the document index in a packed handle.
const DOCUMENT_SHIFT: u32 = 48;
/// Bit position of the slot generation in a packed handle.
const GENERATION_SHIFT: u32 = 32;
/// Mask of one 16-bit document/generation field.
const FIELD_MASK: u64 = 0xFFFF;
/// Highest number of documents one realm's host can hold. The 16-bit document
/// field is the hard limit; a script that parses more documents than this gets a
/// host error instead of a wrapped handle.
const MAX_DOCUMENTS: usize = 0x1_0000;
/// The XMLNS namespace, XML Names §3, used to recreate `xmlns` attributes.
const XMLNS_NAMESPACE: &str = "http://www.w3.org/2000/xmlns/";
/// Namespace of the `parsererror` root (WHATWG DOM Parsing §3).
const PARSERERROR_NAMESPACE: &str = "http://www.mozilla.org/newlayout/xml/parsererror.xml";

/// The runtime documents shared between the realm host and the embedder.
#[derive(Debug)]
pub(crate) struct RuntimeDomHost {
    documents: Vec<Rc<RefCell<Document>>>,
}

/// The embedder-visible half of one installed document.
pub(crate) type DocumentRef = Rc<RefCell<Document>>;

impl RuntimeDomHost {
    /// Creates the primary document with an `<html><body>` skeleton and its realm
    /// host.
    ///
    /// A fresh document has only a document node. The runtime supplies the
    /// element child and body that `document.documentElement` and
    /// `document.body` require (WHATWG HTML §7.3), which no parser in this
    /// tier would otherwise create.
    ///
    /// # Errors
    /// Returns [`DomError`] when the heap, a node, or a tree operation fails.
    pub(crate) fn new() -> Result<(Self, DocumentRef), DomError> {
        let mut document = Document::new()?;
        let root = document.root();
        let html = document.create_element("html")?;
        document.append_child(root, html)?;
        let body = document.create_element("body")?;
        document.append_child(html, body)?;
        let document = Rc::new(RefCell::new(document));
        Ok((
            Self {
                documents: vec![Rc::clone(&document)],
            },
            document,
        ))
    }

    /// Appends `document` and returns its document-node handle.
    fn push(&mut self, document: Document) -> Result<u64, DomHostError> {
        if self.documents.len() >= MAX_DOCUMENTS {
            return Err(DomHostError::Host(
                "this realm already owns the maximum number of documents".to_owned(),
            ));
        }
        let index = self.documents.len();
        let root = document.root();
        self.documents.push(Rc::new(RefCell::new(document)));
        Ok(pack_in(index, root))
    }

    /// The document at `index`, or `NotFoundError` for a forged handle.
    fn document_at(&self, index: usize) -> Result<&DocumentRef, DomHostError> {
        self.documents.get(index).ok_or_else(|| {
            DomHostError::NotFound("node handle names an unknown document".to_owned())
        })
    }

    fn with_at<T>(
        &self,
        index: usize,
        call: impl FnOnce(&mut Document) -> Result<T, DomError>,
    ) -> Result<T, DomHostError> {
        let document = self.document_at(index)?;
        // Reentrancy is an embedder bug, not a script error: report it instead
        // of panicking the way `borrow_mut` would.
        let mut document = document
            .try_borrow_mut()
            .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
        call(&mut document).map_err(dom_host_error)
    }

    fn read_at<T>(
        &self,
        index: usize,
        call: impl FnOnce(&Document) -> Result<T, DomError>,
    ) -> Result<T, DomHostError> {
        let document = self.document_at(index)?;
        let document = document
            .try_borrow()
            .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
        call(&document).map_err(dom_host_error)
    }

    /// Read-only borrow for calls that already report [`DomHostError`].
    fn read_host_at<T>(
        &self,
        index: usize,
        call: impl FnOnce(&Document) -> Result<T, DomHostError>,
    ) -> Result<T, DomHostError> {
        let document = self.document_at(index)?;
        let document = document
            .try_borrow()
            .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
        call(&document)
    }

    /// The primary document, for the operations that are not routed.
    fn with<T>(
        &self,
        call: impl FnOnce(&mut Document) -> Result<T, DomError>,
    ) -> Result<T, DomHostError> {
        self.with_at(0, call)
    }

    fn read<T>(
        &self,
        call: impl FnOnce(&Document) -> Result<T, DomError>,
    ) -> Result<T, DomHostError> {
        self.read_at(0, call)
    }

    /// Parses a complete HTML document into a fresh `Document`.
    fn html_document(text: &str) -> Result<Document, DomHostError> {
        let mut document = Document::new().map_err(dom_host_error)?;
        document.set_document_html(text).map_err(dom_host_error)?;
        Ok(document)
    }

    /// Parses XML into a fresh `Document`, or a `parsererror` document.
    ///
    /// Spec: WHATWG DOM Parsing §3. XML well-formedness failures are reported as
    /// a document whose root is a `parsererror` element, never as an exception.
    fn xml_document(text: &str) -> Result<Document, DomHostError> {
        let mut parser = XmlParser::new(text);
        let mut events = Vec::new();
        loop {
            match parser.next_event() {
                Ok(Some(event)) => events.push(event),
                Ok(None) => break,
                Err(error) => return parser_error_document(&error.to_string()),
            }
        }
        let mut document = Document::new().map_err(dom_host_error)?;
        import_xml(&mut document, &events, parser.document()).map_err(dom_host_error)?;
        Ok(document)
    }
}

/// Packs `slot` from document `index`.
fn pack_in(index: usize, slot: NodeSlot) -> u64 {
    let document = u64::try_from(index).unwrap_or_default() & FIELD_MASK;
    let generation = u64::from(slot.generation()) & FIELD_MASK;
    (document << DOCUMENT_SHIFT) | (generation << GENERATION_SHIFT) | u64::from(slot.raw_index())
}

/// Packs a node slot into the opaque handle the realm stores.
fn pack(slot: NodeSlot) -> u64 {
    pack_in(0, slot)
}

/// Unpacks a handle into its document index and node slot.
///
/// A forged document index cannot name another live document: the index is
/// bounds-checked by [`RuntimeDomHost::document_at`]. A forged slot cannot name
/// another live node because `ae-dom` compares both index and generation.
fn unpack(handle: u64) -> (usize, NodeSlot) {
    let document = usize::try_from((handle >> DOCUMENT_SHIFT) & FIELD_MASK).unwrap_or_default();
    let generation = u32::try_from((handle >> GENERATION_SHIFT) & FIELD_MASK).unwrap_or_default();
    let index = u32::try_from(handle & u64::from(u32::MAX)).unwrap_or_default();
    (document, NodeSlot::new(index, generation))
}

/// Selector failures carry their own DOM exception name: the selector string is script
/// input, so a parse failure is `SyntaxError` rather than a host bug.
fn selector_host_error(error: selectors::SelectorError) -> DomHostError {
    match error {
        selectors::SelectorError::Syntax => {
            DomHostError::Syntax("the selector is not a valid selector list".to_owned())
        }
        selectors::SelectorError::Dom(error) => dom_host_error(error),
    }
}

fn dom_host_error(error: DomError) -> DomHostError {
    match error {
        DomError::TypeMismatch => {
            DomHostError::TypeMismatch("node has the wrong DOM type for this operation".to_owned())
        }
        DomError::NotFound | DomError::InvalidNode => {
            DomHostError::NotFound("node is not in the expected parent".to_owned())
        }
        DomError::HierarchyRequest => {
            DomHostError::HierarchyRequest("the tree would violate a DOM constraint".to_owned())
        }
        DomError::InvalidCharacter => {
            DomHostError::InvalidCharacter("the name is not a valid DOM name".to_owned())
        }
        DomError::Namespace => {
            DomHostError::Namespace("the namespace or qualified name is not valid".to_owned())
        }
        DomError::NotSupported => {
            DomHostError::NotSupported("the operation is not supported for this node".to_owned())
        }
        other => DomHostError::Host(other.to_string()),
    }
}

/// Host report for a tree move that would need document adoption.
///
/// Spec: WHATWG DOM §4.2.3 "adopt". `ae-dom` rows belong to one heap, so this
/// host cannot move a node to another document's tree.
fn cross_document() -> DomHostError {
    DomHostError::NotSupported("moving a node between documents is not implemented".to_owned())
}

/// First element child of `parent`, skipping doctypes and comments.
fn element_child(document: &Document, parent: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
    let mut child = document.first_child(parent)?;
    while let Some(node) = child {
        if document.node_type(node)? == 1 {
            return Ok(Some(node));
        }
        child = document.next_sibling(node)?;
    }
    Ok(None)
}

/// Rebuilds the document with a `parsererror` root for malformed XML.
///
/// Spec: WHATWG DOM Parsing §3: a parser error yields a document whose root
/// element is `parsererror` in
/// `http://www.mozilla.org/newlayout/xml/parsererror.xml`, carrying the error
/// message as text.
fn parser_error_document(message: &str) -> Result<Document, DomHostError> {
    let mut document = Document::new().map_err(dom_host_error)?;
    let root = document.root();
    let element = document
        .create_element_ns_uri(Some(PARSERERROR_NAMESPACE), "parsererror")
        .map_err(dom_host_error)?;
    let text = document.create_text(message).map_err(dom_host_error)?;
    document
        .append_child(element, text)
        .map_err(dom_host_error)?;
    document
        .append_child(root, element)
        .map_err(dom_host_error)?;
    Ok(document)
}

/// Serializes an XML name back to its qualified form.
fn qualified_name(name: &XmlName) -> String {
    match &name.prefix {
        Some(prefix) => format!("{prefix}:{}", name.local),
        None => name.local.clone(),
    }
}

/// Appends character data, merging with a preceding text node.
///
/// Spec: WHATWG DOM §4.10. An XML parser may report one run of character data as
/// several events; a DOM tree has no adjacent text nodes, so they coalesce.
fn append_text(document: &mut Document, parent: NodeSlot, data: &str) -> Result<(), DomError> {
    if data.is_empty() {
        return Ok(());
    }
    if let Some(last) = document.last_child(parent)?
        && document.node_type(last)? == 3
    {
        let mut merged = document.text_content(last)?;
        merged.push_str(data);
        document.set_text_content(last, &merged)?;
        return Ok(());
    }
    let text = document.create_text(data)?;
    document.append_child(parent, text)?;
    Ok(())
}

/// Imports one parsed XML document into `document`.
///
/// The event stream supplies the node sequence, doctype, and character data; the
/// parser's tree supplies the namespace declarations the event shape does not
/// carry, so `xmlns` attributes survive in the DOM. Processing instructions have
/// no `ae-dom` node kind and are skipped; see the crate documentation.
fn import_xml(
    document: &mut Document,
    events: &[XmlEvent],
    tree: &XmlDocument,
) -> Result<(), DomError> {
    let root = document.root();
    let mut parents = vec![root];
    // Element nodes are created in start-tag order, so walking them in index
    // order pairs each `StartElement` event with its source row.
    let mut elements =
        (0..tree.node_count()).filter(|node| tree.node_kind(*node) == Some(XmlNodeKind::Element));
    for event in events {
        match event {
            XmlEvent::StartElement { .. } => {
                let source = elements
                    .next()
                    .and_then(|node| tree.element(node))
                    .ok_or(DomError::InvalidState)?;
                let element = document.create_element_ns_uri(
                    source.name.namespace.as_deref(),
                    &qualified_name(&source.name),
                )?;
                for attribute in &source.attributes {
                    document.set_attribute_ns(
                        element,
                        attribute.name.namespace.as_deref(),
                        &qualified_name(&attribute.name),
                        &attribute.value,
                    )?;
                }
                for (prefix, namespace) in &source.namespace_declarations {
                    let name = match prefix {
                        Some(prefix) => format!("xmlns:{prefix}"),
                        None => "xmlns".to_owned(),
                    };
                    document.set_attribute_ns(
                        element,
                        Some(XMLNS_NAMESPACE),
                        &name,
                        namespace.as_deref().unwrap_or(""),
                    )?;
                }
                let parent = *parents.last().ok_or(DomError::InvalidState)?;
                document.append_child(parent, element)?;
                parents.push(element);
            }
            XmlEvent::EndElement { .. } => {
                parents.pop();
            }
            XmlEvent::Text(data) | XmlEvent::Cdata(data) => {
                let parent = parents.last().copied().ok_or(DomError::InvalidState)?;
                append_text(document, parent, data)?;
            }
            XmlEvent::Comment(data) => {
                let comment = document.create_comment(data)?;
                let parent = parents.last().copied().ok_or(DomError::InvalidState)?;
                document.append_child(parent, comment)?;
            }
            XmlEvent::Doctype {
                name,
                public_id,
                system_id,
            } => {
                let doctype = document.create_document_type(
                    name,
                    public_id.as_deref().unwrap_or(""),
                    system_id.as_deref().unwrap_or(""),
                )?;
                document.append_child(root, doctype)?;
            }
            // `ae-dom` has no processing-instruction node kind; the XML prolog's
            // `xml-stylesheet` and friends keep their parsed text nowhere.
            XmlEvent::ProcessingInstruction { .. }
            | XmlEvent::StartDocument
            | XmlEvent::EndDocument => {}
        }
    }
    Ok(())
}

impl DomHost for RuntimeDomHost {
    fn create_element(&mut self, name: &str) -> Result<u64, DomHostError> {
        self.with(|document| document.create_element(name))
            .map(pack)
    }

    fn create_element_in(&mut self, document: u64, name: &str) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        self.with_at(index, |target| target.create_element(name))
            .map(|slot| pack_in(index, slot))
    }

    fn create_element_ns(
        &mut self,
        namespace: Option<&str>,
        qualified_name: &str,
    ) -> Result<u64, DomHostError> {
        self.with(|document| document.create_element_ns_uri(namespace, qualified_name))
            .map(pack)
    }

    fn create_element_ns_in(
        &mut self,
        document_handle: u64,
        namespace: Option<&str>,
        qualified_name: &str,
    ) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document_handle);
        self.with_at(index, |document| {
            document.create_element_ns_uri(namespace, qualified_name)
        })
        .map(|slot| pack_in(index, slot))
    }

    fn create_text(&mut self, data: &str) -> Result<u64, DomHostError> {
        self.with(|document| document.create_text(data)).map(pack)
    }

    fn create_text_in(&mut self, document: u64, data: &str) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        self.with_at(index, |target| target.create_text(data))
            .map(|slot| pack_in(index, slot))
    }

    fn create_document_fragment(&mut self) -> Result<u64, DomHostError> {
        self.with(Document::create_document_fragment).map(pack)
    }

    fn create_document_fragment_in(&mut self, document: u64) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        self.with_at(index, Document::create_document_fragment)
            .map(|slot| pack_in(index, slot))
    }

    fn create_comment(&mut self, data: &str) -> Result<u64, DomHostError> {
        self.with(|document| document.create_comment(data))
            .map(pack)
    }

    fn create_comment_in(&mut self, document: u64, data: &str) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        self.with_at(index, |target| target.create_comment(data))
            .map(|slot| pack_in(index, slot))
    }

    fn create_document_type(
        &mut self,
        name: &str,
        public_id: &str,
        system_id: &str,
    ) -> Result<u64, DomHostError> {
        self.with(|document| document.create_document_type(name, public_id, system_id))
            .map(pack)
    }

    fn create_document_type_in(
        &mut self,
        document: u64,
        name: &str,
        public_id: &str,
        system_id: &str,
    ) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        self.with_at(index, |target| {
            target.create_document_type(name, public_id, system_id)
        })
        .map(|slot| pack_in(index, slot))
    }

    fn parse_html_document(&mut self, text: &str) -> Result<u64, DomHostError> {
        let document = Self::html_document(text)?;
        self.push(document)
    }

    fn parse_xml_document(&mut self, text: &str) -> Result<u64, DomHostError> {
        let document = Self::xml_document(text)?;
        self.push(document)
    }

    fn create_html_document(&mut self, title: Option<&str>) -> Result<u64, DomHostError> {
        let mut document = Document::new().map_err(dom_host_error)?;
        let root = document.root();
        let doctype = document
            .create_document_type("html", "", "")
            .map_err(dom_host_error)?;
        document
            .append_child(root, doctype)
            .map_err(dom_host_error)?;
        let html = document.create_element("html").map_err(dom_host_error)?;
        document.append_child(root, html).map_err(dom_host_error)?;
        let head = document.create_element("head").map_err(dom_host_error)?;
        document.append_child(html, head).map_err(dom_host_error)?;
        let body = document.create_element("body").map_err(dom_host_error)?;
        document.append_child(html, body).map_err(dom_host_error)?;
        if let Some(title) = title {
            let element = document.create_element("title").map_err(dom_host_error)?;
            let text = document.create_text(title).map_err(dom_host_error)?;
            document
                .append_child(element, text)
                .map_err(dom_host_error)?;
            document
                .append_child(head, element)
                .map_err(dom_host_error)?;
        }
        self.push(document)
    }

    fn append_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
        let (index, parent_slot) = unpack(parent);
        let (child_document, child_slot) = unpack(child);
        if child_document != index {
            return Err(cross_document());
        }
        self.with_at(index, |document| {
            document.append_child(parent_slot, child_slot).map(|_| ())
        })
    }

    fn insert_before(
        &mut self,
        parent: u64,
        node: u64,
        child: Option<u64>,
    ) -> Result<u64, DomHostError> {
        let (index, parent_slot) = unpack(parent);
        let (node_document, node_slot) = unpack(node);
        if node_document != index {
            return Err(cross_document());
        }
        let child_slot = match child {
            Some(child) => {
                let (child_document, slot) = unpack(child);
                if child_document != index {
                    return Err(cross_document());
                }
                Some(slot)
            }
            None => None,
        };
        self.with_at(index, |document| match child_slot {
            Some(child) => document.insert_before(parent_slot, node_slot, child),
            None => document.append_child(parent_slot, node_slot),
        })
        .map(|slot| pack_in(index, slot))
    }

    fn replace_child(&mut self, parent: u64, node: u64, child: u64) -> Result<u64, DomHostError> {
        let (index, parent_slot) = unpack(parent);
        let (node_document, node_slot) = unpack(node);
        let (child_document, child_slot) = unpack(child);
        if node_document != index || child_document != index {
            return Err(cross_document());
        }
        self.with_at(index, |document| {
            document.replace_child(parent_slot, node_slot, child_slot)
        })
        .map(|slot| pack_in(index, slot))
    }

    fn clone_node(&mut self, handle: u64, deep: bool) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(handle);
        self.with_at(index, |document| document.clone_node(slot, deep))
            .map(|slot| pack_in(index, slot))
    }

    fn doctype(&mut self) -> Result<Option<u64>, DomHostError> {
        self.read(Document::doctype).map(|found| found.map(pack))
    }

    fn doctype_of(&mut self, document: u64) -> Result<Option<u64>, DomHostError> {
        let (index, _) = unpack(document);
        self.read_at(index, Document::doctype)
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }

    fn contains(&mut self, ancestor: u64, node: u64) -> Result<bool, DomHostError> {
        let (index, ancestor) = unpack(ancestor);
        let (node_document, node) = unpack(node);
        if node_document != index {
            return Ok(false);
        }
        self.read_at(index, |document| document.contains(ancestor, node))
    }

    fn doctype_public_id(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| {
            document.doctype_public_id(slot).map(str::to_owned)
        })
    }

    fn doctype_system_id(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| {
            document.doctype_system_id(slot).map(str::to_owned)
        })
    }

    fn get_element_by_id(&mut self, id: &str) -> Result<Option<u64>, DomHostError> {
        self.with(|document| document.get_element_by_id(id))
            .map(|found| found.map(pack))
    }

    fn get_element_by_id_in(&mut self, scope: u64, id: &str) -> Result<Option<u64>, DomHostError> {
        let (index, scope) = unpack(scope);
        self.read_host_at(index, |document| {
            selectors::get_element_by_id_in(document, scope, id).map_err(selector_host_error)
        })
        .map(|found| found.map(|slot| pack_in(index, slot)))
    }

    fn query_selector(&mut self, scope: u64, selector: &str) -> Result<Option<u64>, DomHostError> {
        let (index, scope) = unpack(scope);
        self.read_host_at(index, |document| {
            selectors::query_selector(document, scope, selector).map_err(selector_host_error)
        })
        .map(|found| found.map(|slot| pack_in(index, slot)))
    }

    fn query_selector_all(&mut self, scope: u64, selector: &str) -> Result<Vec<u64>, DomHostError> {
        let (index, scope) = unpack(scope);
        self.read_host_at(index, |document| {
            selectors::query_selector_all(document, scope, selector).map_err(selector_host_error)
        })
        .map(|found| found.into_iter().map(|slot| pack_in(index, slot)).collect())
    }

    fn matches_selector(&mut self, element: u64, selector: &str) -> Result<bool, DomHostError> {
        let (index, element) = unpack(element);
        self.read_host_at(index, |document| {
            selectors::matches_selector(document, element, selector).map_err(selector_host_error)
        })
    }

    fn closest(&mut self, element: u64, selector: &str) -> Result<Option<u64>, DomHostError> {
        let (index, element) = unpack(element);
        self.read_host_at(index, |document| {
            selectors::closest(document, element, selector).map_err(selector_host_error)
        })
        .map(|found| found.map(|slot| pack_in(index, slot)))
    }

    fn get_elements_by_tag_name(
        &mut self,
        scope: u64,
        name: &str,
    ) -> Result<Vec<u64>, DomHostError> {
        let (index, scope) = unpack(scope);
        self.read_host_at(index, |document| {
            selectors::get_elements_by_tag_name(document, scope, name).map_err(selector_host_error)
        })
        .map(|found| found.into_iter().map(|slot| pack_in(index, slot)).collect())
    }

    fn get_elements_by_class_name(
        &mut self,
        scope: u64,
        names: &str,
    ) -> Result<Vec<u64>, DomHostError> {
        let (index, scope) = unpack(scope);
        self.read_host_at(index, |document| {
            selectors::get_elements_by_class_name(document, scope, names)
                .map_err(selector_host_error)
        })
        .map(|found| found.into_iter().map(|slot| pack_in(index, slot)).collect())
    }

    fn set_attribute(&mut self, handle: u64, name: &str, value: &str) -> Result<(), DomHostError> {
        let (index, slot) = unpack(handle);
        self.with_at(index, |document| document.set_attribute(slot, name, value))
    }

    fn set_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        qualified_name: &str,
        value: &str,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(handle);
        self.with_at(index, |document| {
            document.set_attribute_ns(slot, namespace, qualified_name, value)
        })
    }

    fn create_attribute_ns(
        &mut self,
        namespace: Option<&str>,
        qualified_name: &str,
        value: &str,
    ) -> Result<AttributeValue, DomHostError> {
        self.read(|document| {
            document
                .create_attribute_ns(namespace, qualified_name, value)
                .map(|attribute| AttributeValue {
                    name: attribute.name,
                    local_name: attribute.local_name,
                    prefix: attribute.prefix,
                    namespace: attribute.namespace,
                    value: attribute.value,
                })
        })
    }

    fn get_attribute(&mut self, handle: u64, name: &str) -> Result<Option<String>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.with_at(index, |document| {
            document
                .attribute(slot, name)
                .map(|value| value.map(str::to_owned))
        })
    }

    fn get_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Result<Option<String>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| {
            document
                .get_attribute_ns(slot, namespace, local_name)
                .map(|value| value.map(str::to_owned))
        })
    }

    fn remove_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(handle);
        self.with_at(index, |document| {
            document.remove_attribute_ns(slot, namespace, local_name)
        })
    }

    fn remove_attribute(&mut self, handle: u64, name: &str) -> Result<(), DomHostError> {
        let (index, slot) = unpack(handle);
        self.with_at(index, |document| document.remove_attribute(slot, name))
    }

    fn attribute_names(&mut self, handle: u64) -> Result<Vec<String>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.attribute_names(slot))
    }

    fn attribute_names_ns(&mut self, handle: u64) -> Result<Vec<AttributeName>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| {
            document.attribute_pairs_ns(slot).map(|attributes| {
                attributes
                    .into_iter()
                    .map(|attribute| AttributeName {
                        name: attribute.name,
                        local_name: attribute.local_name,
                        prefix: attribute.prefix,
                        namespace: attribute.namespace,
                    })
                    .collect()
            })
        })
    }

    fn local_name(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| {
            document.element_local_name(slot).map(str::to_owned)
        })
    }

    fn namespace_uri(&mut self, handle: u64) -> Result<Option<String>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| {
            document
                .element_namespace_uri(slot)
                .map(|namespace| namespace.map(str::to_owned))
        })
    }

    fn prefix(&mut self, handle: u64) -> Result<Option<String>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| {
            document
                .element_prefix(slot)
                .map(|prefix| prefix.map(str::to_owned))
        })
    }

    fn owner_document(&mut self, handle: u64) -> Result<u64, DomHostError> {
        let (index, _) = unpack(handle);
        self.read_at(index, |document| Ok(document.root()))
            .map(|root| pack_in(index, root))
    }

    fn inner_html(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.inner_html(slot))
    }

    fn set_inner_html(&mut self, handle: u64, html: &str) -> Result<(), DomHostError> {
        let (index, slot) = unpack(handle);
        self.with_at(index, |document| document.set_inner_html(slot, html))
    }

    fn outer_html(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.outer_html(slot))
    }

    fn text_content(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.text_content(slot))
    }

    fn set_text_content(&mut self, handle: u64, text: &str) -> Result<(), DomHostError> {
        let (index, slot) = unpack(handle);
        self.with_at(index, |document| document.set_text_content(slot, text))
    }

    fn remove_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
        let (index, parent_slot) = unpack(parent);
        let (child_document, child_slot) = unpack(child);
        if child_document != index {
            return Err(cross_document());
        }
        self.with_at(index, |document| {
            document.remove_child(parent_slot, child_slot).map(|_| ())
        })
    }

    fn node_type(&mut self, handle: u64) -> Result<u16, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.node_type(slot))
    }

    fn node_name(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.node_name(slot))
    }

    fn handle_of_document(&mut self) -> u64 {
        let root = self.documents[0].borrow().root();
        pack(root)
    }

    fn document_element(&mut self) -> Result<Option<u64>, DomHostError> {
        self.read(|document| element_child(document, document.root()))
            .map(|found| found.map(pack))
    }

    fn body(&mut self) -> Result<Option<u64>, DomHostError> {
        self.read(body_of).map(|found| found.map(pack))
    }

    fn document_element_of(&mut self, document: u64) -> Result<Option<u64>, DomHostError> {
        let (index, _) = unpack(document);
        self.read_at(index, |document| element_child(document, document.root()))
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }

    fn body_of(&mut self, document: u64) -> Result<Option<u64>, DomHostError> {
        let (index, _) = unpack(document);
        self.read_at(index, body_of)
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }

    fn parent(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.parent(slot))
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }

    fn child_nodes(&mut self, handle: u64) -> Result<Vec<u64>, DomHostError> {
        let (index, parent) = unpack(handle);
        self.read_at(index, |document| {
            let mut children = Vec::new();
            let mut child = document.first_child(parent)?;
            while let Some(node) = child {
                children.push(node);
                child = document.next_sibling(node)?;
            }
            Ok(children)
        })
        .map(|children| {
            children
                .into_iter()
                .map(|slot| pack_in(index, slot))
                .collect()
        })
    }

    fn first_child(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.first_child(slot))
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }

    fn next_sibling(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.next_sibling(slot))
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }

    fn last_child(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.last_child(slot))
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }

    fn previous_sibling(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.previous_sibling(slot))
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }
}

/// The first `body` element child of the document element, skipping other nodes.
fn body_of(document: &Document) -> Result<Option<NodeSlot>, DomError> {
    let Some(html) = element_child(document, document.root())? else {
        return Ok(None);
    };
    let mut child = document.first_child(html)?;
    while let Some(node) = child {
        if document.node_type(node)? == 1 && document.node_name(node)? == "BODY" {
            return Ok(Some(node));
        }
        child = document.next_sibling(node)?;
    }
    Ok(None)
}

/// A borrowed runtime document for embedder assertions.
///
/// Held only while the borrower reads the tree; no script runs during that
/// borrow.
pub(crate) fn borrow(document: &DocumentRef) -> Ref<'_, Document> {
    document.borrow()
}
