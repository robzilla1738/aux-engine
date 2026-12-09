//! Structure-of-arrays document keyed by [`ae_base::NodeSlot`].
//!
//! Spec: WHATWG DOM §4.2 (pre-insert, insert, remove), §4.8 (attach a shadow root),
//! SPEC §9 (one `GC` cell per node, slot returned when the cell is swept).

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use ae_base::{NodeSlot, SlotAllocator};
use ae_gc::{DomNodeCell, GcConfig, GcHeap, Root};
use ae_html::{Namespace, ShadowRootMode, SlotAssignmentMode};

use crate::error::DomError;
use crate::name::{
    ascii_lowercase, valid_attribute_local_name, valid_custom_element_name,
    valid_element_local_name, valid_shadow_host_name,
};
use crate::types::{CustomElementState, ReactionJob, ShadowOptions};

/// Node kind stored in the `SoA` kind column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NodeKind {
    /// Unused row.
    Vacant,
    /// The document.
    Document,
    /// An element.
    Element,
    /// A text node.
    Text,
    /// A document fragment.
    DocumentFragment,
    /// A shadow root. Its parent link stays null; [`Columns::host`] points at the host.
    ShadowRoot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Attr {
    name: String,
    value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShadowData {
    root: NodeSlot,
    mode: ShadowRootMode,
    delegates_focus: bool,
    clonable: bool,
    serializable: bool,
    slot_assignment: SlotAssignmentMode,
}

#[derive(Debug)]
pub(crate) struct Columns {
    pub(crate) generation: Vec<u32>,
    pub(crate) kind: Vec<NodeKind>,
    pub(crate) parent: Vec<Option<NodeSlot>>,
    pub(crate) first_child: Vec<Option<NodeSlot>>,
    pub(crate) last_child: Vec<Option<NodeSlot>>,
    pub(crate) previous: Vec<Option<NodeSlot>>,
    pub(crate) next: Vec<Option<NodeSlot>>,
    pub(crate) namespace: Vec<Option<Namespace>>,
    pub(crate) local_name: Vec<Option<String>>,
    pub(crate) text: Vec<Option<String>>,
    pub(crate) attr_start: Vec<u32>,
    pub(crate) attr_count: Vec<u32>,
    pub(crate) shadow: Vec<Option<ShadowData>>,
    pub(crate) host: Vec<Option<NodeSlot>>,
    pub(crate) ce_state: Vec<CustomElementState>,
    pub(crate) ce_definition: Vec<Option<u32>>,
}

impl Columns {
    fn new() -> Self {
        Self {
            generation: Vec::new(),
            kind: Vec::new(),
            parent: Vec::new(),
            first_child: Vec::new(),
            last_child: Vec::new(),
            previous: Vec::new(),
            next: Vec::new(),
            namespace: Vec::new(),
            local_name: Vec::new(),
            text: Vec::new(),
            attr_start: Vec::new(),
            attr_count: Vec::new(),
            shadow: Vec::new(),
            host: Vec::new(),
            ce_state: Vec::new(),
            ce_definition: Vec::new(),
        }
    }

    fn grow(&mut self, index: usize) -> Result<(), DomError> {
        let Some(len) = index.checked_add(1) else {
            return Err(DomError::Capacity);
        };
        if self.kind.len() >= len {
            return Ok(());
        }
        let extra = len - self.kind.len();
        self.generation.extend(std::iter::repeat_n(0, extra));
        self.kind
            .extend(std::iter::repeat_n(NodeKind::Vacant, extra));
        self.parent.extend(std::iter::repeat_n(None, extra));
        self.first_child.extend(std::iter::repeat_n(None, extra));
        self.last_child.extend(std::iter::repeat_n(None, extra));
        self.previous.extend(std::iter::repeat_n(None, extra));
        self.next.extend(std::iter::repeat_n(None, extra));
        self.namespace.extend(std::iter::repeat_n(None, extra));
        self.local_name.extend(std::iter::repeat_n(None, extra));
        self.text.extend(std::iter::repeat_n(None, extra));
        self.attr_start.extend(std::iter::repeat_n(0, extra));
        self.attr_count.extend(std::iter::repeat_n(0, extra));
        self.shadow.extend(std::iter::repeat_n(None, extra));
        self.host.extend(std::iter::repeat_n(None, extra));
        self.ce_state
            .extend(std::iter::repeat_n(CustomElementState::Uncustomized, extra));
        self.ce_definition.extend(std::iter::repeat_n(None, extra));
        Ok(())
    }

    pub(crate) fn must(&self, slot: NodeSlot) -> Result<usize, DomError> {
        let index = slot.index();
        let generation = self
            .generation
            .get(index)
            .copied()
            .ok_or(DomError::InvalidNode)?;
        if generation != slot.generation() || self.kind.get(index) == Some(&NodeKind::Vacant) {
            return Err(DomError::InvalidNode);
        }
        Ok(index)
    }
}

/// One HTML document.
///
/// The tree is pinned `SoA` columns. Each live node has one [`DomNodeCell`] rooted for
/// the document's lifetime, so a get clones that root instead of allocating another cell.
///
/// Slot distribution and declarative shadow adoption are absent.
/// Popover showing does not move focus. Dialog focusing writes [`Self::focused_element`].
/// Form control state, live ranges, and the document selection live beside the tree.
#[derive(Debug)]
pub struct Document {
    slots: Arc<Mutex<SlotAllocator>>,
    heap: GcHeap,
    pub(crate) columns: Columns,
    pub(crate) attrs: Vec<Attr>,
    pub(crate) definitions: Vec<crate::types::CustomElementDefinition>,
    pub(crate) definitions_by_name: std::collections::HashMap<String, u32>,
    pub(crate) reactions: std::collections::VecDeque<ReactionJob>,
    pub(crate) reaction_log: Vec<crate::types::Reaction>,
    pub(crate) listeners: Vec<Vec<crate::event::Listener>>,
    pub(crate) registrations: Vec<Vec<crate::observe::Registration>>,
    pub(crate) observer_queues: Vec<std::collections::VecDeque<crate::types::MutationRecord>>,
    pub(crate) controls: crate::forms::Controls,
    pub(crate) selection: crate::editing::Selection,
    pub(crate) live_ranges: crate::editing::LiveRangeRegistry,
    pub(crate) popover_showing: Vec<NodeSlot>,
    pub(crate) auto_popovers: Vec<NodeSlot>,
    pub(crate) hint_popovers: Vec<NodeSlot>,
    pub(crate) popover_pending: Vec<crate::popover::PendingToggle>,
    pub(crate) popover_log: Vec<crate::types::PopoverToggle>,
    pub(crate) popover_busy: bool,
    pub(crate) dialog_host: crate::dialog::DialogHost,
    pub(crate) details_host: crate::details::DetailsHost,
    pub(crate) html_hooks: crate::html_steps::HtmlHooks,
    pub(crate) focused_element: Option<NodeSlot>,
    pub(crate) user_activation: bool,
    pub(crate) page_clipboard: String,
    pub(crate) drag: Option<crate::editing::DragState>,
    pub(crate) find_matches: Vec<crate::editing::Range>,
    pub(crate) find_active: Option<u32>,
    pub(crate) find_tasks: Vec<NodeSlot>,
    root_node: NodeSlot,
    wrappers: Vec<Option<Root<DomNodeCell<()>>>>,
}

impl Drop for Document {
    fn drop(&mut self) {
        // Unroot before the heap drops so sweep can return each slot once.
        self.wrappers.clear();
    }
}

impl Document {
    /// Document backed by the small embedder cage.
    ///
    /// # Errors
    /// Returns [`DomError`] when the pinned `WebIDL` snapshot, the cage, or the document
    /// node cannot be created.
    pub fn new() -> Result<Self, DomError> {
        Self::with_config(embedder_cage())
    }

    /// Document backed by `config`. [`GcConfig::default`] is the production 32 GiB cage.
    ///
    /// # Errors
    /// Returns [`DomError`] when the pinned `WebIDL` snapshot, the cage, or the document
    /// node cannot be created.
    pub fn with_config(config: GcConfig) -> Result<Self, DomError> {
        let offset = crate::core_member_offset("Node", "firstChild")?;
        if offset != Some(ae_webidl::SoaField::FirstChild.offset()) {
            return Err(DomError::Bindings(
                "Node.firstChild SoA offset does not match the pinned snapshot".to_owned(),
            ));
        }
        let slots = Arc::new(Mutex::new(SlotAllocator::new()));
        let mut heap = GcHeap::with_config(config)?;
        heap.attach_dom_slot_allocator(Arc::clone(&slots));
        let mut document = Self {
            slots,
            heap,
            columns: Columns::new(),
            attrs: Vec::new(),
            definitions: Vec::new(),
            definitions_by_name: std::collections::HashMap::new(),
            reactions: std::collections::VecDeque::new(),
            reaction_log: Vec::new(),
            listeners: Vec::new(),
            registrations: Vec::new(),
            observer_queues: Vec::new(),
            controls: crate::forms::Controls::default(),
            selection: crate::editing::Selection::default(),
            live_ranges: crate::editing::LiveRangeRegistry::default(),
            popover_showing: Vec::new(),
            auto_popovers: Vec::new(),
            hint_popovers: Vec::new(),
            popover_pending: Vec::new(),
            popover_log: Vec::new(),
            popover_busy: false,
            dialog_host: crate::dialog::DialogHost::default(),
            details_host: crate::details::DetailsHost::default(),
            html_hooks: crate::html_steps::HtmlHooks::default(),
            focused_element: None,
            user_activation: false,
            page_clipboard: String::new(),
            drag: None,
            find_matches: Vec::new(),
            find_active: None,
            find_tasks: Vec::new(),
            root_node: NodeSlot::new(0, 0),
            wrappers: Vec::new(),
        };
        let root = document.create_node(NodeKind::Document)?;
        document.root_node = root;
        Ok(document)
    }

    /// The document node.
    #[must_use]
    pub const fn root(&self) -> NodeSlot {
        self.root_node
    }

    /// Creates an HTML element. The local name is ASCII-lowercased.
    ///
    /// Spec: WHATWG DOM `createElement`, WHATWG HTML create an element.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidCharacter`] when `name` is not a valid element local name,
    /// or a table allocation error.
    pub fn create_element(&mut self, name: &str) -> Result<NodeSlot, DomError> {
        self.create_element_ns(Namespace::Html, &ascii_lowercase(name))
    }

    /// Creates an element in `namespace` without parsing a qualified name.
    ///
    /// HTML names are ASCII-lowercased. Other namespaces keep `name` as the local name.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidCharacter`] when the local name is invalid, or a table
    /// allocation error.
    pub fn create_element_ns(
        &mut self,
        namespace: Namespace,
        name: &str,
    ) -> Result<NodeSlot, DomError> {
        let local = if namespace == Namespace::Html {
            ascii_lowercase(name)
        } else {
            name.to_owned()
        };
        if !valid_element_local_name(&local) {
            return Err(DomError::InvalidCharacter);
        }
        let slot = self.create_node(NodeKind::Element)?;
        let index = self.must(slot)?;
        self.columns.namespace[index] = Some(namespace);
        self.columns.local_name[index] = Some(local.clone());
        if valid_custom_element_name(&local) {
            self.columns.ce_state[index] = CustomElementState::Undefined;
            if self.definitions_by_name.contains_key(&local) {
                self.reactions
                    .push_back(ReactionJob::Upgrade { element: slot });
            }
        }
        Ok(slot)
    }

    /// Creates a text node.
    ///
    /// Spec: WHATWG DOM `createTextNode`.
    ///
    /// # Errors
    /// Returns a table allocation error.
    pub fn create_text(&mut self, data: &str) -> Result<NodeSlot, DomError> {
        let slot = self.create_node(NodeKind::Text)?;
        let index = self.must(slot)?;
        self.columns.text[index] = Some(data.to_owned());
        Ok(slot)
    }

    /// Creates an empty document fragment.
    ///
    /// Spec: WHATWG DOM `createDocumentFragment`.
    ///
    /// # Errors
    /// Returns a table allocation error.
    pub fn create_document_fragment(&mut self) -> Result<NodeSlot, DomError> {
        self.create_node(NodeKind::DocumentFragment)
    }

    /// Data of a text node.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] or [`DomError::TypeMismatch`].
    pub fn text(&self, node: NodeSlot) -> Result<&str, DomError> {
        let index = self.must(node)?;
        if self.columns.kind[index] != NodeKind::Text {
            return Err(DomError::TypeMismatch);
        }
        self.columns.text[index]
            .as_deref()
            .ok_or(DomError::InvalidNode)
    }

    /// `Node.nodeType`, WHATWG DOM §4.4.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale or vacant slot.
    pub fn node_type(&self, node: NodeSlot) -> Result<u16, DomError> {
        let index = self.must(node)?;
        match self.columns.kind[index] {
            NodeKind::Element => Ok(1),
            NodeKind::Text => Ok(3),
            NodeKind::Document => Ok(9),
            NodeKind::DocumentFragment | NodeKind::ShadowRoot => Ok(11),
            NodeKind::Vacant => Err(DomError::InvalidNode),
        }
    }

    /// `Node.nodeName`, WHATWG DOM §4.4. HTML element names are ASCII-uppercase.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot or a missing name.
    pub fn node_name(&self, node: NodeSlot) -> Result<String, DomError> {
        let index = self.must(node)?;
        match self.columns.kind[index] {
            NodeKind::Document => Ok("#document".to_owned()),
            NodeKind::Text => Ok("#text".to_owned()),
            NodeKind::DocumentFragment | NodeKind::ShadowRoot => {
                Ok("#document-fragment".to_owned())
            }
            NodeKind::Element => {
                let name = self.columns.local_name[index]
                    .as_deref()
                    .ok_or(DomError::InvalidNode)?;
                if self.columns.namespace[index] == Some(Namespace::Html) {
                    Ok(name.to_ascii_uppercase())
                } else {
                    Ok(name.to_owned())
                }
            }
            NodeKind::Vacant => Err(DomError::InvalidNode),
        }
    }

    /// `Node.textContent` getter for a document, element, fragment, or text node.
    ///
    /// Spec: WHATWG DOM §4.4. Element and fragment results concatenate light
    /// descendant text nodes in tree order. A document returns the empty string
    /// here; the JavaScript binding substitutes `null`, as the interface
    /// requires, without making this data API nullable.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot or missing text row.
    pub fn text_content(&self, node: NodeSlot) -> Result<String, DomError> {
        let index = self.must(node)?;
        match self.columns.kind[index] {
            NodeKind::Document => Ok(String::new()),
            NodeKind::Text => Ok(self.columns.text[index]
                .clone()
                .ok_or(DomError::InvalidNode)?),
            NodeKind::Element | NodeKind::DocumentFragment | NodeKind::ShadowRoot => {
                let mut text = String::new();
                let mut pending = self.children(node);
                pending.reverse();
                while let Some(current) = pending.pop() {
                    let current_index = self.must(current)?;
                    match self.columns.kind[current_index] {
                        NodeKind::Text => text.push_str(
                            self.columns.text[current_index]
                                .as_deref()
                                .ok_or(DomError::InvalidNode)?,
                        ),
                        NodeKind::Element | NodeKind::DocumentFragment | NodeKind::ShadowRoot => {
                            let mut children = self.children(current);
                            children.reverse();
                            pending.extend(children);
                        }
                        NodeKind::Document | NodeKind::Vacant => {}
                    }
                }
                Ok(text)
            }
            NodeKind::Vacant => Err(DomError::InvalidNode),
        }
    }

    /// `Node.textContent` setter.
    ///
    /// Spec: WHATWG DOM §4.4. A document is a no-op. A text node is wholly
    /// replaced through [`Document::replace_data`], so character-data mutation
    /// records and live range boundaries stay consistent. An element or
    /// fragment replaces its children with one text node, or none when `text`
    /// is empty.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot, or a tree mutation error.
    pub fn set_text_content(&mut self, node: NodeSlot, text: &str) -> Result<(), DomError> {
        let index = self.must(node)?;
        match self.columns.kind[index] {
            NodeKind::Document => Ok(()),
            NodeKind::Text => {
                let length = self.node_length(node)?;
                self.replace_data(node, 0, length, text)
            }
            NodeKind::Element | NodeKind::DocumentFragment | NodeKind::ShadowRoot => {
                while let Some(child) = self.first_child(node)? {
                    self.remove_child(node, child)?;
                }
                if !text.is_empty() {
                    let child = self.create_text(text)?;
                    self.append_child(node, child)?;
                }
                Ok(())
            }
            NodeKind::Vacant => Err(DomError::InvalidNode),
        }
    }

    /// First element in tree order whose `id` attribute equals `id`.
    ///
    /// Spec: WHATWG DOM §4.5 `getElementById`. Only the document's light
    /// descendants are searched; shadow trees are separate trees and are not
    /// entered.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] when a traversed slot is stale.
    pub fn get_element_by_id(&self, id: &str) -> Result<Option<NodeSlot>, DomError> {
        let mut pending = vec![self.root_node];
        while let Some(node) = pending.pop() {
            let index = self.must(node)?;
            if self.columns.kind[index] == NodeKind::Element
                && self.attribute_at(index, "id") == Some(id)
            {
                return Ok(Some(node));
            }
            let mut children = self.children(node);
            children.reverse();
            pending.extend(children);
        }
        Ok(None)
    }

    /// A node's length: UTF-16 code units in character data, or the child count.
    ///
    /// Spec: WHATWG DOM §4.2, node length. This is the upper bound for a boundary
    /// point anchored on `node`.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot, [`DomError::Capacity`]
    /// when the child count does not fit in `u32`, or an encoding error when the
    /// stored text is not valid UTF-8.
    pub fn node_length(&self, node: NodeSlot) -> Result<u32, DomError> {
        let index = self.must(node)?;
        if self.columns.kind[index] == NodeKind::Text {
            let data = self.columns.text[index]
                .as_deref()
                .ok_or(DomError::InvalidNode)?;
            return crate::editing::unit_len(data);
        }
        u32::try_from(self.children(node).len()).map_err(|_| DomError::Capacity)
    }

    /// Clones `node`, optionally including its subtree.
    ///
    /// Spec: WHATWG DOM §4.2.2, clone a node. Element attributes, namespace,
    /// local name, text data, and custom element state and definition are copied.
    /// Shadow roots are not cloned (spec throws `NotSupportedError`), and a
    /// document is not clonable while this value owns one `GC` heap per document.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot, [`DomError::NotSupported`]
    /// for a document or shadow root, or a table allocation error.
    pub fn clone_node(&mut self, node: NodeSlot, subtree: bool) -> Result<NodeSlot, DomError> {
        let index = self.must(node)?;
        let clone = match self.columns.kind[index] {
            NodeKind::Text => {
                let data = self.columns.text[index]
                    .clone()
                    .ok_or(DomError::InvalidNode)?;
                self.create_text(&data)?
            }
            NodeKind::Element => {
                let namespace = self.columns.namespace[index].ok_or(DomError::InvalidNode)?;
                let name = self.columns.local_name[index]
                    .clone()
                    .ok_or(DomError::InvalidNode)?;
                let clone = self.create_node(NodeKind::Element)?;
                let clone_index = self.must(clone)?;
                self.columns.namespace[clone_index] = Some(namespace);
                self.columns.local_name[clone_index] = Some(name);
                self.columns.ce_state[clone_index] = self.columns.ce_state[index];
                self.columns.ce_definition[clone_index] = self.columns.ce_definition[index];
                self.copy_attributes(index, clone_index)?;
                clone
            }
            NodeKind::DocumentFragment => self.create_document_fragment()?,
            NodeKind::Document | NodeKind::ShadowRoot | NodeKind::Vacant => {
                return Err(DomError::NotSupported);
            }
        };
        if subtree {
            for child in self.children(node) {
                let child_clone = self.clone_node(child, true)?;
                self.append_child(clone, child_clone)?;
            }
        }
        Ok(clone)
    }

    /// Parent, or `None` when the node is disconnected. A shadow root's parent is `None`.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot.
    pub fn parent(&self, node: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        let index = self.must(node)?;
        Ok(self.columns.parent[index])
    }

    /// First child.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot.
    pub fn first_child(&self, node: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        let index = self.must(node)?;
        Ok(self.columns.first_child[index])
    }

    /// Last child.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot.
    pub fn last_child(&self, node: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        let index = self.must(node)?;
        Ok(self.columns.last_child[index])
    }

    /// Previous sibling.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot.
    pub fn previous_sibling(&self, node: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        let index = self.must(node)?;
        Ok(self.columns.previous[index])
    }

    /// Next sibling.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot.
    pub fn next_sibling(&self, node: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        let index = self.must(node)?;
        Ok(self.columns.next[index])
    }

    /// Appends `node` to `parent`.
    ///
    /// Spec: WHATWG DOM §4.2.3, append.
    ///
    /// # Errors
    /// Returns the pre-insert validity error, or a custom-element bookkeeping error.
    pub fn append_child(&mut self, parent: NodeSlot, node: NodeSlot) -> Result<NodeSlot, DomError> {
        self.pre_insert(parent, node, None)
    }

    /// Inserts `node` into `parent` before `child`.
    ///
    /// Spec: WHATWG DOM §4.2.3, pre-insert.
    ///
    /// # Errors
    /// Returns [`DomError::NotFound`] when `child` is not a child of `parent`, or another
    /// pre-insert validity error.
    pub fn insert_before(
        &mut self,
        parent: NodeSlot,
        node: NodeSlot,
        child: NodeSlot,
    ) -> Result<NodeSlot, DomError> {
        self.pre_insert(parent, node, Some(child))
    }

    /// Removes `child` from `parent`.
    ///
    /// Spec: WHATWG DOM §4.2.3, pre-remove.
    ///
    /// # Errors
    /// Returns [`DomError::NotFound`] when `child`'s parent is not `parent`.
    pub fn remove_child(
        &mut self,
        parent: NodeSlot,
        child: NodeSlot,
    ) -> Result<NodeSlot, DomError> {
        self.must(parent)?;
        let child_index = self.must(child)?;
        if self.columns.parent[child_index] != Some(parent) {
            return Err(DomError::NotFound);
        }
        self.remove_node(child, false)?;
        Ok(child)
    }

    /// Sets an unnamespaced attribute. HTML elements store an ASCII-lowercase name.
    ///
    /// Spec: WHATWG DOM set an attribute, queue an attribute mutation record.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidCharacter`] for an invalid attribute name, or
    /// [`DomError::TypeMismatch`] when `element` is not an element.
    pub fn set_attribute(
        &mut self,
        element: NodeSlot,
        name: &str,
        value: &str,
    ) -> Result<(), DomError> {
        let index = self.require_element(element)?;
        let stored = self.attribute_name(index, name)?;
        let old = self.attribute_at(index, &stored).map(str::to_owned);
        if old.as_deref() == Some(value) {
            return Ok(());
        }
        self.write_attribute(index, &stored, value)?;
        self.queue_attribute(element, &stored, old.clone());
        self.note_attribute(element, &stored, old.clone(), Some(value.to_owned()));
        self.forms_attribute_changed(element, &stored, old.as_deref(), Some(value))?;
        if stored == "popover" {
            self.popover_attribute_changed(element, old.as_deref(), Some(value))?;
        }
        if stored == "open" {
            self.dialog_open_attribute_changed(element, old.as_deref(), Some(value))?;
        }
        if stored == "open" || stored == "name" {
            self.details_attribute_changed(element, &stored, old.as_deref(), Some(value))?;
        }
        self.html_attribute_changed(element, &stored, old.as_deref(), Some(value))?;
        Ok(())
    }

    /// Removes an unnamespaced attribute. Missing names are a no-op.
    ///
    /// Spec: WHATWG DOM remove an attribute.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidCharacter`] or [`DomError::TypeMismatch`].
    pub fn remove_attribute(&mut self, element: NodeSlot, name: &str) -> Result<(), DomError> {
        let index = self.require_element(element)?;
        let stored = self.attribute_name(index, name)?;
        let Some(old) = self.take_attribute(index, &stored)? else {
            return Ok(());
        };
        self.queue_attribute(element, &stored, Some(old.clone()));
        self.note_attribute(element, &stored, Some(old.clone()), None);
        self.forms_attribute_changed(element, &stored, Some(&old), None)?;
        if stored == "popover" {
            self.popover_attribute_changed(element, Some(&old), None)?;
        }
        if stored == "open" {
            self.dialog_open_attribute_changed(element, Some(&old), None)?;
        }
        if stored == "open" || stored == "name" {
            self.details_attribute_changed(element, &stored, Some(&old), None)?;
        }
        self.html_attribute_changed(element, &stored, Some(&old), None)?;
        Ok(())
    }

    /// Attribute value, if present.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidCharacter`] or [`DomError::TypeMismatch`].
    pub fn attribute(&self, element: NodeSlot, name: &str) -> Result<Option<&str>, DomError> {
        let index = self.require_element(element)?;
        let stored = self.attribute_name(index, name)?;
        Ok(self.attribute_at(index, &stored))
    }

    /// Attaches a shadow root and returns it. Closed roots are returned here and hidden
    /// from [`Self::shadow_root`].
    ///
    /// Spec: WHATWG DOM §4.8, attach a shadow root. No slot is distributed and focus is
    /// not delegated. `delegatesFocus`, `clonable`, `serializable`, and `slotAssignment`
    /// are stored on the root.
    ///
    /// # Errors
    /// Returns [`DomError::NotSupported`] when the host cannot accept a shadow root.
    pub fn attach_shadow(
        &mut self,
        host: NodeSlot,
        options: ShadowOptions,
    ) -> Result<NodeSlot, DomError> {
        let index = self.require_element(host)?;
        if self.columns.namespace[index] != Some(Namespace::Html) {
            return Err(DomError::NotSupported);
        }
        let name = self.columns.local_name[index]
            .clone()
            .ok_or(DomError::InvalidNode)?;
        if !valid_shadow_host_name(&name) {
            return Err(DomError::NotSupported);
        }
        if valid_custom_element_name(&name) && self.definition_disables_shadow(&name)? {
            return Err(DomError::NotSupported);
        }
        if self.columns.shadow[index].is_some() {
            return Err(DomError::NotSupported);
        }
        let root = self.create_node(NodeKind::ShadowRoot)?;
        let root_index = self.must(root)?;
        self.columns.host[root_index] = Some(host);
        self.columns.shadow[index] = Some(ShadowData {
            root,
            mode: options.mode,
            delegates_focus: options.delegates_focus,
            clonable: options.clonable,
            serializable: options.serializable,
            slot_assignment: options.slot_assignment,
        });
        Ok(root)
    }

    /// Open shadow root of `host`, or `None` when the host has no root or the root is closed.
    ///
    /// Spec: WHATWG DOM `shadowRoot` getter.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `host` is not an element.
    pub fn shadow_root(&self, host: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        let index = self.require_element(host)?;
        Ok(match self.columns.shadow[index].as_ref() {
            Some(shadow) if shadow.mode == ShadowRootMode::Open => Some(shadow.root),
            _ => None,
        })
    }

    /// Options stored for a shadow root, including a closed root.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `root` is not a shadow root.
    pub fn shadow_options(&self, root: NodeSlot) -> Result<ShadowOptions, DomError> {
        let index = self.must(root)?;
        if self.columns.kind[index] != NodeKind::ShadowRoot {
            return Err(DomError::TypeMismatch);
        }
        let host = self.columns.host[index].ok_or(DomError::InvalidNode)?;
        let host_index = self.must(host)?;
        let data = self.columns.shadow[host_index]
            .as_ref()
            .ok_or(DomError::InvalidNode)?;
        if data.root != root {
            return Err(DomError::InvalidNode);
        }
        Ok(ShadowOptions {
            mode: data.mode,
            delegates_focus: data.delegates_focus,
            slot_assignment: data.slot_assignment,
            clonable: data.clonable,
            serializable: data.serializable,
        })
    }

    /// Clones the one JavaScript wrapper rooted for `node`.
    ///
    /// The wrapper lives on this document's heap, not in an `ae-js-vm` realm. The realm
    /// heap is private, so DOM cells are not JavaScript objects inside the VM.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] or a `GC` root error.
    pub fn js_object(&self, node: NodeSlot) -> Result<Root<DomNodeCell<()>>, DomError> {
        let index = self.must(node)?;
        self.wrappers
            .get(index)
            .and_then(Option::as_ref)
            .ok_or(DomError::InvalidNode)?
            .try_clone()
            .map_err(DomError::from)
    }

    /// Live `GC` cells. One live node accounts for one cell.
    #[must_use]
    pub fn js_object_count(&self) -> usize {
        self.heap.stats().live_cells
    }

    /// Minor collection. Roots stay valid; compressed addresses may move.
    ///
    /// # Errors
    /// Returns a `GC` error from the collector.
    pub fn collect_minor(&mut self) -> Result<(), DomError> {
        self.heap
            .collect_minor()
            .map(|_| ())
            .map_err(DomError::from)
    }

    pub(crate) fn must(&self, slot: NodeSlot) -> Result<usize, DomError> {
        self.columns.must(slot)
    }

    pub(crate) fn children(&self, parent: NodeSlot) -> Vec<NodeSlot> {
        let Ok(index) = self.must(parent) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut cursor = self.columns.first_child[index];
        let limit = self.columns.kind.len();
        while let Some(child) = cursor {
            if out.len() >= limit {
                break;
            }
            let Ok(child_index) = self.must(child) else {
                break;
            };
            out.push(child);
            cursor = self.columns.next[child_index];
        }
        out
    }

    pub(crate) fn is_connected(&self, node: NodeSlot) -> Result<bool, DomError> {
        let root = self.shadow_including_root(node)?;
        let index = self.must(root)?;
        Ok(self.columns.kind[index] == NodeKind::Document)
    }

    pub(crate) fn attached_shadow(&self, index: usize) -> Option<NodeSlot> {
        self.columns
            .shadow
            .get(index)
            .and_then(|shadow| shadow.as_ref().map(|data| data.root))
    }

    pub(crate) fn inclusive_shadow(&self, start: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
        self.must(start)?;
        let mut ordered = Vec::new();
        let mut stack = vec![start];
        let mut seen = HashSet::new();
        let limit = self.columns.kind.len().saturating_add(1);
        while let Some(node) = stack.pop() {
            if ordered.len() > limit || !seen.insert(node) {
                continue;
            }
            let Ok(index) = self.must(node) else {
                continue;
            };
            ordered.push(node);
            let mut child_nodes = self.children(node);
            child_nodes.reverse();
            stack.extend(child_nodes);
            if let Some(shadow) = self.attached_shadow(index) {
                stack.push(shadow);
            }
        }
        Ok(ordered)
    }

    pub(crate) fn shadow_descendants(&self, start: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
        let mut nodes = self.inclusive_shadow(start)?;
        if nodes.first() == Some(&start) {
            nodes.remove(0);
        }
        Ok(nodes)
    }

    pub(crate) fn tree_root(&self, mut node: NodeSlot) -> Result<NodeSlot, DomError> {
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            let index = self.must(node)?;
            if let Some(parent) = self.columns.parent[index] {
                node = parent;
                continue;
            }
            return Ok(node);
        }
        Err(DomError::InvalidNode)
    }

    pub(crate) fn shadow_chain_contains(
        &self,
        ancestor: NodeSlot,
        mut node: NodeSlot,
    ) -> Result<bool, DomError> {
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            if node == ancestor {
                return Ok(true);
            }
            let index = self.must(node)?;
            if let Some(parent) = self.columns.parent[index] {
                node = parent;
                continue;
            }
            if self.columns.kind[index] == NodeKind::ShadowRoot
                && let Some(host) = self.columns.host[index]
            {
                node = host;
                continue;
            }
            return Ok(false);
        }
        Err(DomError::InvalidNode)
    }

    fn create_node(&mut self, kind: NodeKind) -> Result<NodeSlot, DomError> {
        let slot = {
            let mut allocator = self.slots.lock().map_err(|_| DomError::Poisoned)?;
            allocator.allocate()?
        };
        if let Err(error) = self.finish_node(slot, kind) {
            let _ = self.heap.collect_minor();
            if let Ok(mut allocator) = self.slots.lock()
                && allocator.is_live(slot)
            {
                allocator.release(slot);
            }
            return Err(error);
        }
        Ok(slot)
    }

    fn finish_node(&mut self, slot: NodeSlot, kind: NodeKind) -> Result<(), DomError> {
        let index = slot.index();
        self.columns.grow(index)?;
        self.grow_side_tables(index)?;
        let root = self.heap.mutate(|mut scope| {
            let cell = GcHeap::alloc_dom_node(&mut scope, slot, ())?;
            scope.root(cell)
        })?;
        self.columns.generation[index] = slot.generation();
        self.columns.kind[index] = kind;
        self.wrappers[index] = Some(root);
        Ok(())
    }

    fn grow_side_tables(&mut self, index: usize) -> Result<(), DomError> {
        let Some(len) = index.checked_add(1) else {
            return Err(DomError::Capacity);
        };
        if self.listeners.len() < len {
            self.listeners.resize_with(len, Vec::new);
        }
        if self.registrations.len() < len {
            self.registrations.resize_with(len, Vec::new);
        }
        if self.wrappers.len() < len {
            self.wrappers.resize_with(len, || None);
        }
        Ok(())
    }

    fn pre_insert(
        &mut self,
        parent: NodeSlot,
        node: NodeSlot,
        child: Option<NodeSlot>,
    ) -> Result<NodeSlot, DomError> {
        self.ensure_pre_insert(parent, node, child)?;
        let reference = if child == Some(node) {
            let index = self.must(node)?;
            self.columns.next[index]
        } else {
            child
        };
        self.insert_node(node, parent, reference, false)?;
        Ok(node)
    }

    pub(crate) fn ensure_pre_insert(
        &self,
        parent: NodeSlot,
        node: NodeSlot,
        child: Option<NodeSlot>,
    ) -> Result<(), DomError> {
        let parent_index = self.must(parent)?;
        let node_index = self.must(node)?;
        let parent_kind = self.columns.kind[parent_index];
        if !is_parent_kind(parent_kind) {
            return Err(DomError::HierarchyRequest);
        }
        if self.shadow_chain_contains(node, parent)? {
            return Err(DomError::HierarchyRequest);
        }
        if let Some(child) = child {
            let child_index = self.must(child)?;
            if self.columns.parent[child_index] != Some(parent) {
                return Err(DomError::NotFound);
            }
        }
        let node_kind = self.columns.kind[node_index];
        if !matches!(
            node_kind,
            NodeKind::DocumentFragment | NodeKind::Element | NodeKind::Text
        ) {
            return Err(DomError::HierarchyRequest);
        }
        if parent_kind != NodeKind::Document {
            return Ok(());
        }
        match node_kind {
            NodeKind::Text => Err(DomError::HierarchyRequest),
            NodeKind::DocumentFragment => self.ensure_fragment_document(parent, node),
            NodeKind::Element if self.has_element_child(parent) => Err(DomError::HierarchyRequest),
            NodeKind::Element => Ok(()),
            NodeKind::Document | NodeKind::ShadowRoot | NodeKind::Vacant => {
                Err(DomError::HierarchyRequest)
            }
        }
    }

    fn ensure_fragment_document(
        &self,
        parent: NodeSlot,
        fragment: NodeSlot,
    ) -> Result<(), DomError> {
        let children = self.children(fragment);
        let mut elements = 0;
        let mut texts = 0;
        for child in &children {
            match self.columns.kind[child.index()] {
                NodeKind::Element => elements += 1,
                NodeKind::Text => texts += 1,
                NodeKind::Document
                | NodeKind::DocumentFragment
                | NodeKind::ShadowRoot
                | NodeKind::Vacant => {}
            }
        }
        if elements > 1 || texts > 0 {
            return Err(DomError::HierarchyRequest);
        }
        if elements == 1 && self.has_element_child(parent) {
            return Err(DomError::HierarchyRequest);
        }
        Ok(())
    }

    fn has_element_child(&self, parent: NodeSlot) -> bool {
        self.children(parent).into_iter().any(|child| {
            self.must(child)
                .is_ok_and(|index| self.columns.kind[index] == NodeKind::Element)
        })
    }

    /// Spec: WHATWG DOM §4.2.3, insert. Doctypes and slot assignment are absent.
    fn insert_node(
        &mut self,
        node: NodeSlot,
        parent: NodeSlot,
        child: Option<NodeSlot>,
        suppress: bool,
    ) -> Result<(), DomError> {
        let nodes = if self
            .must(node)
            .is_ok_and(|index| self.columns.kind[index] == NodeKind::DocumentFragment)
        {
            self.children(node)
        } else {
            vec![node]
        };
        if nodes.is_empty() {
            return Ok(());
        }
        let fragment = self
            .must(node)
            .is_ok_and(|index| self.columns.kind[index] == NodeKind::DocumentFragment);
        if fragment {
            for child_node in &nodes {
                self.remove_node(*child_node, true)?;
            }
            self.queue_child_list(node, &[], &nodes, None, None);
        }
        self.live_range_pre_insert(parent, child, nodes.len())?;
        let previous = if let Some(reference) = child {
            let index = self.must(reference)?;
            self.columns.previous[index]
        } else {
            let index = self.must(parent)?;
            self.columns.last_child[index]
        };
        for inserted in nodes.clone() {
            let inserted_index = self.must(inserted)?;
            if self.columns.parent[inserted_index].is_some() {
                self.remove_node(inserted, true)?;
            }
            self.link(parent, inserted, child)?;
            self.on_inserted(inserted)?;
            self.forms_inserted(inserted)?;
        }
        if !suppress {
            self.queue_child_list(parent, &nodes, &[], previous, child);
        }
        Ok(())
    }

    /// Spec: WHATWG DOM §4.2.3, remove.
    pub(crate) fn remove_node(&mut self, node: NodeSlot, suppress: bool) -> Result<(), DomError> {
        let index = self.must(node)?;
        let parent = self.columns.parent[index].ok_or(DomError::NotFound)?;
        let previous = self.columns.previous[index];
        let next = self.columns.next[index];
        let parent_connected = self.is_connected(parent)?;
        self.live_range_pre_remove(node)?;
        self.unlink(node)?;
        self.on_removed(node, parent_connected)?;
        self.forms_removed(node, parent)?;
        if !suppress {
            self.queue_child_list(parent, &[], &[node], previous, next);
        }
        Ok(())
    }

    fn link(
        &mut self,
        parent: NodeSlot,
        node: NodeSlot,
        child: Option<NodeSlot>,
    ) -> Result<(), DomError> {
        let parent_index = self.must(parent)?;
        let node_index = self.must(node)?;
        self.columns.parent[node_index] = Some(parent);
        if let Some(child) = child {
            let child_index = self.must(child)?;
            let previous = self.columns.previous[child_index];
            self.columns.next[node_index] = Some(child);
            self.columns.previous[node_index] = previous;
            self.columns.previous[child_index] = Some(node);
            if let Some(previous) = previous {
                let previous_index = self.must(previous)?;
                self.columns.next[previous_index] = Some(node);
            } else {
                self.columns.first_child[parent_index] = Some(node);
            }
        } else {
            let last = self.columns.last_child[parent_index];
            self.columns.next[node_index] = None;
            self.columns.previous[node_index] = last;
            if let Some(last) = last {
                let last_index = self.must(last)?;
                self.columns.next[last_index] = Some(node);
            } else {
                self.columns.first_child[parent_index] = Some(node);
            }
            self.columns.last_child[parent_index] = Some(node);
        }
        Ok(())
    }

    fn unlink(&mut self, node: NodeSlot) -> Result<(), DomError> {
        let index = self.must(node)?;
        let parent = self.columns.parent[index].take();
        let previous = self.columns.previous[index].take();
        let next = self.columns.next[index].take();
        if let Some(previous) = previous {
            let previous_index = self.must(previous)?;
            self.columns.next[previous_index] = next;
        } else if let Some(parent) = parent {
            let parent_index = self.must(parent)?;
            self.columns.first_child[parent_index] = next;
        }
        if let Some(next) = next {
            let next_index = self.must(next)?;
            self.columns.previous[next_index] = previous;
        } else if let Some(parent) = parent {
            let parent_index = self.must(parent)?;
            self.columns.last_child[parent_index] = previous;
        }
        Ok(())
    }

    fn shadow_including_root(&self, mut node: NodeSlot) -> Result<NodeSlot, DomError> {
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            let index = self.must(node)?;
            if let Some(parent) = self.columns.parent[index] {
                node = parent;
                continue;
            }
            if self.columns.kind[index] == NodeKind::ShadowRoot
                && let Some(host) = self.columns.host[index]
            {
                node = host;
                continue;
            }
            return Ok(node);
        }
        Err(DomError::InvalidNode)
    }

    pub(crate) fn html_local_name(&self, node: NodeSlot) -> Result<Option<&str>, DomError> {
        let index = self.must(node)?;
        if self.columns.kind[index] != NodeKind::Element
            || self.columns.namespace[index] != Some(Namespace::Html)
        {
            return Ok(None);
        }
        Ok(self.columns.local_name[index].as_deref())
    }

    pub(crate) fn node_slot(&self, index: usize) -> Option<NodeSlot> {
        let generation = *self.columns.generation.get(index)?;
        let index = u32::try_from(index).ok()?;
        Some(NodeSlot::new(index, generation))
    }

    pub(crate) fn require_element(&self, element: NodeSlot) -> Result<usize, DomError> {
        let index = self.must(element)?;
        if self.columns.kind[index] != NodeKind::Element {
            return Err(DomError::TypeMismatch);
        }
        Ok(index)
    }

    fn attribute_name(&self, index: usize, name: &str) -> Result<String, DomError> {
        let stored = if self.columns.namespace[index] == Some(Namespace::Html) {
            ascii_lowercase(name)
        } else {
            name.to_owned()
        };
        if !valid_attribute_local_name(&stored) {
            return Err(DomError::InvalidCharacter);
        }
        Ok(stored)
    }

    pub(crate) fn attribute_at(&self, index: usize, name: &str) -> Option<&str> {
        let (start, end) = self.attribute_span(index).ok()?;
        self.attrs
            .get(start..end)?
            .iter()
            .find(|attr| attr.name == name)
            .map(|attr| attr.value.as_str())
    }

    fn attribute_span(&self, index: usize) -> Result<(usize, usize), DomError> {
        let start =
            usize::try_from(self.columns.attr_start[index]).map_err(|_| DomError::Capacity)?;
        let count =
            usize::try_from(self.columns.attr_count[index]).map_err(|_| DomError::Capacity)?;
        let end = start.checked_add(count).ok_or(DomError::Capacity)?;
        if end > self.attrs.len() {
            return Err(DomError::InvalidNode);
        }
        Ok((start, end))
    }

    fn write_attribute(&mut self, index: usize, name: &str, value: &str) -> Result<(), DomError> {
        let (start, end) = self.attribute_span(index)?;
        if let Some(existing) = self
            .attrs
            .get_mut(start..end)
            .and_then(|span| span.iter_mut().find(|attr| attr.name == name))
        {
            value.clone_into(&mut existing.value);
            return Ok(());
        }
        let count = end - start;
        if count == 0 || end == self.attrs.len() {
            if count == 0 {
                self.columns.attr_start[index] =
                    u32::try_from(self.attrs.len()).map_err(|_| DomError::Capacity)?;
            }
            self.attrs.push(Attr {
                name: name.to_owned(),
                value: value.to_owned(),
            });
            self.columns.attr_count[index] = self.columns.attr_count[index]
                .checked_add(1)
                .ok_or(DomError::Capacity)?;
            return Ok(());
        }
        let mut relocated = self.attrs[start..end].to_vec();
        relocated.push(Attr {
            name: name.to_owned(),
            value: value.to_owned(),
        });
        self.store_span(index, relocated)
    }

    /// Copies the attribute span of one element onto another without records.
    fn copy_attributes(&mut self, from: usize, to: usize) -> Result<(), DomError> {
        let (start, end) = self.attribute_span(from)?;
        let span = self
            .attrs
            .get(start..end)
            .ok_or(DomError::InvalidNode)?
            .to_vec();
        for attr in span {
            self.write_attribute(to, &attr.name, &attr.value)?;
        }
        Ok(())
    }

    fn take_attribute(&mut self, index: usize, name: &str) -> Result<Option<String>, DomError> {
        let (start, end) = self.attribute_span(index)?;
        let span = self.attrs[start..end].to_vec();
        let Some(position) = span.iter().position(|attr| attr.name == name) else {
            return Ok(None);
        };
        let old = span[position].value.clone();
        let kept = span
            .into_iter()
            .enumerate()
            .filter(|(offset, _)| *offset != position)
            .map(|(_, attr)| attr)
            .collect();
        self.store_span(index, kept)?;
        Ok(Some(old))
    }

    fn store_span(&mut self, index: usize, span: Vec<Attr>) -> Result<(), DomError> {
        let new_count = u32::try_from(span.len()).map_err(|_| DomError::Capacity)?;
        let new_start = u32::try_from(self.attrs.len()).map_err(|_| DomError::Capacity)?;
        self.attrs.extend(span);
        self.columns.attr_start[index] = new_start;
        self.columns.attr_count[index] = new_count;
        Ok(())
    }

    fn definition_disables_shadow(&self, name: &str) -> Result<bool, DomError> {
        let Some(&identifier) = self.definitions_by_name.get(name) else {
            return Ok(false);
        };
        let index = usize::try_from(identifier).map_err(|_| DomError::Capacity)?;
        Ok(self
            .definitions
            .get(index)
            .is_some_and(|definition| definition.disable_shadow))
    }
}

fn is_parent_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Document | NodeKind::DocumentFragment | NodeKind::Element | NodeKind::ShadowRoot
    )
}

fn embedder_cage() -> GcConfig {
    GcConfig {
        reserved_bytes: 64 * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 2,
    }
}
