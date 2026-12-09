//! Embedder DOM host backed by one [`ae_dom::Document`].
//!
//! Spec: WHATWG DOM §4 and WHATWG HTML §7.3. The runtime owns the document and
//! its HTML skeleton (`html`/`body`); the JavaScript realm receives only opaque
//! `u64` handles. Handles pack a node's index and generation, so a stale slot
//! is rejected by `ae-dom` instead of aliasing a reused row.
//!
//! Selector queries are answered by the [`selectors`] adapter, which projects the tree onto
//! `ae-style`'s `Element` trait and matches with `ae-css` selector lists.

use std::cell::{Ref, RefCell};
use std::rc::Rc;

use ae_base::NodeSlot;
use ae_dom::{CollapseTo, Document, DomError, Range};
use ae_js_vm::{AttributeName, AttributeValue, DomHost, DomHostError, SelectionPoint};

mod selectors;

/// One runtime document shared between the realm host and the embedder.
#[derive(Debug)]
pub(crate) struct RuntimeDomHost {
    document: Rc<RefCell<Document>>,
    /// `true` when the selection's focus precedes its anchor (Selection API
    /// §Definition, "direction"). `ae-dom` stores the range in tree order, so
    /// the direction lives beside it.
    selection_backwards: bool,
}

/// The embedder-visible half of an installed document.
pub(crate) type DocumentRef = Rc<RefCell<Document>>;

impl RuntimeDomHost {
    /// Creates a document with an `<html><body>` skeleton and its realm host.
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
                document: Rc::clone(&document),
                selection_backwards: false,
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
        DomError::IndexSize => DomHostError::IndexSize(
            "the offset is past the node or splits a Unicode scalar".to_owned(),
        ),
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

    fn selection_anchor(&mut self) -> Result<Option<SelectionPoint>, DomHostError> {
        let backwards = self.selection_backwards;
        self.read(|document| {
            Ok(document.selection().range().map(|range| {
                let point = if backwards {
                    range.end()
                } else {
                    range.start()
                };
                SelectionPoint {
                    node: pack(point.node),
                    offset: point.offset,
                }
            }))
        })
    }

    fn selection_focus(&mut self) -> Result<Option<SelectionPoint>, DomHostError> {
        let backwards = self.selection_backwards;
        self.read(|document| {
            Ok(document.selection().range().map(|range| {
                let point = if backwards {
                    range.start()
                } else {
                    range.end()
                };
                SelectionPoint {
                    node: pack(point.node),
                    offset: point.offset,
                }
            }))
        })
    }

    fn selection_range(
        &mut self,
    ) -> Result<Option<(SelectionPoint, SelectionPoint)>, DomHostError> {
        self.read(|document| {
            Ok(document.selection().range().map(|range| {
                (
                    SelectionPoint {
                        node: pack(range.start().node),
                        offset: range.start().offset,
                    },
                    SelectionPoint {
                        node: pack(range.end().node),
                        offset: range.end().offset,
                    },
                )
            }))
        })
    }

    fn selection_is_backwards(&mut self) -> Result<bool, DomHostError> {
        Ok(self.selection_backwards)
    }

    fn set_selection(
        &mut self,
        anchor: SelectionPoint,
        focus: SelectionPoint,
    ) -> Result<(), DomHostError> {
        let anchor_node = unpack(anchor.node);
        let focus_node = unpack(focus.node);
        let ordered = self.with(|document| {
            document.set_selection(anchor_node, anchor.offset, focus_node, focus.offset)?;
            Ok(document.selection().range())
        })?;
        // Selection API §Definition: the anchor is the range's end only when the
        // focus precedes it. A collapsed selection is directionless, which this
        // model reports as forward.
        self.selection_backwards = ordered.is_some_and(|range| {
            !(range.start().node == anchor_node && range.start().offset == anchor.offset)
        });
        Ok(())
    }

    fn clear_selection(&mut self) -> Result<(), DomHostError> {
        self.with(|document| {
            document.clear_selection();
            Ok(())
        })?;
        self.selection_backwards = false;
        Ok(())
    }

    fn collapse_selection(&mut self, to_start: bool) -> Result<(), DomHostError> {
        let to = if to_start {
            CollapseTo::Start
        } else {
            CollapseTo::End
        };
        self.with(|document| document.collapse_selection(to))?;
        self.selection_backwards = false;
        Ok(())
    }

    fn select_all_children(&mut self, node: u64) -> Result<(), DomHostError> {
        let slot = unpack(node);
        self.with(|document| {
            // Selection API §Selection interface: a `CharacterData` node selects
            // its data, every other node selects its child count.
            let length = match document.node_type(slot)? {
                3 | 8 => u32::try_from(document.text_content(slot)?.encode_utf16().count())
                    .map_err(|_| DomError::Capacity)?,
                _ => {
                    let mut length = 0u32;
                    let mut child = document.first_child(slot)?;
                    while let Some(node) = child {
                        length = length.checked_add(1).ok_or(DomError::Capacity)?;
                        child = document.next_sibling(node)?;
                    }
                    length
                }
            };
            document.set_selection(slot, 0, slot, length)
        })?;
        self.selection_backwards = false;
        Ok(())
    }

    fn delete_selection_contents(&mut self) -> Result<(), DomHostError> {
        self.with(Document::delete_selection_contents)
    }

    fn selection_string(&mut self) -> Result<String, DomHostError> {
        self.read(Document::extract_selection)
    }

    fn range_string(
        &mut self,
        start: SelectionPoint,
        end: SelectionPoint,
    ) -> Result<String, DomHostError> {
        self.read(|document| {
            let range = Range::set(
                document,
                unpack(start.node),
                start.offset,
                unpack(end.node),
                end.offset,
            )?;
            range.extract(document)
        })
    }
}

/// A borrowed runtime document for embedder assertions.
///
/// Held only while the borrower reads the tree; no script runs during that
/// borrow.
pub(crate) fn borrow(document: &DocumentRef) -> Ref<'_, Document> {
    document.borrow()
}
