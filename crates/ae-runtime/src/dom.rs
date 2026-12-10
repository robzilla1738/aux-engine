//! Embedder DOM host backed by one [`ae_dom::Document`].
//!
//! Spec: WHATWG DOM §4 and WHATWG HTML §7.3. The runtime owns the document and
//! its HTML skeleton (`html`/`body`); the JavaScript realm receives only opaque
//! `u64` handles. Handles pack a node's index and generation, so a stale slot
//! is rejected by `ae-dom` instead of aliasing a reused row.
//!
//! Selector queries are answered by the [`selectors`] adapter, which projects the tree onto
//! `ae-style`'s `Element` trait and matches with `ae-css` selector lists.
//!
//! Focus lives here: [`RuntimeDomHost`] owns the document's focused element
//! (WHATWG HTML §6.6.2), which backs `document.activeElement` and the
//! `focus`/`blur` event sequence the VM runs. A node leaving the tree clears
//! that focus on the next read, per the focus fixup rule. `ae_dom` keeps a
//! separate focus slot for modal dialogs, so a dialog focus set outside the DOM
//! bridge is not reported by `document.activeElement` in this tier.

use std::cell::{Ref, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use ae_base::NodeSlot;
use ae_dom::{
    CollapseTo, CompareHow, Document, DomError, LiveRangeId, Namespace, Range, ShadowOptions,
    ShadowRootMode, SlotAssignmentMode,
};
use ae_js_vm::{AttributeName, AttributeValue, DomHost, DomHostError, ShadowRootInfo};

mod selectors;

/// One runtime document shared between the realm host and the embedder.
///
/// Cloning shares the same document: an embedder can install one handle in a
/// realm and keep another for devtools bridges.
#[derive(Clone, Debug)]
pub struct RuntimeDomHost {
    document: Rc<RefCell<Document>>,
    /// The document's focused element, `None` while focus rests on the viewport.
    ///
    /// Spec: WHATWG HTML §6.6.2, "focused area of the document". This is the
    /// storage behind `document.activeElement` and the `focus`/`blur` event
    /// sequence.
    focused: Option<NodeSlot>,
    /// Shadow-root handle to host handle, for the roots this host attached.
    ///
    /// Spec: WHATWG DOM §4.8. `ae-dom` reports `parentNode = null` for a shadow
    /// root and does not expose the reverse `host` edge, so the bridge records
    /// the pair when it attaches a root. A stale handle reports `None` because
    /// the document rejects the generation, exactly like a stale node handle.
    shadow_hosts: HashMap<u64, u64>,
}

/// The embedder-visible half of an installed document.
pub type DocumentRef = Rc<RefCell<Document>>;

impl RuntimeDomHost {
    /// Creates a document with an `<html><body>` skeleton and its realm host.
    ///
    /// A fresh document has only a document node. The runtime supplies the
    /// element child and body that `document.documentElement` and
    /// `document.body` require (WHATWG HTML §7.3), which no parser in this
    /// tier would otherwise create.
    ///
    /// The returned [`DocumentRef`] shares the tree with the host, so an
    /// embedder can read the document while the realm owns the host.
    ///
    /// # Errors
    /// Returns [`DomError`] when the heap, a node, or a tree operation fails.
    pub fn new() -> Result<(Self, DocumentRef), DomError> {
        let mut document = Document::new()?;
        let root = document.root();
        let html = document.create_element("html")?;
        document.append_child(root, html)?;
        let body = document.create_element("body")?;
        document.append_child(html, body)?;
        let document = Rc::new(RefCell::new(document));
        Ok((
            Self {
                document: Rc::clone(&document),
                focused: None,
                shadow_hosts: HashMap::new(),
            },
            document,
        ))
    }

    fn with<T>(
        &self,
        call: impl FnOnce(&mut Document) -> Result<T, DomError>,
    ) -> Result<T, DomHostError> {
        // Reentrancy is an embedder bug, not a script error: report it instead
        // of panicking the way `borrow_mut` would.
        let mut document = self
            .document
            .try_borrow_mut()
            .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
        call(&mut document).map_err(dom_host_error)
    }

    fn read<T>(
        &self,
        call: impl FnOnce(&Document) -> Result<T, DomError>,
    ) -> Result<T, DomHostError> {
        let document = self
            .document
            .try_borrow()
            .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
        call(&document).map_err(dom_host_error)
    }

    /// Read-only borrow for calls that already report [`DomHostError`].
    fn read_host<T>(
        &self,
        call: impl FnOnce(&Document) -> Result<T, DomHostError>,
    ) -> Result<T, DomHostError> {
        let document = self
            .document
            .try_borrow()
            .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
        call(&document)
    }
}

/// Packs a node slot into the opaque handle the realm stores.
fn pack(slot: NodeSlot) -> u64 {
    (u64::from(slot.generation()) << 32) | u64::from(slot.raw_index())
}

/// Unpacks a handle. A forged handle cannot name another live node because
/// `ae-dom` compares both index and generation.
fn unpack(handle: u64) -> NodeSlot {
    NodeSlot::new(
        u32::try_from(handle & u64::from(u32::MAX)).unwrap_or_default(),
        u32::try_from(handle >> 32).unwrap_or_default(),
    )
}

/// Packs a node slot into the opaque handle the realm stores.
///
/// An embedder that installs this host and keeps the returned [`DocumentRef`]
/// uses this pair to read handles in devtools mappings.
#[must_use]
pub fn node_handle(slot: NodeSlot) -> u64 {
    pack(slot)
}

/// Unpacks a runtime handle into an `ae-dom` slot.
///
/// # Panics
/// Never: the halves always fit a `u32`, and an unknown index is rejected by
/// `ae-dom` when it is dereferenced.
#[must_use]
pub fn node_slot(handle: u64) -> NodeSlot {
    unpack(handle)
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

/// Projects a tree failure onto the realm-facing [`DomHostError`], so an
/// embedder bridge and the realm host report the same DOM exception names.
#[must_use]
pub fn dom_host_error(error: DomError) -> DomHostError {
    match error {
        DomError::TypeMismatch => {
            DomHostError::TypeMismatch("node has the wrong DOM type for this operation".to_owned())
        }
        DomError::NotFound | DomError::InvalidNode => {
            DomHostError::NotFound("node is not in the expected parent".to_owned())
        }
        DomError::InvalidNodeType => {
            DomHostError::InvalidNodeType("the node is not a valid boundary container".to_owned())
        }
        DomError::IndexSize => DomHostError::IndexSize(
            "an offset is past the node or splits a Unicode scalar".to_owned(),
        ),
        DomError::WrongDocument => {
            DomHostError::WrongDocument("the boundary points are in different trees".to_owned())
        }
        DomError::InvalidState => DomHostError::InvalidState(
            "the node's current state cannot accept the operation".to_owned(),
        ),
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

/// Whether `slot` is a focusable area (WHATWG HTML §6.6.2).
///
/// This tier has no layout, so "being rendered" and "not inert" reduce to
/// connectivity: an element can take focus only while it is in the document. The
/// remaining clauses are the click-focusable element set, any element carrying a
/// `tabindex` attribute, and the disabled/`input type=hidden` exclusions. A stale
/// slot is not focusable; focus is a no-op rather than an error.
fn is_focusable(document: &Document, slot: NodeSlot) -> Result<bool, DomError> {
    let Ok(node_type) = document.node_type(slot) else {
        return Ok(false);
    };
    if node_type != 1 || !document.contains(document.root(), slot)? {
        return Ok(false);
    }
    if document.element_namespace(slot)? != Namespace::Html
        || document.attribute(slot, "disabled")?.is_some()
    {
        return Ok(false);
    }
    let name = document.element_local_name(slot)?;
    if name == "input"
        && document
            .attribute(slot, "type")?
            .is_some_and(|kind| kind.eq_ignore_ascii_case("hidden"))
    {
        return Ok(false);
    }
    if matches!(name, "button" | "input" | "select" | "textarea" | "summary") {
        return Ok(true);
    }
    if matches!(name, "a" | "area") && document.attribute(slot, "href")?.is_some() {
        return Ok(true);
    }
    Ok(document.attribute(slot, "tabindex")?.is_some())
}

impl DomHost for RuntimeDomHost {
    fn create_element(&mut self, name: &str) -> Result<u64, DomHostError> {
        self.with(|document| document.create_element(name))
            .map(pack)
    }

    fn create_element_ns(
        &mut self,
        namespace: Option<&str>,
        qualified_name: &str,
    ) -> Result<u64, DomHostError> {
        self.with(|document| document.create_element_ns_uri(namespace, qualified_name))
            .map(pack)
    }

    fn create_text(&mut self, data: &str) -> Result<u64, DomHostError> {
        self.with(|document| document.create_text(data)).map(pack)
    }

    fn create_document_fragment(&mut self) -> Result<u64, DomHostError> {
        self.with(Document::create_document_fragment).map(pack)
    }

    fn create_comment(&mut self, data: &str) -> Result<u64, DomHostError> {
        self.with(|document| document.create_comment(data))
            .map(pack)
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

    fn append_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
        self.with(|document| {
            document
                .append_child(unpack(parent), unpack(child))
                .map(|_| ())
        })
    }

    fn insert_before(
        &mut self,
        parent: u64,
        node: u64,
        child: Option<u64>,
    ) -> Result<u64, DomHostError> {
        self.with(|document| match child {
            Some(child) => document.insert_before(unpack(parent), unpack(node), unpack(child)),
            None => document.append_child(unpack(parent), unpack(node)),
        })
        .map(pack)
    }

    fn replace_child(&mut self, parent: u64, node: u64, child: u64) -> Result<u64, DomHostError> {
        self.with(|document| {
            document
                .replace_child(unpack(parent), unpack(node), unpack(child))
                .map(pack)
        })
    }

    fn clone_node(&mut self, handle: u64, deep: bool) -> Result<u64, DomHostError> {
        self.with(|document| document.clone_node(unpack(handle), deep))
            .map(pack)
    }

    fn doctype(&mut self) -> Result<Option<u64>, DomHostError> {
        self.read(Document::doctype).map(|found| found.map(pack))
    }

    fn contains(&mut self, ancestor: u64, node: u64) -> Result<bool, DomHostError> {
        self.read(|document| document.contains(unpack(ancestor), unpack(node)))
    }

    fn doctype_public_id(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.read(|document| {
            document
                .doctype_public_id(unpack(handle))
                .map(str::to_owned)
        })
    }

    fn doctype_system_id(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.read(|document| {
            document
                .doctype_system_id(unpack(handle))
                .map(str::to_owned)
        })
    }

    fn get_element_by_id(&mut self, id: &str) -> Result<Option<u64>, DomHostError> {
        self.with(|document| document.get_element_by_id(id))
            .map(|found| found.map(pack))
    }

    fn get_element_by_id_in(&mut self, scope: u64, id: &str) -> Result<Option<u64>, DomHostError> {
        self.read_host(|document| {
            selectors::get_element_by_id_in(document, unpack(scope), id)
                .map_err(selector_host_error)
        })
        .map(|found| found.map(pack))
    }

    fn query_selector(&mut self, scope: u64, selector: &str) -> Result<Option<u64>, DomHostError> {
        self.read_host(|document| {
            selectors::query_selector(document, unpack(scope), selector)
                .map_err(selector_host_error)
        })
        .map(|found| found.map(pack))
    }

    fn query_selector_all(&mut self, scope: u64, selector: &str) -> Result<Vec<u64>, DomHostError> {
        self.read_host(|document| {
            selectors::query_selector_all(document, unpack(scope), selector)
                .map_err(selector_host_error)
        })
        .map(|found| found.into_iter().map(pack).collect())
    }

    fn matches_selector(&mut self, element: u64, selector: &str) -> Result<bool, DomHostError> {
        self.read_host(|document| {
            selectors::matches_selector(document, unpack(element), selector)
                .map_err(selector_host_error)
        })
    }

    fn closest(&mut self, element: u64, selector: &str) -> Result<Option<u64>, DomHostError> {
        self.read_host(|document| {
            selectors::closest(document, unpack(element), selector).map_err(selector_host_error)
        })
        .map(|found| found.map(pack))
    }

    fn get_elements_by_tag_name(
        &mut self,
        scope: u64,
        name: &str,
    ) -> Result<Vec<u64>, DomHostError> {
        self.read_host(|document| {
            selectors::get_elements_by_tag_name(document, unpack(scope), name)
                .map_err(selector_host_error)
        })
        .map(|found| found.into_iter().map(pack).collect())
    }

    fn get_elements_by_class_name(
        &mut self,
        scope: u64,
        names: &str,
    ) -> Result<Vec<u64>, DomHostError> {
        self.read_host(|document| {
            selectors::get_elements_by_class_name(document, unpack(scope), names)
                .map_err(selector_host_error)
        })
        .map(|found| found.into_iter().map(pack).collect())
    }

    fn set_attribute(&mut self, handle: u64, name: &str, value: &str) -> Result<(), DomHostError> {
        self.with(|document| document.set_attribute(unpack(handle), name, value))
    }

    fn set_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        qualified_name: &str,
        value: &str,
    ) -> Result<(), DomHostError> {
        self.with(|document| {
            document.set_attribute_ns(unpack(handle), namespace, qualified_name, value)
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
        self.with(|document| {
            document
                .attribute(unpack(handle), name)
                .map(|value| value.map(str::to_owned))
        })
    }

    fn get_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Result<Option<String>, DomHostError> {
        self.read(|document| {
            document
                .get_attribute_ns(unpack(handle), namespace, local_name)
                .map(|value| value.map(str::to_owned))
        })
    }

    fn remove_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Result<(), DomHostError> {
        self.with(|document| document.remove_attribute_ns(unpack(handle), namespace, local_name))
    }

    fn remove_attribute(&mut self, handle: u64, name: &str) -> Result<(), DomHostError> {
        self.with(|document| document.remove_attribute(unpack(handle), name))
    }

    fn attribute_names(&mut self, handle: u64) -> Result<Vec<String>, DomHostError> {
        self.read(|document| document.attribute_names(unpack(handle)))
    }

    fn attribute_names_ns(&mut self, handle: u64) -> Result<Vec<AttributeName>, DomHostError> {
        self.read(|document| {
            document
                .attribute_pairs_ns(unpack(handle))
                .map(|attributes| {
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
        self.read(|document| {
            document
                .element_local_name(unpack(handle))
                .map(str::to_owned)
        })
    }

    fn namespace_uri(&mut self, handle: u64) -> Result<Option<String>, DomHostError> {
        self.read(|document| {
            document
                .element_namespace_uri(unpack(handle))
                .map(|namespace| namespace.map(str::to_owned))
        })
    }

    fn prefix(&mut self, handle: u64) -> Result<Option<String>, DomHostError> {
        self.read(|document| {
            document
                .element_prefix(unpack(handle))
                .map(|prefix| prefix.map(str::to_owned))
        })
    }

    fn inner_html(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.read(|document| document.inner_html(unpack(handle)))
    }

    fn set_inner_html(&mut self, handle: u64, html: &str) -> Result<(), DomHostError> {
        self.with(|document| document.set_inner_html(unpack(handle), html))
    }

    fn outer_html(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.read(|document| document.outer_html(unpack(handle)))
    }

    fn text_content(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.read(|document| document.text_content(unpack(handle)))
    }

    fn set_text_content(&mut self, handle: u64, text: &str) -> Result<(), DomHostError> {
        self.with(|document| document.set_text_content(unpack(handle), text))
    }

    fn remove_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
        self.with(|document| {
            document
                .remove_child(unpack(parent), unpack(child))
                .map(|_| ())
        })
    }

    fn node_type(&mut self, handle: u64) -> Result<u16, DomHostError> {
        self.read(|document| document.node_type(unpack(handle)))
    }

    fn node_name(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.read(|document| document.node_name(unpack(handle)))
    }

    fn handle_of_document(&mut self) -> u64 {
        pack(self.document.borrow().root())
    }

    fn document_element(&mut self) -> Result<Option<u64>, DomHostError> {
        self.read(|document| element_child(document, document.root()))
            .map(|found| found.map(pack))
    }

    fn body(&mut self) -> Result<Option<u64>, DomHostError> {
        self.read(|document| {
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
        })
        .map(|found| found.map(pack))
    }

    fn focused_element(&mut self) -> Result<Option<u64>, DomHostError> {
        let Some(slot) = self.focused else {
            return Ok(None);
        };
        // Focus never survives the focused node leaving the tree (WHATWG HTML
        // §6.6.4, focus fixup), so a slot that no longer names a connected node
        // is a cleared focus rather than a stale `activeElement`.
        let connected = self.read(|document| {
            Ok(document.node_type(slot).is_ok() && document.contains(document.root(), slot)?)
        })?;
        if connected {
            return Ok(Some(pack(slot)));
        }
        self.focused = None;
        Ok(None)
    }

    fn is_focusable(&mut self, handle: u64) -> Result<bool, DomHostError> {
        self.read(|document| is_focusable(document, unpack(handle)))
    }

    fn set_focused_element(&mut self, handle: Option<u64>) -> Result<(), DomHostError> {
        self.focused = handle.map(unpack);
        Ok(())
    }

    fn parent(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        self.read(|document| document.parent(unpack(handle)))
            .map(|found| found.map(pack))
    }

    fn child_nodes(&mut self, handle: u64) -> Result<Vec<u64>, DomHostError> {
        self.read(|document| {
            let parent = unpack(handle);
            let mut children = Vec::new();
            let mut child = document.first_child(parent)?;
            while let Some(node) = child {
                children.push(pack(node));
                child = document.next_sibling(node)?;
            }
            Ok(children)
        })
    }

    fn first_child(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        self.read(|document| document.first_child(unpack(handle)))
            .map(|found| found.map(pack))
    }

    fn next_sibling(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        self.read(|document| document.next_sibling(unpack(handle)))
            .map(|found| found.map(pack))
    }

    // `Range` (WHATWG DOM §5.6). The live-range registry and every algorithm
    // stay in `ae-dom`; this host only packs the opaque handle and forwards the
    // boundary points. `i8` comparison results collapse `Ordering` to the
    // spec's -1/0/1.

    fn create_range(&mut self, document: u64) -> Result<u64, DomHostError> {
        let root = unpack(document);
        self.with(|tree| tree.create_range(root, 0, root, 0))
            .map(LiveRangeId::packed)
    }

    fn range_release(&mut self, range: u64) -> Result<(), DomHostError> {
        self.with(|tree| tree.release_range(range_id(range)))
    }

    fn range_start_container(&mut self, range: u64) -> Result<u64, DomHostError> {
        self.read(|tree| {
            tree.range(range_id(range))
                .map(|value| pack(value.start().node))
        })
    }

    fn range_start_offset(&mut self, range: u64) -> Result<u32, DomHostError> {
        self.read(|tree| {
            tree.range(range_id(range))
                .map(|value| value.start().offset)
        })
    }

    fn range_end_container(&mut self, range: u64) -> Result<u64, DomHostError> {
        self.read(|tree| {
            tree.range(range_id(range))
                .map(|value| pack(value.end().node))
        })
    }

    fn range_end_offset(&mut self, range: u64) -> Result<u32, DomHostError> {
        self.read(|tree| tree.range(range_id(range)).map(|value| value.end().offset))
    }

    fn range_collapsed(&mut self, range: u64) -> Result<bool, DomHostError> {
        self.read(|tree| tree.range(range_id(range)).map(Range::is_collapsed))
    }

    fn range_common_ancestor(&mut self, range: u64) -> Result<u64, DomHostError> {
        self.read(|tree| tree.range_common_ancestor(range_id(range)))
            .map(pack)
    }

    fn range_set_start(&mut self, range: u64, node: u64, offset: u32) -> Result<(), DomHostError> {
        self.with(|tree| tree.range_set_start(range_id(range), unpack(node), offset))
    }

    fn range_set_end(&mut self, range: u64, node: u64, offset: u32) -> Result<(), DomHostError> {
        self.with(|tree| tree.range_set_end(range_id(range), unpack(node), offset))
    }

    fn range_set_start_before(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with(|tree| tree.range_set_start_before(range_id(range), unpack(node)))
    }

    fn range_set_start_after(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with(|tree| tree.range_set_start_after(range_id(range), unpack(node)))
    }

    fn range_set_end_before(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with(|tree| tree.range_set_end_before(range_id(range), unpack(node)))
    }

    fn range_set_end_after(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with(|tree| tree.range_set_end_after(range_id(range), unpack(node)))
    }

    fn range_collapse(&mut self, range: u64, to_start: bool) -> Result<(), DomHostError> {
        let to = if to_start {
            CollapseTo::Start
        } else {
            CollapseTo::End
        };
        self.with(|tree| tree.range_collapse(range_id(range), to))
    }

    fn range_select_node(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with(|tree| tree.range_select_node(range_id(range), unpack(node)))
    }

    fn range_select_node_contents(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with(|tree| tree.range_select_node_contents(range_id(range), unpack(node)))
    }

    fn range_compare_point(
        &mut self,
        range: u64,
        node: u64,
        offset: u32,
    ) -> Result<i8, DomHostError> {
        self.read(|tree| tree.range_compare_point(range_id(range), unpack(node), offset))
            .map(ordering_code)
    }

    fn range_compare_boundary_points(
        &mut self,
        range: u64,
        how: u16,
        source: u64,
    ) -> Result<i8, DomHostError> {
        let how = CompareHow::try_from(how).map_err(dom_host_error)?;
        self.read(|tree| {
            let source = tree.range(range_id(source))?;
            tree.range_compare_boundary_points(range_id(range), how, &source)
        })
        .map(ordering_code)
    }

    fn range_clone_contents(&mut self, range: u64) -> Result<u64, DomHostError> {
        self.with(|tree| tree.range_clone_contents(range_id(range)))
            .map(pack)
    }

    fn range_delete_contents(&mut self, range: u64) -> Result<(), DomHostError> {
        self.with(|tree| tree.range_delete_contents(range_id(range)))
    }

    fn range_extract_contents(&mut self, range: u64) -> Result<u64, DomHostError> {
        self.with(|tree| tree.range_extract_contents(range_id(range)))
            .map(pack)
    }

    fn range_insert_node(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with(|tree| tree.range_insert_node(range_id(range), unpack(node)))
    }

    fn range_surround_contents(&mut self, range: u64, new_parent: u64) -> Result<(), DomHostError> {
        self.with(|tree| tree.range_surround_contents(range_id(range), unpack(new_parent)))
    }

    fn range_to_string(&mut self, range: u64) -> Result<String, DomHostError> {
        self.read(|tree| tree.range_to_string(range_id(range)))
    }

    fn range_is_point_in_range(
        &mut self,
        range: u64,
        node: u64,
        offset: u32,
    ) -> Result<bool, DomHostError> {
        self.read(|tree| tree.range_is_point_in_range(range_id(range), unpack(node), offset))
    }

    fn range_intersects_node(&mut self, range: u64, node: u64) -> Result<bool, DomHostError> {
        self.read(|tree| tree.range_intersects_node(range_id(range), unpack(node)))
    }

    fn range_clone(&mut self, range: u64) -> Result<u64, DomHostError> {
        self.with(|tree| tree.range_clone(range_id(range)))
            .map(LiveRangeId::packed)
    }

    fn range_detach(&mut self, range: u64) -> Result<(), DomHostError> {
        self.read(|tree| tree.range_detach(range_id(range)))
    }
    fn attach_shadow(
        &mut self,
        host: u64,
        mode: &str,
        delegates_focus: bool,
        slot_assignment: &str,
    ) -> Result<u64, DomHostError> {
        // Spec: WHATWG DOM §4.8. The VM has already rejected an unknown enum
        // value with a `TypeError`, so these conversions only re-check the
        // contract between the two halves.
        let mode = match mode {
            "open" => ShadowRootMode::Open,
            "closed" => ShadowRootMode::Closed,
            other => {
                return Err(DomHostError::TypeMismatch(format!(
                    "unknown shadow root mode '{other}'"
                )));
            }
        };
        let slot_assignment = match slot_assignment {
            "named" => SlotAssignmentMode::Named,
            "manual" => SlotAssignmentMode::Manual,
            other => {
                return Err(DomHostError::TypeMismatch(format!(
                    "unknown slot assignment mode '{other}'"
                )));
            }
        };
        let options = ShadowOptions {
            mode,
            delegates_focus,
            slot_assignment,
            clonable: false,
            serializable: false,
        };
        let root = self.with(|document| document.attach_shadow(unpack(host), options))?;
        self.shadow_hosts.insert(pack(root), host);
        Ok(pack(root))
    }

    fn shadow_root(&mut self, host: u64) -> Result<Option<u64>, DomHostError> {
        self.read(|document| document.shadow_root(unpack(host)))
            .map(|found| found.map(pack))
    }

    fn shadow_root_info(&mut self, root: u64) -> Result<Option<ShadowRootInfo>, DomHostError> {
        let Some(host) = self.shadow_hosts.get(&root).copied() else {
            return Ok(None);
        };
        self.read_host(|document| {
            // A stale handle fails the generation check, and a root whose host
            // slot was reused is no longer a shadow root.
            let options = match document.shadow_options(unpack(root)) {
                Ok(options) => options,
                Err(DomError::TypeMismatch | DomError::InvalidNode) => return Ok(None),
                Err(error) => return Err(dom_host_error(error)),
            };
            Ok(Some(ShadowRootInfo {
                host,
                mode: shadow_mode_name(options.mode).to_owned(),
                slot_assignment: slot_assignment_name(options.slot_assignment).to_owned(),
            }))
        })
    }

    fn shadow_inner_html(&mut self, root: u64) -> Result<String, DomHostError> {
        if !self.shadow_hosts.contains_key(&root) {
            return Err(DomHostError::NotSupported(
                "the node is not a shadow root".to_owned(),
            ));
        }
        // `ae-dom`'s `inner_html` is an element service; the shadow root's
        // children serialize exactly like a fragment's, which `outer_html`
        // implements (WHATWG HTML §13.3).
        self.read(|document| document.outer_html(unpack(root)))
    }

    fn set_shadow_inner_html(&mut self, root: u64, html: &str) -> Result<(), DomHostError> {
        let Some(host) = self.shadow_hosts.get(&root).copied() else {
            return Err(DomHostError::NotSupported(
                "the node is not a shadow root".to_owned(),
            ));
        };
        self.with(|document| {
            let root = unpack(root);
            // Spec: WHATWG HTML §13.2.6, fragment parsing. The shadow root is
            // not an element, so parse into a context element named after the
            // host and move the parsed children into the root.
            let context_name = document.element_local_name(unpack(host))?.to_owned();
            let context = document.create_element(&context_name)?;
            document.set_inner_html(context, html)?;
            while let Some(child) = document.first_child(root)? {
                document.remove_child(root, child)?;
            }
            while let Some(child) = document.first_child(context)? {
                document.append_child(root, child)?;
            }
            Ok(())
        })
    }
}

/// The VM-facing `ShadowRootMode` string.
fn shadow_mode_name(mode: ShadowRootMode) -> &'static str {
    match mode {
        ShadowRootMode::Open => "open",
        ShadowRootMode::Closed => "closed",
    }
}

/// The VM-facing `SlotAssignmentMode` string.
fn slot_assignment_name(mode: SlotAssignmentMode) -> &'static str {
    match mode {
        SlotAssignmentMode::Named => "named",
        SlotAssignmentMode::Manual => "manual",
    }
}

/// Unpacks the opaque live-range handle the VM passes back verbatim.
fn range_id(handle: u64) -> LiveRangeId {
    LiveRangeId::unpacked(handle)
}

/// The spec's -1/0/1 comparison result (WHATWG DOM §5.6).
fn ordering_code(ordering: std::cmp::Ordering) -> i8 {
    match ordering {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// A borrowed runtime document for embedder assertions.
///
/// Held only while the borrower reads the tree; no script runs during that
/// borrow.
pub(crate) fn borrow(document: &DocumentRef) -> Ref<'_, Document> {
    document.borrow()
}

#[cfg(test)]
mod tests {
    use crate::WindowProxy;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    fn window() -> TestResult<WindowProxy> {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        Ok(window)
    }

    /// Spec: WHATWG DOM §4.8, attach a shadow root and the `ShadowRoot` members.
    #[test]
    fn attach_shadow_builds_a_real_shadow_root() -> TestResult {
        let mut window = window()?;
        window.eval(
            "var host = document.createElement('div');
             host.setAttribute('id', 'host');
             document.body.appendChild(host);
             var root = host.attachShadow({ mode: 'open' });",
        )?;
        for (source, expected) in [
            ("root.nodeType", "11"),
            ("root.parentNode", "null"),
            ("root.host === host", "true"),
            ("root.mode", "open"),
            ("root.slotAssignment", "named"),
            ("host.shadowRoot === root", "true"),
            (
                "Object.getPrototypeOf(root) === ShadowRoot.prototype",
                "true",
            ),
            ("root instanceof DocumentFragment", "true"),
            (
                "Object.getPrototypeOf(ShadowRoot.prototype) === DocumentFragment.prototype",
                "true",
            ),
            ("typeof ShadowRoot", "function"),
            ("root.getRootNode() === root", "true"),
            ("root.getRootNode({ composed: true }) === document", "true"),
            ("host.getRootNode() === document", "true"),
        ] {
            assert_eq!(window.eval(source)?.value, expected, "{source}");
        }

        // The embedder sees the same root through the shared document.
        let document = window.document().ok_or("no document")?;
        let host = document
            .get_element_by_id("host")?
            .ok_or("host is not in the document")?;
        let root = document.shadow_root(host)?.ok_or("no open shadow root")?;
        assert_eq!(document.node_type(root)?, 11);
        assert_eq!(document.parent(root)?, None);
        let options = document.shadow_options(root)?;
        assert_eq!(options.mode, ae_dom::ShadowRootMode::Open);
        assert!(!options.delegates_focus);
        Ok(())
    }

    /// Spec: WHATWG DOM §4.8, closed roots. `attachShadow` returns the root, but
    /// `Element.shadowRoot` keeps it hidden.
    #[test]
    fn closed_shadow_root_stays_hidden() -> TestResult {
        let mut window = window()?;
        window.eval(
            "var closedHost = document.createElement('div');
             var closedRoot = closedHost.attachShadow({ mode: 'closed' });
             var other = document.createElement('span');
             var sphere = other.attachShadow({ mode: 'open', delegatesFocus: true, slotAssignment: 'manual' });",
        )?;
        for (source, expected) in [
            ("closedRoot.mode", "closed"),
            ("closedHost.shadowRoot", "null"),
            ("closedRoot.host === closedHost", "true"),
            ("sphere.mode", "open"),
            ("sphere.slotAssignment", "manual"),
            ("other.shadowRoot === sphere", "true"),
        ] {
            assert_eq!(window.eval(source)?.value, expected, "{source}");
        }
        Ok(())
    }

    /// Spec: WHATWG DOM §4.8, attach a shadow root: the host must be a valid
    /// shadow host and may only have one root.
    #[test]
    fn attach_shadow_rejects_invalid_hosts_and_double_attach() -> TestResult {
        let mut window = window()?;
        window.eval(
            "var plain = document.createElement('b');
             var plainError = null;
             try { plain.attachShadow({ mode: 'open' }); } catch (e) { plainError = e; }
             var host = document.createElement('div');
             host.attachShadow({ mode: 'open' });
             var againError = null;
             try { host.attachShadow({ mode: 'open' }); } catch (e) { againError = e; }",
        )?;
        for (source, expected) in [
            ("plainError.name", "NotSupportedError"),
            ("typeof plainError.message", "string"),
            ("againError.name", "NotSupportedError"),
            // A `b` element can never host a tree, so the failure is host-side.
            ("plain.shadowRoot", "null"),
        ] {
            assert_eq!(window.eval(source)?.value, expected, "{source}");
        }
        Ok(())
    }

    /// Spec: WHATWG Web IDL §3.2.4 and §3.2.16, the `ShadowRootInit` dictionary.
    #[test]
    fn attach_shadow_validates_the_init_dictionary() -> TestResult {
        let mut window = window()?;
        window.eval(
            "var element = document.createElement('div');
             function name(fn) { try { fn(); return 'no throw'; } catch (e) { return e.name; } }
             var missing = name(function () { element.attachShadow(); });
             var empty = name(function () { element.attachShadow({}); });
             var wrong = name(function () { element.attachShadow({ mode: 'OPEN' }); });
             var badSlot = name(function () { element.attachShadow({ mode: 'open', slotAssignment: 'auto' }); });
             var notObject = name(function () { element.attachShadow('open'); });",
        )?;
        for (source, expected) in [
            ("missing", "TypeError"),
            ("empty", "TypeError"),
            ("wrong", "TypeError"),
            ("badSlot", "TypeError"),
            ("notObject", "TypeError"),
        ] {
            assert_eq!(window.eval(source)?.value, expected, "{source}");
        }
        Ok(())
    }

    /// Spec: WHATWG DOM §4.8 and WHATWG HTML §13.3, `ShadowRoot.innerHTML`.
    #[test]
    fn shadow_root_inner_html_reads_and_writes_the_root_only() -> TestResult {
        let mut window = window()?;
        window.eval(
            "var host = document.createElement('div');
             document.body.appendChild(host);
             var root = host.attachShadow({ mode: 'open' });
             root.innerHTML = '<span class=\"inside\">hi</span><!--note-->';
             var span = root.querySelector('.inside');
             var text = span.textContent;",
        )?;
        for (source, expected) in [
            ("root.childNodes.length", "2"),
            ("root.firstChild.nodeName", "SPAN"),
            ("text", "hi"),
            (
                "root.innerHTML",
                "<span class=\"inside\">hi</span><!--note-->",
            ),
            // The light tree is untouched.
            ("host.innerHTML", ""),
            ("host.childNodes.length", "0"),
            // Scoped queries stay inside the shadow tree.
            ("document.querySelector('.inside')", "null"),
            ("root.querySelectorAll('span').length", "1"),
            // Replacing the markup drops the previous children.
            (
                "root.innerHTML = '<b>second</b>'; root.querySelector('b').textContent",
                "second",
            ),
            ("root.innerHTML", "<b>second</b>"),
            ("root.textContent", "second"),
            ("span.parentNode", "null"),
        ] {
            assert_eq!(window.eval(source)?.value, expected, "{source}");
        }
        Ok(())
    }

    /// Spec: WHATWG DOM §4.8 and §4.4: children live in the shadow tree, and
    /// `getRootNode` reports the shadow root or, composed, the document.
    #[test]
    fn shadow_children_have_the_root_as_their_root_node() -> TestResult {
        let mut window = window()?;
        window.eval(
            "var host = document.createElement('div');
             host.setAttribute('id', 'host');
             document.body.appendChild(host);
             var root = host.attachShadow({ mode: 'open' });
             var child = document.createElement('p');
             child.textContent = 'inside';
             root.appendChild(child);",
        )?;
        for (source, expected) in [
            ("child.parentNode === root", "true"),
            ("child.getRootNode() === root", "true"),
            ("child.getRootNode({ composed: true }) === document", "true"),
            ("root.getRootNode() === root", "true"),
            ("root.getRootNode({ composed: true }) === document", "true"),
            ("document.getElementById('host') === host", "true"),
            ("document.querySelector('p')", "null"),
            ("root.querySelector('p') === child", "true"),
            ("root.getElementById('host')", "null"),
        ] {
            assert_eq!(window.eval(source)?.value, expected, "{source}");
        }
        Ok(())
    }

    /// Spec: WHATWG HTML §4.4, `Element.slot`. The light child's `slot`
    /// attribute names the shadow `slot` it is distributed into, so the IDL
    /// attribute reflects the content attribute in both directions.
    #[test]
    fn element_slot_reflects_the_content_attribute() -> TestResult {
        let mut window = window()?;
        window.eval(
            "var host = document.createElement('div');
             var child = document.createElement('span');
             host.appendChild(child);
             child.slot = 'title';",
        )?;
        for (source, expected) in [
            ("child.getAttribute('slot')", "title"),
            ("child.slot", "title"),
            ("host.slot", ""),
            ("child.slot = ''; child.hasAttribute('slot')", "false"),
            ("child.slot", ""),
            (
                "child.slot = 'body'; child.outerHTML",
                "<span slot=\"body\"></span>",
            ),
        ] {
            assert_eq!(window.eval(source)?.value, expected, "{source}");
        }
        Ok(())
    }

    /// Spec: WHATWG Web IDL §3.7.3, interface brand checks. A `ShadowRoot`
    /// member on any other node is `Illegal invocation`, and the interface
    /// object has no constructor.
    #[test]
    fn shadow_root_members_brand_their_receiver() -> TestResult {
        let mut window = window()?;
        window.eval(
            "var fragment = document.createDocumentFragment();
             var descriptor = Object.getOwnPropertyDescriptor(ShadowRoot.prototype, 'host');
             function name(fn) { try { fn(); return 'no throw'; } catch (e) { return e.name; } }
             var onFragment = name(function () { descriptor.get.call(fragment); });
             var constructed = name(function () { new ShadowRoot(); });
             var childNodes = name(function () { descriptor.get.call(document.createElement('div')); });",
        )?;
        for (source, expected) in [
            ("onFragment", "TypeError"),
            ("childNodes", "TypeError"),
            ("constructed", "TypeError"),
            (
                "Object.getOwnPropertyDescriptor(ShadowRoot, 'prototype').writable",
                "false",
            ),
            (
                "Object.getPrototypeOf(ShadowRoot) === DocumentFragment",
                "true",
            ),
        ] {
            assert_eq!(window.eval(source)?.value, expected, "{source}");
        }
        Ok(())
    }
}
