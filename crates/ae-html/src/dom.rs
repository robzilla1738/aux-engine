//! Compact `NodeSlot`-indexed arena DOM for `ae-html`.
//!
//! Maps 1-to-1 to Aux Engine's Dual-Region `SoA` DOM tables in `ae-dom`.
//!
//! Spec: WHATWG DOM §4, WHATWG HTML §13.2.6.

use std::fmt::Write as _;

use ae_base::{Atom, AtomTable, NodeSlot, SlotAllocator};

/// Element namespace in HTML documents.
///
/// Spec: WHATWG Infra §6 (Namespaces).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Namespace {
    /// `http://www.w3.org/1999/xhtml`
    Html,
    /// `http://www.w3.org/2000/svg`
    Svg,
    /// `http://www.w3.org/1998/Math/MathML`
    MathMl,
}

impl Namespace {
    /// Canonical W3C/WHATWG namespace URI.
    #[must_use]
    pub const fn as_uri(self) -> &'static str {
        match self {
            Self::Html => "http://www.w3.org/1999/xhtml",
            Self::Svg => "http://www.w3.org/2000/svg",
            Self::MathMl => "http://www.w3.org/1998/Math/MathML",
        }
    }

    /// Prefix used in `html5lib` tree-construction dumps.
    #[must_use]
    pub const fn html5lib_prefix(self) -> &'static str {
        match self {
            Self::Html => "",
            Self::Svg => "svg ",
            Self::MathMl => "math ",
        }
    }

    /// The namespace named by a canonical namespace URI, if this enum models it.
    ///
    /// The comparison is exact: a URI that differs in case or by a trailing
    /// slash is a different namespace, per WHATWG Infra §6.
    #[must_use]
    pub fn from_uri(uri: &str) -> Option<Self> {
        match uri {
            "http://www.w3.org/1999/xhtml" => Some(Self::Html),
            "http://www.w3.org/2000/svg" => Some(Self::Svg),
            "http://www.w3.org/1998/Math/MathML" => Some(Self::MathMl),
            _ => None,
        }
    }
}

/// Foreign attribute namespace adjustments per WHATWG HTML §13.2.6.5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AttrNamespace {
    /// No namespace (standard HTML or unprefixed foreign attribute).
    #[default]
    None,
    /// `http://www.w3.org/XML/1998/namespace` (`xml:*`).
    Xml,
    /// `http://www.w3.org/2000/xmlns/` (`xmlns`, `xmlns:*`).
    Xmlns,
    /// `http://www.w3.org/1999/xlink` (`xlink:*`).
    XLink,
}

impl AttrNamespace {
    /// Canonical namespace URI, if any.
    #[must_use]
    pub const fn as_uri(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Xml => Some("http://www.w3.org/XML/1998/namespace"),
            Self::Xmlns => Some("http://www.w3.org/2000/xmlns/"),
            Self::XLink => Some("http://www.w3.org/1999/xlink"),
        }
    }

    /// Prefix used in `html5lib` tree-construction dumps.
    #[must_use]
    pub const fn html5lib_prefix(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Xml => "xml ",
            Self::Xmlns => "xmlns ",
            Self::XLink => "xlink ",
        }
    }
}

/// Document quirks mode determined by DOCTYPE token.
///
/// Spec: WHATWG DOM §4.5, WHATWG HTML §13.2.6.4.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QuirksMode {
    /// Standards (no-quirks) mode.
    #[default]
    NoQuirks,
    /// Almost-standards (limited-quirks) mode.
    LimitedQuirks,
    /// Full quirks mode.
    Quirks,
}

/// Declarative Shadow DOM encapsulation mode.
///
/// Spec: WHATWG DOM §4.8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShadowRootMode {
    /// `shadowrootmode="open"`
    Open,
    /// `shadowrootmode="closed"`
    Closed,
}

/// Shadow root slot assignment mode.
///
/// Spec: WHATWG DOM §4.8.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SlotAssignmentMode {
    /// Default automatic name-based slotting.
    #[default]
    Named,
    /// Imperative `HTMLSlotElement.assign()` slotting.
    Manual,
}

/// Declarative Shadow Root metadata attached to a host element.
///
/// Spec: WHATWG HTML §13.2.6.4.7 (`<template shadowrootmode=...>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShadowRootData {
    /// Open or closed shadow root encapsulation.
    pub mode: ShadowRootMode,
    /// Whether `shadowrootdelegatesfocus` was specified.
    pub delegates_focus: bool,
    /// Whether `shadowrootclonable` was specified.
    pub clonable: bool,
    /// Whether `shadowrootserializable` was specified.
    pub serializable: bool,
    /// Slot assignment mode (`named` or `manual`).
    pub slot_assignment: SlotAssignmentMode,
    /// `DocumentFragment` node slot storing the shadow tree children.
    pub root: NodeSlot,
}

/// Interned element attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribute {
    /// Foreign attribute namespace (if adjusted).
    pub namespace: AttrNamespace,
    /// Optional prefix atom (`xml`, `xmlns`, `xlink`).
    pub prefix: Option<Atom>,
    /// Interned attribute local name.
    pub local_name: Atom,
    /// Decoded attribute value.
    pub value: String,
}

/// Element payload stored in [`NodeKind::Element`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElementData {
    /// Element namespace (`Html`, `Svg`, or `MathMl`).
    ///
    /// The HTML tree-construction algorithm has three foreign-content families;
    /// a fragment parsed with an arbitrary namespace context (WHATWG HTML §13.4)
    /// uses the `Svg` family for its non-HTML content, because that family has no
    /// `MathML` integration points. The exact namespace URI of such an element is
    /// recorded in [`Self::namespace_uri`].
    pub namespace: Namespace,
    /// Exact namespace URI for an element created inside an arbitrary-namespace
    /// fragment context, interned in the document's atom table.
    ///
    /// `None` for every element of a document parse and for HTML, SVG, and
    /// `MathML` elements, whose URI is [`Namespace::as_uri`]. The empty string records the
    /// null namespace, which a fragment context may select directly.
    pub namespace_uri: Option<Atom>,
    /// Interned local tag name.
    pub tag: Atom,
    /// Element attributes in insertion order.
    pub attributes: Vec<Attribute>,
    /// Inert document fragment for HTML `<template>` elements.
    pub template_contents: Option<NodeSlot>,
    /// Declarative Shadow Root attached to this element, if any.
    pub shadow_root: Option<ShadowRootData>,
}

/// DOCTYPE node payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctypeData {
    /// DOCTYPE name, if present.
    pub name: Option<String>,
    /// Public identifier, if present.
    pub public_id: Option<String>,
    /// System identifier, if present.
    pub system_id: Option<String>,
}

/// Kind of DOM node in [`HtmlDocument`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    /// Document root node.
    Document,
    /// Document fragment root (used for fragments, `<template>`, and shadow roots).
    DocumentFragment,
    /// `<!DOCTYPE ...>` node.
    Doctype(DoctypeData),
    /// HTML, SVG, or `MathML` element.
    Element(ElementData),
    /// Character data text node.
    Text(String),
    /// HTML comment node.
    Comment(String),
    /// HTML processing-instruction node.
    ProcessingInstruction { target: String, data: String },
}

/// Arena-allocated DOM node linked via [`NodeSlot`] handles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// Generational slot handle for this node.
    pub slot: NodeSlot,
    /// Parent node slot, if attached.
    pub parent: Option<NodeSlot>,
    /// First child node slot.
    pub first_child: Option<NodeSlot>,
    /// Last child node slot.
    pub last_child: Option<NodeSlot>,
    /// Previous sibling node slot.
    pub prev_sibling: Option<NodeSlot>,
    /// Next sibling node slot.
    pub next_sibling: Option<NodeSlot>,
    /// Node payload.
    pub kind: NodeKind,
}

/// Arena-backed HTML DOM tree indexed by [`NodeSlot`].
#[derive(Debug)]
pub struct HtmlDocument {
    slots: SlotAllocator,
    nodes: Vec<Option<Node>>,
    atoms: AtomTable,
    root: NodeSlot,
    quirks_mode: QuirksMode,
    scripting_enabled: bool,
}

impl Default for HtmlDocument {
    fn default() -> Self {
        Self::new()
    }
}

impl HtmlDocument {
    /// Creates an empty HTML document with a root `Document` node.
    #[must_use]
    pub fn new() -> Self {
        Self::with_root_kind(NodeKind::Document, 64)
    }

    /// Creates an empty HTML document fragment with a root `DocumentFragment` node.
    #[must_use]
    pub fn new_fragment() -> Self {
        Self::with_root_kind(NodeKind::DocumentFragment, 64)
    }

    /// Creates an empty HTML document fragment with preallocated node storage.
    #[must_use]
    pub fn new_fragment_with_capacity(capacity: usize) -> Self {
        Self::with_root_kind(NodeKind::DocumentFragment, capacity.max(8))
    }

    fn with_root_kind(root_kind: NodeKind, capacity: usize) -> Self {
        let mut slots = SlotAllocator::new();
        let mut nodes = Vec::with_capacity(capacity);
        let root = if let Ok(slot) = slots.allocate() {
            nodes.push(Some(Node {
                slot,
                parent: None,
                first_child: None,
                last_child: None,
                prev_sibling: None,
                next_sibling: None,
                kind: root_kind,
            }));
            slot
        } else {
            NodeSlot::new(0, 0)
        };
        Self {
            slots,
            nodes,
            atoms: AtomTable::new(),
            root,
            quirks_mode: QuirksMode::NoQuirks,
            scripting_enabled: true,
        }
    }

    /// Root `Document` or `DocumentFragment` slot.
    #[must_use]
    pub const fn root(&self) -> NodeSlot {
        self.root
    }

    /// Current document quirks mode.
    #[must_use]
    pub const fn quirks_mode(&self) -> QuirksMode {
        self.quirks_mode
    }

    /// Updates the document quirks mode.
    pub const fn set_quirks_mode(&mut self, mode: QuirksMode) {
        self.quirks_mode = mode;
    }

    /// Whether scripting was enabled when this document was parsed. This is part of the
    /// serialization context for `<noscript>` raw-text round-tripping.
    #[must_use]
    pub const fn scripting_enabled(&self) -> bool {
        self.scripting_enabled
    }

    /// Records the scripting mode that produced this document.
    pub const fn set_scripting_enabled(&mut self, enabled: bool) {
        self.scripting_enabled = enabled;
    }

    /// Shared string atom table for tags and attributes.
    #[must_use]
    pub const fn atoms(&self) -> &AtomTable {
        &self.atoms
    }

    /// Interns a string into the document's [`AtomTable`].
    pub fn intern(&mut self, value: &str) -> Option<Atom> {
        self.atoms.intern(value).ok()
    }

    /// Resolves an interned [`Atom`] back to its string slice.
    #[must_use]
    pub fn resolve_atom(&self, atom: Atom) -> Option<&str> {
        self.atoms.resolve(atom)
    }

    /// Total number of live nodes in the document arena.
    #[must_use]
    pub const fn node_count(&self) -> usize {
        self.slots.live_count()
    }

    /// Fetches a live node by its [`NodeSlot`].
    #[must_use]
    pub fn node(&self, slot: NodeSlot) -> Option<&Node> {
        if !self.slots.is_live(slot) {
            return None;
        }
        self.nodes.get(slot.index()).and_then(Option::as_ref)
    }

    /// Mutably fetches a live node by its [`NodeSlot`].
    pub fn node_mut(&mut self, slot: NodeSlot) -> Option<&mut Node> {
        if !self.slots.is_live(slot) {
            return None;
        }
        self.nodes.get_mut(slot.index()).and_then(Option::as_mut)
    }

    fn alloc_node(&mut self, kind: NodeKind) -> Option<NodeSlot> {
        let slot = self.slots.allocate().ok()?;
        let idx = slot.index();
        let node = Node {
            slot,
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
            kind,
        };
        if idx == self.nodes.len() {
            self.nodes.push(Some(node));
        } else if let Some(cell) = self.nodes.get_mut(idx) {
            *cell = Some(node);
        }
        Some(slot)
    }

    /// Allocates a detached `DocumentFragment` node.
    pub fn create_fragment(&mut self) -> Option<NodeSlot> {
        self.alloc_node(NodeKind::DocumentFragment)
    }

    /// Allocates a detached `Doctype` node.
    pub fn create_doctype(
        &mut self,
        name: Option<String>,
        public_id: Option<String>,
        system_id: Option<String>,
    ) -> Option<NodeSlot> {
        self.alloc_node(NodeKind::Doctype(DoctypeData {
            name,
            public_id,
            system_id,
        }))
    }

    /// Allocates a detached `Element` node.
    pub fn create_element(
        &mut self,
        namespace: Namespace,
        tag_name: &str,
        attributes: Vec<Attribute>,
    ) -> Option<NodeSlot> {
        let tag = self.intern(tag_name)?;
        let template_contents = if namespace == Namespace::Html && tag_name == "template" {
            self.create_fragment()
        } else {
            None
        };
        self.alloc_node(NodeKind::Element(ElementData {
            namespace,
            namespace_uri: None,
            tag,
            attributes,
            template_contents,
            shadow_root: None,
        }))
    }

    /// Allocates a detached `Element` node using a pre-interned tag [`Atom`] (non-template).
    pub fn create_element_with_atom(
        &mut self,
        namespace: Namespace,
        tag: Atom,
        attributes: Vec<Attribute>,
    ) -> Option<NodeSlot> {
        self.create_element_with_atom_in_namespace(namespace, None, tag, attributes)
    }

    /// Allocates a detached element from an already-interned local name, keeping an
    /// arbitrary namespace URI override.
    ///
    /// Spec: WHATWG HTML §13.4 (the fragment parsing algorithm takes an arbitrary
    /// context element namespace; elements created by the foreign-content rules keep it).
    pub fn create_element_with_atom_in_namespace(
        &mut self,
        namespace: Namespace,
        namespace_uri: Option<Atom>,
        tag: Atom,
        attributes: Vec<Attribute>,
    ) -> Option<NodeSlot> {
        self.alloc_node(NodeKind::Element(ElementData {
            namespace,
            namespace_uri,
            tag,
            attributes,
            template_contents: None,
            shadow_root: None,
        }))
    }

    /// Sets the arbitrary namespace URI recorded on an element.
    ///
    /// Spec: WHATWG HTML §13.4; the tree builder calls this for every element it
    /// creates inside a fragment context whose namespace is the null namespace or a
    /// URI that is not the canonical HTML, SVG, or `MathML` URI.
    ///
    /// Returns `false` when `slot` is not an element or the URI cannot be interned.
    pub fn set_element_namespace_override(&mut self, slot: NodeSlot, uri: &str) -> bool {
        let Some(atom) = self.intern(uri) else {
            return false;
        };
        match self.node_mut(slot) {
            Some(Node {
                kind: NodeKind::Element(element),
                ..
            }) => {
                element.namespace_uri = Some(atom);
                true
            }
            _ => false,
        }
    }

    /// The namespace URI recorded by [`Self::set_element_namespace_override`], if any.
    ///
    /// `Some("")` is the null namespace.
    #[must_use]
    pub fn element_namespace_override(&self, slot: NodeSlot) -> Option<&str> {
        let NodeKind::Element(element) = &self.node(slot)?.kind else {
            return None;
        };
        self.atoms.resolve(element.namespace_uri?)
    }

    /// The element's namespace URI: the recorded override, or the canonical URI of
    /// its [`Namespace`].
    #[must_use]
    pub fn element_namespace_uri(&self, slot: NodeSlot) -> Option<&str> {
        let NodeKind::Element(element) = &self.node(slot)?.kind else {
            return None;
        };
        match element.namespace_uri {
            Some(atom) => self.atoms.resolve(atom),
            None => Some(element.namespace.as_uri()),
        }
    }

    /// Returns the `<template>` element's inert `DocumentFragment` slot, if any.
    #[must_use]
    pub fn template_contents(&self, slot: NodeSlot) -> Option<NodeSlot> {
        let NodeKind::Element(el) = &self.node(slot)?.kind else {
            return None;
        };
        el.template_contents
    }

    /// Attaches a Declarative Shadow Root to `host`. Returns `false` if `host` is not an element
    /// or already has a shadow root attached.
    pub fn set_shadow_root(&mut self, host: NodeSlot, shadow: ShadowRootData) -> bool {
        let Some(Node {
            kind: NodeKind::Element(el),
            ..
        }) = self.node_mut(host)
        else {
            return false;
        };
        if el.shadow_root.is_some() {
            return false;
        }
        el.shadow_root = Some(shadow);
        true
    }

    /// Allocates a detached `Text` node.
    pub fn create_text(&mut self, text: String) -> Option<NodeSlot> {
        self.alloc_node(NodeKind::Text(text))
    }

    /// Allocates a detached `Comment` node.
    pub fn create_comment(&mut self, data: String) -> Option<NodeSlot> {
        self.alloc_node(NodeKind::Comment(data))
    }

    /// Allocates a detached processing-instruction node.
    pub fn create_processing_instruction(
        &mut self,
        target: String,
        data: String,
    ) -> Option<NodeSlot> {
        self.alloc_node(NodeKind::ProcessingInstruction { target, data })
    }

    /// Returns the element's `(Namespace, tag_name)` if `slot` is an element.
    #[must_use]
    pub fn element_name(&self, slot: NodeSlot) -> Option<(Namespace, &str)> {
        let NodeKind::Element(el) = &self.node(slot)?.kind else {
            return None;
        };
        let tag = self.atoms.resolve(el.tag)?;
        Some((el.namespace, tag))
    }

    /// Returns the element's local tag name if `slot` is an element.
    #[must_use]
    pub fn tag_name(&self, slot: NodeSlot) -> Option<&str> {
        self.element_name(slot).map(|(_, tag)| tag)
    }

    /// Returns `true` if `slot` is an HTML element with local name `tag`.
    #[must_use]
    pub fn is_html_element(&self, slot: NodeSlot, tag: &str) -> bool {
        matches!(self.element_name(slot), Some((Namespace::Html, name)) if name == tag)
    }

    /// Looks up the first attribute value with matching unnamespaced `local_name`.
    #[must_use]
    pub fn attr_value(&self, slot: NodeSlot, local_name: &str) -> Option<&str> {
        let NodeKind::Element(el) = &self.node(slot)?.kind else {
            return None;
        };
        let target = self.atoms.get(local_name)?;
        el.attributes
            .iter()
            .find(|a| a.namespace == AttrNamespace::None && a.local_name == target)
            .map(|a| a.value.as_str())
    }

    /// Adds an attribute to an element only if no attribute with the same local name exists.
    pub fn set_attr_if_missing(&mut self, slot: NodeSlot, attr: Attribute) {
        if let Some(Node {
            kind: NodeKind::Element(el),
            ..
        }) = self.node_mut(slot)
            && !el.attributes.iter().any(|existing| {
                existing.local_name == attr.local_name && existing.namespace == attr.namespace
            })
        {
            el.attributes.push(attr);
        }
    }

    /// Sets an unnamespaced attribute on an element, replacing the value when the
    /// attribute already exists and appending otherwise. Returns `false` when
    /// the slot is not a live element or interning the name fails.
    pub fn set_attr(&mut self, slot: NodeSlot, local_name: &str, value: String) -> bool {
        let Some(name) = self.intern(local_name) else {
            return false;
        };
        let Some(Node {
            kind: NodeKind::Element(el),
            ..
        }) = self.node_mut(slot)
        else {
            return false;
        };
        if let Some(existing) = el
            .attributes
            .iter_mut()
            .find(|a| a.namespace == AttrNamespace::None && a.local_name == name)
        {
            existing.value = value;
        } else {
            el.attributes.push(Attribute {
                namespace: AttrNamespace::None,
                prefix: None,
                local_name: name,
                value,
            });
        }
        true
    }

    /// Returns the document element (first element child of the document root), if any.
    #[must_use]
    pub fn document_element(&self) -> Option<NodeSlot> {
        let root = self.root();
        self.children(root).into_iter().find(|slot| {
            matches!(
                self.node(*slot).map(|n| &n.kind),
                Some(NodeKind::Element(_))
            )
        })
    }

    /// Whether `slot` is the `Document` node itself (as opposed to a
    /// `DocumentFragment` root or an element).
    #[must_use]
    pub fn is_document_node(&self, slot: NodeSlot) -> bool {
        matches!(self.node(slot).map(|n| &n.kind), Some(NodeKind::Document))
    }

    fn descendants_of(&self, root: NodeSlot) -> Vec<NodeSlot> {
        let mut out = Vec::new();
        let mut stack: Vec<_> = self.children(root).iter().rev().copied().collect();
        while let Some(slot) = stack.pop() {
            out.push(slot);
            for child in self.children(slot).iter().rev() {
                stack.push(*child);
            }
        }
        out
    }

    fn clone_subtree_into(&mut self, source: NodeSlot, parent: NodeSlot) {
        let Some(kind) = self.node(source).map(|node| node.kind.clone()) else {
            return;
        };
        let copy = match kind {
            NodeKind::Document | NodeKind::DocumentFragment => self.create_fragment(),
            NodeKind::Doctype(data) => {
                self.create_doctype(data.name, data.public_id, data.system_id)
            }
            NodeKind::Element(el) => {
                let attributes = el.attributes.clone();
                self.create_element_with_atom_in_namespace(
                    el.namespace,
                    el.namespace_uri,
                    el.tag,
                    attributes,
                )
            }
            NodeKind::Text(text) => self.create_text(text),
            NodeKind::Comment(data) => self.create_comment(data),
            NodeKind::ProcessingInstruction { target, data } => {
                self.create_processing_instruction(target, data)
            }
        };
        let Some(copy) = copy else {
            return;
        };
        self.append_child(parent, copy);
        let children: Vec<_> = self.children(source).clone();
        for child in children {
            self.clone_subtree_into(child, copy);
        }
        // Template contents are not ordinary light-DOM children; copy the inert contents too.
        if let (Some(source_contents), Some(copy_contents)) =
            (self.template_contents(source), self.template_contents(copy))
        {
            let template_children: Vec<_> = self.children(source_contents).clone();
            for child in template_children {
                self.clone_subtree_into(child, copy_contents);
            }
        }
    }

    /// Populates each `<selectedcontent>` mirror from the select's chosen option.
    ///
    /// Spec: WHATWG HTML §4.10.11 (`<selectedcontent>` clone behavior for customizable select).
    pub fn update_selectedcontent_mirrors(&mut self) {
        let slots: Vec<_> = self.nodes.iter().flatten().map(|node| node.slot).collect();
        for select in slots {
            if !self.is_html_element(select, "select") {
                continue;
            }
            let descendants = self.descendants_of(select);
            let Some(mirror) = descendants
                .iter()
                .copied()
                .find(|slot| self.is_html_element(*slot, "selectedcontent"))
            else {
                continue;
            };
            let options: Vec<_> = descendants
                .iter()
                .copied()
                .filter(|slot| self.is_html_element(*slot, "option"))
                .collect();
            let chosen = options
                .iter()
                .copied()
                .find(|slot| self.attr_value(*slot, "selected").is_some())
                .or_else(|| options.first().copied());
            let Some(chosen) = chosen else {
                continue;
            };
            let old: Vec<_> = self.children(mirror).clone();
            for child in old {
                self.remove_from_parent(child);
            }
            let chosen_children: Vec<_> = self.children(chosen).clone();
            for child in chosen_children {
                self.clone_subtree_into(child, mirror);
            }
        }
    }

    /// Detaches `child` from its current parent, if any.
    pub fn remove_from_parent(&mut self, child: NodeSlot) {
        let Some(node) = self.node(child) else {
            return;
        };
        let Some(parent) = node.parent else {
            return;
        };
        let prev = node.prev_sibling;
        let next = node.next_sibling;

        if let Some(prev_slot) = prev {
            if let Some(prev_node) = self.node_mut(prev_slot) {
                prev_node.next_sibling = next;
            }
        } else if let Some(parent_node) = self.node_mut(parent) {
            parent_node.first_child = next;
        }

        if let Some(next_slot) = next {
            if let Some(next_node) = self.node_mut(next_slot) {
                next_node.prev_sibling = prev;
            }
        } else if let Some(parent_node) = self.node_mut(parent) {
            parent_node.last_child = prev;
        }

        if let Some(child_node) = self.node_mut(child) {
            child_node.parent = None;
            child_node.prev_sibling = None;
            child_node.next_sibling = None;
        }
    }

    /// Appends `child` as the last child of `parent` (detaching from any previous parent).
    pub fn append_child(&mut self, parent: NodeSlot, child: NodeSlot) {
        if !self.slots.is_live(parent) || !self.slots.is_live(child) || parent == child {
            return;
        }
        self.remove_from_parent(child);

        let old_last = self.node(parent).and_then(|p| p.last_child);
        if let Some(last_slot) = old_last {
            if let Some(last_node) = self.node_mut(last_slot) {
                last_node.next_sibling = Some(child);
            }
        } else if let Some(parent_node) = self.node_mut(parent) {
            parent_node.first_child = Some(child);
        }

        if let Some(parent_node) = self.node_mut(parent) {
            parent_node.last_child = Some(child);
        }
        if let Some(child_node) = self.node_mut(child) {
            child_node.parent = Some(parent);
            child_node.prev_sibling = old_last;
            child_node.next_sibling = None;
        }
    }

    /// Inserts `child` into `parent` immediately before `reference` (or appends if `reference` is `None`).
    pub fn insert_before(
        &mut self,
        parent: NodeSlot,
        child: NodeSlot,
        reference: Option<NodeSlot>,
    ) {
        let Some(ref_slot) = reference else {
            self.append_child(parent, child);
            return;
        };
        if !self.slots.is_live(parent)
            || !self.slots.is_live(child)
            || !self.slots.is_live(ref_slot)
            || child == ref_slot
        {
            return;
        }
        if self.node(ref_slot).and_then(|n| n.parent) != Some(parent) {
            self.append_child(parent, child);
            return;
        }

        self.remove_from_parent(child);
        let prev = self.node(ref_slot).and_then(|n| n.prev_sibling);

        if let Some(prev_slot) = prev {
            if let Some(prev_node) = self.node_mut(prev_slot) {
                prev_node.next_sibling = Some(child);
            }
        } else if let Some(parent_node) = self.node_mut(parent) {
            parent_node.first_child = Some(child);
        }

        if let Some(ref_node) = self.node_mut(ref_slot) {
            ref_node.prev_sibling = Some(child);
        }
        if let Some(child_node) = self.node_mut(child) {
            child_node.parent = Some(parent);
            child_node.prev_sibling = prev;
            child_node.next_sibling = Some(ref_slot);
        }
    }

    /// Inserts character data at `(parent, before)`, coalescing with an immediately preceding `Text` node.
    ///
    /// Spec: WHATWG HTML §13.2.6.1 (insert a character).
    pub fn insert_text(&mut self, parent: NodeSlot, before: Option<NodeSlot>, text: &str) {
        if text.is_empty() {
            return;
        }
        let prev_sibling = match before {
            Some(ref_slot) => self.node(ref_slot).and_then(|n| n.prev_sibling),
            None => self.node(parent).and_then(|n| n.last_child),
        };
        if let Some(prev_slot) = prev_sibling
            && let Some(Node {
                kind: NodeKind::Text(existing),
                ..
            }) = self.node_mut(prev_slot)
        {
            existing.push_str(text);
            return;
        }
        if let Some(text_slot) = self.create_text(text.to_owned()) {
            self.insert_before(parent, text_slot, before);
        }
    }

    /// Moves all children of `from` to the end of `to`.
    pub fn reparent_children(&mut self, from: NodeSlot, to: NodeSlot) {
        while let Some(child) = self.node(from).and_then(|n| n.first_child) {
            self.append_child(to, child);
        }
    }

    /// Returns direct child slots of `parent` in document order.
    #[must_use]
    pub fn children(&self, parent: NodeSlot) -> Vec<NodeSlot> {
        let mut out = Vec::new();
        let mut cur = self.node(parent).and_then(|n| n.first_child);
        while let Some(slot) = cur {
            out.push(slot);
            cur = self.node(slot).and_then(|n| n.next_sibling);
        }
        out
    }

    /// Formats the DOM tree using the canonical `html5lib-tests` tree dump format.
    #[must_use]
    pub fn html5lib_tree_dump(&self) -> String {
        let mut out = String::new();
        let mut stack: Vec<DumpTask> = self
            .children(self.root)
            .into_iter()
            .rev()
            .map(|slot| DumpTask::Node { slot, depth: 0 })
            .collect();

        while let Some(task) = stack.pop() {
            match task {
                DumpTask::Line(line) => out.push_str(&line),
                DumpTask::Node { slot, depth } => {
                    let Some(node) = self.node(slot) else {
                        continue;
                    };
                    let indent = "  ".repeat(depth);
                    match &node.kind {
                        NodeKind::Document | NodeKind::DocumentFragment => {
                            for child in self.children(slot).into_iter().rev() {
                                stack.push(DumpTask::Node { slot: child, depth });
                            }
                        }
                        NodeKind::Doctype(dt) => {
                            let _ = write!(out, "| {indent}<!DOCTYPE");
                            if let Some(name) = &dt.name {
                                let _ = write!(out, " {name}");
                            } else {
                                out.push(' ');
                            }
                            if dt.public_id.is_some() || dt.system_id.is_some() {
                                let pub_id = dt.public_id.as_deref().unwrap_or("");
                                let sys_id = dt.system_id.as_deref().unwrap_or("");
                                let _ = write!(out, " \"{pub_id}\" \"{sys_id}\"");
                            }
                            out.push_str(">\n");
                        }
                        NodeKind::Text(text) => {
                            let _ = writeln!(out, "| {indent}\"{text}\"");
                        }
                        NodeKind::Comment(data) => {
                            let _ = writeln!(out, "| {indent}<!-- {data} -->");
                        }
                        NodeKind::ProcessingInstruction { target, data } => {
                            let _ = writeln!(out, "| {indent}<?{target} {data}?>");
                        }
                        NodeKind::Element(el) => {
                            self.dump_element(slot, el, depth, &indent, &mut out, &mut stack);
                        }
                    }
                }
            }
        }
        out
    }

    fn dump_element(
        &self,
        slot: NodeSlot,
        el: &ElementData,
        depth: usize,
        indent: &str,
        out: &mut String,
        stack: &mut Vec<DumpTask>,
    ) {
        let tag = self.atoms.resolve(el.tag).unwrap_or("");
        // html5lib has prefixes for the three canonical namespaces only. An
        // arbitrary-namespace fragment element (WHATWG HTML §13.4) dumps its
        // exact URI in braces so it is never confused with SVG or MathML.
        let ns_prefix = match el.namespace_uri {
            Some(atom) => format!("{{{}}} ", self.atoms.resolve(atom).unwrap_or("")),
            None => el.namespace.html5lib_prefix().to_owned(),
        };
        let _ = writeln!(out, "| {indent}<{ns_prefix}{tag}>");

        let mut attrs: Vec<(String, &str)> = el
            .attributes
            .iter()
            .map(|a| {
                let local = self.atoms.resolve(a.local_name).unwrap_or("");
                let full = format!("{}{}", a.namespace.html5lib_prefix(), local);
                (full, a.value.as_str())
            })
            .collect();
        attrs.sort_by(|a, b| a.0.cmp(&b.0));

        let attr_indent = "  ".repeat(depth + 1);
        for (name, val) in attrs {
            let _ = writeln!(out, "| {attr_indent}{name}=\"{val}\"");
        }

        // Push in reverse emission order: shadow-root, template content, children.
        for child in self.children(slot).into_iter().rev() {
            stack.push(DumpTask::Node {
                slot: child,
                depth: depth + 1,
            });
        }
        if let Some(tpl_root) = el.template_contents {
            for child in self.children(tpl_root).into_iter().rev() {
                stack.push(DumpTask::Node {
                    slot: child,
                    depth: depth + 2,
                });
            }
            stack.push(DumpTask::Line(format!("| {attr_indent}content\n")));
        }
        if let Some(sr) = el.shadow_root {
            let mode = match sr.mode {
                ShadowRootMode::Open => "open",
                ShadowRootMode::Closed => "closed",
            };
            for child in self.children(sr.root).into_iter().rev() {
                stack.push(DumpTask::Node {
                    slot: child,
                    depth: depth + 2,
                });
            }
            stack.push(DumpTask::Line(format!(
                "| {attr_indent}#shadow-root({mode})\n"
            )));
        }
    }
}

enum DumpTask {
    Node { slot: NodeSlot, depth: usize },
    Line(String),
}
