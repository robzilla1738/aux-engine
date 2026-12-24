use crate::attrs::AttrEntry;
use crate::storage::{Atom, AtomInterner, DomIndexes, SlotBucket};
use std::cmp::Ordering;

use super::{
    Arc, AttributeValue, Columns, CustomElementState, Document, DocumentTypeData, DomError,
    GcConfig, GcHeap, HashSet, Mutex, Namespace, NodeKind, NodeSlot, QualifiedNameContext,
    ReactionJob, ShadowData, ShadowOptions, ShadowRootMode, SlotAllocator, ascii_lowercase,
    embedder_cage, normalize_namespace, valid_custom_element_name, valid_element_local_name,
    valid_shadow_host_name, validate_qualified_name,
};

/// Whether a canonical CSS transition property name is strictly
/// geometry-invariant (cannot affect layout boxes, `getBoundingClientRect`,
/// `ResizeObserver`, or `IntersectionObserver`).
pub(super) fn is_geometry_invariant_transition_property(name: &str) -> bool {
    matches!(
        name,
        "opacity"
            | "filter"
            | "backdrop-filter"
            | "color"
            | "background-color"
            | "background-position"
            | "background-position-x"
            | "background-position-y"
            | "border-color"
            | "border-top-color"
            | "border-right-color"
            | "border-bottom-color"
            | "border-left-color"
            | "outline-color"
            | "text-decoration-color"
            | "caret-color"
            | "box-shadow"
            | "text-shadow"
            | "clip-path"
            | "mask-position"
            | "-webkit-mask-position"
            | "mask-image"
            | "-webkit-mask-image"
    )
}

/// Draws a tree stamp that no document has had.
fn next_tree_version() -> u64 {
    static STAMPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    STAMPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl Document {
    /// Spec: WHATWG DOM §4.5. Limited quirks still reports `CSS1Compat`.
    #[must_use]
    pub fn in_quirks_mode(&self) -> bool {
        self.quirks_mode == ae_html::QuirksMode::Quirks
    }

    /// The document's content type.
    ///
    /// Spec: WHATWG DOM §4.5 (`Document.contentType`).
    #[must_use]
    pub fn content_type(&self) -> &str {
        &self.content_type
    }

    /// Records the document's content type. The embedder sets it once, at creation.
    ///
    /// Spec: WHATWG DOM §4.5.
    pub fn set_content_type(&mut self, content_type: &str) {
        self.content_type.clear();
        self.content_type.push_str(content_type);
    }

    /// Whether the document is an HTML document, which `createCDATASection` rejects.
    ///
    /// Spec: WHATWG HTML §3.1 defines an HTML document by the `text/html` content
    /// type alone; an XHTML document is an XML document and allows CDATA sections.
    fn is_html_document(&self) -> bool {
        self.content_type == "text/html"
    }

    /// A stamp that changes whenever a node is linked or unlinked or an
    /// attribute changes, so a caller can keep what it read until then. No two
    /// documents share a stamp, and it is never zero.
    #[must_use]
    pub const fn tree_version(&self) -> u64 {
        self.tree_version
    }

    pub(super) fn touch_tree(&mut self) {
        self.tree_version = next_tree_version();
    }

    /// Monotonic revision of interaction state that participates in style and
    /// hit testing without changing the tree (focus, hover, control state,
    /// scrolling). Caches that read layout or hit boxes include this stamp so
    /// direct document edits invalidate them even outside the DOM host.
    #[must_use]
    pub const fn state_version(&self) -> u64 {
        self.state_version
    }

    pub(crate) fn touch_state(&mut self) {
        self.state_version = self.state_version.wrapping_add(1);
    }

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
            quirks_mode: ae_html::QuirksMode::NoQuirks,
            content_type: "text/html".to_owned(),
            url: None,
            columns: Columns::new(),
            atoms: AtomInterner::new(),
            attr_store: crate::attrs::AttrStore::new(),
            indexes: DomIndexes::new(),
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
            focus_visible: false,
            user_activation: None,
            has_been_activated: false,
            page_clipboard: String::new(),
            drag: None,
            find_matches: Vec::new(),
            find_active: None,
            find_tasks: Vec::new(),
            disabled_sheets: HashSet::new(),
            animated_list_images: std::collections::HashMap::new(),
            animated_displays: std::collections::HashMap::new(),
            transition_states: std::cell::RefCell::new(std::collections::HashMap::new()),
            transition_clock_ms: std::cell::Cell::new(None),
            transition_epoch: std::time::Instant::now(),
            animation_viewport: std::cell::Cell::new(None),
            smil_offset_ms: std::cell::Cell::new(0.0),
            smil_paused_clock_ms: std::cell::Cell::new(None),
            smil_instances: std::cell::RefCell::new(std::collections::HashMap::new()),
            smil_paused: std::cell::Cell::new(false),
            smil_overridden: std::cell::Cell::new(false),
            smil_revision: std::cell::Cell::new(0),
            suppress_transition_mutations: std::cell::Cell::new(false),
            tree_version: next_tree_version(),
            state_version: 1,
            canvas_bitmaps: std::collections::HashMap::new(),
            canvas_revision: 0,
            canvas_slot_revisions: std::collections::HashMap::new(),
            manual_slot_assignments: std::collections::HashMap::new(),
            hovered_element: None,
            cookies: Vec::new(),
            deltas: None,
            root_node: NodeSlot::new(0, 0),
            wrappers: Vec::new(),
        };
        let root = document.create_node(NodeKind::Document)?;
        let root_index = document.must(root)?;
        document.indexes.set_in_doc_tree(root_index, true);
        document.root_node = root;
        Ok(document)
    }

    /// The document node.
    #[must_use]
    pub const fn root(&self) -> NodeSlot {
        self.root_node
    }

    /// Sets the document URL.
    ///
    /// Spec: WHATWG DOM §4.2 (`Document` URL) and WHATWG HTML §2.6.1
    /// (encoding-parsing a URL relative to the document). A document fetched
    /// from the network is created with that resource's URL; a document the
    /// embedder never gives a URL to resolves absolute URLs only, and an
    /// algorithm whose base URL is required returns without navigating.
    pub fn set_document_url(&mut self, url: ae_url::Url) {
        self.url = Some(url);
    }

    /// The document URL, or `None` before the embedder sets one.
    #[must_use]
    pub fn document_url(&self) -> Option<&ae_url::Url> {
        self.url.as_ref()
    }

    /// Resolves `input` against the document URL.
    ///
    /// Spec: WHATWG HTML §2.6.1 (encoding-parsing a URL). A document without a
    /// URL can still resolve an absolute URL, which is the only thing a base of
    /// `about:blank` allows.
    pub(crate) fn resolve_url(&self, input: &str) -> Option<ae_url::Url> {
        match self.url.as_ref() {
            Some(base) => base.join(input).ok(),
            None => ae_url::Url::parse(input).ok(),
        }
    }

    /// Deepest element currently hovered by the pointer.
    #[must_use]
    pub const fn hovered_element(&self) -> Option<NodeSlot> {
        self.hovered_element
    }

    /// Sets the deepest hovered element for CSS `:hover` evaluation.
    pub fn set_hovered_element(&mut self, slot: Option<NodeSlot>) {
        let old_element = self.hovered_element;
        self.hovered_element = slot;
        if old_element != slot {
            self.record_delta(crate::DomDelta::HoverChanged {
                old_element,
                new_element: slot,
            });
            self.touch_state();
        }
    }

    /// Serialized non-`HttpOnly` document cookies separated by `"; "`.
    ///
    /// Spec: WHATWG HTML §3.1.3 (`document.cookie` getter) and RFC 6265 §5.4.
    #[must_use]
    pub fn cookie_string(&self) -> String {
        let mut out = String::new();
        for (index, (name, value)) in self.cookies.iter().enumerate() {
            if index > 0 {
                out.push_str("; ");
            }
            if name.is_empty() {
                out.push_str(value);
            } else {
                out.push_str(name);
                out.push('=');
                out.push_str(value);
            }
        }
        out
    }

    /// Parses and applies one `document.cookie = ...` assignment.
    ///
    /// Spec: WHATWG HTML §3.1.3 (`document.cookie` setter) and RFC 6265 §5.2.
    pub fn set_cookie(&mut self, raw: &str) {
        let mut parts = raw.split(';');
        let Some(name_value) = parts.next() else {
            return;
        };
        let (name, value) = match name_value.split_once('=') {
            Some((k, v)) => (k.trim(), v.trim()),
            None => ("", name_value.trim()),
        };
        if name.is_empty() && value.is_empty() {
            return;
        }
        let mut remove = false;
        for attr in parts {
            let trimmed = attr.trim();
            if trimmed.eq_ignore_ascii_case("httponly") {
                return;
            }
            if let Some((attr_name, attr_val)) = trimmed.split_once('=')
                && attr_name.trim().eq_ignore_ascii_case("max-age")
                && let Ok(secs) = attr_val.trim().parse::<i64>()
                && secs <= 0
            {
                remove = true;
            }
        }
        if remove {
            self.cookies.retain(|(existing, _)| existing != name);
            return;
        }
        if let Some(entry) = self
            .cookies
            .iter_mut()
            .find(|(existing, _)| existing == name)
        {
            value.clone_into(&mut entry.1);
            return;
        }
        if self.cookies.len() < 256 {
            self.cookies.push((name.to_owned(), value.to_owned()));
        }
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
    /// An HTML `<template>` also receives an empty template contents fragment, read
    /// through [`Self::template_contents`].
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
        self.insert_element(Some(namespace), None, None, &local)
    }

    /// Creates an element from a namespace URI and a qualified name.
    ///
    /// Spec: WHATWG DOM §4.5 `createElementNS` and §1.4, validate and extract.
    /// Unlike [`Self::create_element_ns`], the local name is kept verbatim (the
    /// API does not lowercase it), the prefix is split at the first U+003A
    /// COLON, and any namespace URI is accepted. The canonical `HTML`, `SVG`,
    /// and `MathML` URIs take the [`Namespace`] fast path; every other non-null
    /// URI is stored as an override. `None`, and the empty string, mean the null
    /// namespace.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidCharacter`] when the prefix or local name is
    /// not valid, [`DomError::Namespace`] when the prefix and namespace
    /// combination violates WHATWG DOM §1.4, or a table allocation error.
    pub fn create_element_ns_uri(
        &mut self,
        uri: Option<&str>,
        qualified_name: &str,
    ) -> Result<NodeSlot, DomError> {
        let (namespace, prefix, local) =
            validate_qualified_name(uri, qualified_name, QualifiedNameContext::Element)?;
        let known = namespace.as_deref().and_then(Namespace::from_uri);
        let namespace_uri = match known {
            Some(_) => None,
            None => namespace,
        };
        self.insert_element(known, namespace_uri, prefix, &local)
    }

    /// Creates an element in an XML document. The name keeps its case and the
    /// namespace is null.
    ///
    /// Spec: WHATWG DOM `createElement` when the context object is not an
    /// HTML document: the same name check as [`Self::create_element`] with no
    /// ASCII folding and a null namespace.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidCharacter`] when `name` is not a valid element local name,
    /// or a table allocation error.
    pub fn create_element_xml(&mut self, name: &str) -> Result<NodeSlot, DomError> {
        if !crate::name::valid_element_local_name(name) {
            return Err(DomError::InvalidCharacter);
        }
        self.insert_element(None, None, None, name)
    }

    /// Creates one element row from already-validated parts.
    fn insert_element(
        &mut self,
        namespace: Option<Namespace>,
        namespace_uri: Option<String>,
        prefix: Option<String>,
        local: &str,
    ) -> Result<NodeSlot, DomError> {
        if !valid_element_local_name(local) {
            return Err(DomError::InvalidCharacter);
        }
        let slot = self.create_node(NodeKind::Element)?;
        let index = self.must(slot)?;
        self.columns.namespace[index] = namespace;
        self.columns.namespace_uri[index].clone_from(&namespace_uri);
        self.columns.prefix[index].clone_from(&prefix);
        self.columns.local_name[index] = Some(local.to_owned());
        self.columns.local_name_atom[index] = Some(self.atoms.intern_or_text(local));
        let lower = local.to_ascii_lowercase();
        self.columns.local_name_lower_atom[index] = Some(self.atoms.intern_or_text(&lower));
        self.record_delta(crate::DomDelta::NodeCreated {
            node: slot,
            kind: crate::DeltaNodeKind::Element {
                namespace,
                namespace_uri,
                prefix,
                local_name: local.to_owned(),
            },
        });
        if valid_custom_element_name(local) {
            self.columns.ce_state[index] = CustomElementState::Undefined;
            if self.definitions_by_name.contains_key(local) {
                self.reactions
                    .push_back(ReactionJob::Upgrade { element: slot });
            }
        }
        if namespace == Some(Namespace::Html) && local == "template" {
            let contents = self.create_document_fragment()?;
            self.columns.template[index] = Some(contents);
        }
        Ok(slot)
    }

    /// Inert `DocumentFragment` holding an HTML `<template>` element's contents.
    ///
    /// Spec: WHATWG HTML §4.12.3, the `template` element's template contents. A
    /// parsed `<template>`'s children live in this fragment, not in its light-DOM
    /// child list, so `innerHTML` reads and writes the fragment. Non-template
    /// nodes report `None`.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot.
    pub fn template_contents(&self, node: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        let index = self.must(node)?;
        Ok(self.columns.template.get(index).copied().flatten())
    }

    /// Creates a text node.
    ///
    /// Spec: WHATWG DOM `createTextNode`.
    ///
    /// # Errors
    /// Returns a table allocation error.
    pub fn create_text(&mut self, data: &str) -> Result<NodeSlot, DomError> {
        self.create_text_with_cdata(data, false)
    }

    fn create_text_with_cdata(&mut self, data: &str, cdata: bool) -> Result<NodeSlot, DomError> {
        let slot = self.create_node(NodeKind::Text)?;
        let index = self.must(slot)?;
        self.columns.text[index] = Some(data.to_owned());
        if cdata {
            self.columns.cdata[index] = true;
        }
        self.record_delta(crate::DomDelta::NodeCreated {
            node: slot,
            kind: if cdata {
                crate::DeltaNodeKind::Cdata {
                    data: data.to_owned(),
                }
            } else {
                crate::DeltaNodeKind::Text {
                    data: data.to_owned(),
                }
            },
        });
        Ok(slot)
    }

    /// Creates a `CDATASection` node.
    ///
    /// Spec: WHATWG DOM §4.11 `Document.createCDATASection(data)`: an HTML
    /// document throws `NotSupportedError`, and data containing `"]]>"` throws
    /// `InvalidCharacterError` because the section markers would end early. The
    /// data itself is otherwise stored verbatim (it is a `Text` subclass).
    ///
    /// # Errors
    /// Returns [`DomError::NotSupported`] for an HTML document,
    /// [`DomError::InvalidCharacter`] when `data` contains `"]]>"`, or a table
    /// allocation error.
    pub fn create_cdata_section(&mut self, data: &str) -> Result<NodeSlot, DomError> {
        if self.is_html_document() {
            return Err(DomError::NotSupported);
        }
        if data.contains("]]>") {
            return Err(DomError::InvalidCharacter);
        }
        self.create_cdata_section_raw(data)
    }

    /// Creates a `CDATASection` row regardless of the document's type.
    ///
    /// Cloning, importing, and parsing into an HTML document must keep a CDATA
    /// section, which the HTML-document check in
    /// [`Self::create_cdata_section`] would otherwise reject.
    pub(crate) fn create_cdata_section_raw(&mut self, data: &str) -> Result<NodeSlot, DomError> {
        self.create_text_with_cdata(data, true)
    }

    /// Whether the row is a `CDATASection` rather than a plain `Text` node.
    pub(crate) fn is_cdata(&self, index: usize) -> bool {
        self.columns.cdata.get(index).copied().unwrap_or(false)
    }

    /// Creates an empty document fragment.
    ///
    /// Spec: WHATWG DOM `createDocumentFragment`.
    ///
    /// # Errors
    /// Returns a table allocation error.
    pub fn create_document_fragment(&mut self) -> Result<NodeSlot, DomError> {
        let slot = self.create_node(NodeKind::DocumentFragment)?;
        self.record_delta(crate::DomDelta::NodeCreated {
            node: slot,
            kind: crate::DeltaNodeKind::DocumentFragment,
        });
        Ok(slot)
    }

    /// Creates a comment. `data` is stored verbatim; comments do not validate it.
    ///
    /// Spec: WHATWG DOM §4.14, create a comment node. The new node is detached and
    /// may be inserted anywhere text is allowed, including at document level.
    ///
    /// # Errors
    /// Returns a table allocation error.
    pub fn create_comment(&mut self, data: &str) -> Result<NodeSlot, DomError> {
        let slot = self.create_node(NodeKind::Comment)?;
        let index = self.must(slot)?;
        self.columns.comment[index] = Some(data.to_owned());
        self.record_delta(crate::DomDelta::NodeCreated {
            node: slot,
            kind: crate::DeltaNodeKind::Comment {
                data: data.to_owned(),
            },
        });
        Ok(slot)
    }

    /// Creates a `ProcessingInstruction` node after validating `target` and `data`.
    ///
    /// Spec: WHATWG DOM §4.5 `Document.createProcessingInstruction(target, data)`:
    /// `target` must match the XML `Name` production and `data` must not contain `"?>"`.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidCharacter`] when `target` is not a valid XML
    /// `Name` or `data` contains `"?>"`, or a table allocation error.
    pub fn create_processing_instruction(
        &mut self,
        target: &str,
        data: &str,
    ) -> Result<NodeSlot, DomError> {
        if !crate::name::valid_xml_name(target) || data.contains("?>") {
            return Err(DomError::InvalidCharacter);
        }
        self.create_processing_instruction_raw(target, data)
    }

    pub(crate) fn create_processing_instruction_raw(
        &mut self,
        target: &str,
        data: &str,
    ) -> Result<NodeSlot, DomError> {
        let slot = self.create_node(NodeKind::ProcessingInstruction)?;
        let index = self.must(slot)?;
        self.columns.local_name[index] = Some(target.to_owned());
        self.columns.comment[index] = Some(data.to_owned());
        self.record_delta(crate::DomDelta::NodeCreated {
            node: slot,
            kind: crate::DeltaNodeKind::ProcessingInstruction {
                target: target.to_owned(),
                data: data.to_owned(),
            },
        });
        Ok(slot)
    }

    /// `ProcessingInstruction.target` (WHATWG DOM §4.15).
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not a processing instruction.
    pub fn processing_instruction_target(&self, node: NodeSlot) -> Result<&str, DomError> {
        let index = self.must(node)?;
        if self.columns.kind[index] != NodeKind::ProcessingInstruction {
            return Err(DomError::TypeMismatch);
        }
        self.columns.local_name[index]
            .as_deref()
            .ok_or(DomError::InvalidNode)
    }

    /// Creates an immutable document type with `name`, `public_id`, and `system_id`.
    ///
    /// Spec: WHATWG DOM §4.6, create a `DocumentType` node, and §4.5.1
    /// `DOMImplementation.createDocumentType` (§1.4 valid doctype name).
    /// The identifiers are stored
    /// as given; an absent identifier is the empty string, which is what
    /// `DocumentType.publicId` and `DocumentType.systemId` report. A doctype can only
    /// be inserted into a document, at most once, and before the root element
    /// (§4.2.3); §4.6 gives it no mutators, so the payload never changes after this
    /// call.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidCharacter`] when `name` contains ASCII
    /// whitespace, U+0000 NULL, or U+003E (>), or a table allocation error.
    pub fn create_document_type(
        &mut self,
        name: &str,
        public_id: &str,
        system_id: &str,
    ) -> Result<NodeSlot, DomError> {
        if !crate::name::valid_doctype_name(name) {
            return Err(DomError::InvalidCharacter);
        }
        let slot = self.create_node(NodeKind::DocumentType)?;
        let index = self.must(slot)?;
        self.columns.doctype[index] = Some(DocumentTypeData {
            name: name.to_owned(),
            public_id: public_id.to_owned(),
            system_id: system_id.to_owned(),
        });
        self.record_delta(crate::DomDelta::NodeCreated {
            node: slot,
            kind: crate::DeltaNodeKind::DocumentType {
                name: name.to_owned(),
                public_id: public_id.to_owned(),
                system_id: system_id.to_owned(),
            },
        });
        Ok(slot)
    }

    /// First document type child of the document, in tree order.
    ///
    /// Spec: WHATWG DOM §4.5, `doctype` getter. The document may hold at most one
    /// doctype child, so this is also the only one.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] when a traversed slot is stale.
    pub fn doctype(&self) -> Result<Option<NodeSlot>, DomError> {
        for child in self.children(self.root_node) {
            let index = self.must(child)?;
            if self.columns.kind[index] == NodeKind::DocumentType {
                return Ok(Some(child));
            }
        }
        Ok(None)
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

    /// Character data of a `Text` or `Comment` node.
    ///
    /// Spec: WHATWG DOM §4.10, `CharacterData.data`. Both kinds share the data,
    /// length, and replace-data steps, so ranges and mutation records treat them
    /// alike.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] for any other node kind, or
    /// [`DomError::InvalidNode`] for a stale slot or missing data row.
    pub fn character_data(&self, node: NodeSlot) -> Result<&str, DomError> {
        let index = self.must(node)?;
        self.character_data_at(index)
    }

    /// `Text.wholeText` (WHATWG DOM §4.11): the data of this node and of every
    /// logically adjacent exclusive `Text` sibling, in tree order.
    ///
    /// Spec: WHATWG DOM §4.11 — a `CDATASection` receiver contributes its own data
    /// but the walk stops at a neighbouring `CDATASection`, which is not a `Text`
    /// node.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not text, or
    /// [`DomError::InvalidNode`] for a stale slot.
    pub fn whole_text(&self, node: NodeSlot) -> Result<String, DomError> {
        let index = self.must(node)?;
        if self.columns.kind[index] != NodeKind::Text {
            return Err(DomError::TypeMismatch);
        }
        let mut text = String::new();
        let mut previous = Vec::new();
        let mut cursor = self.columns.previous[index];
        while let Some(slot) = cursor {
            let cursor_index = self.must(slot)?;
            if !self.is_exclusive_text(cursor_index) {
                break;
            }
            previous.push(slot);
            cursor = self.columns.previous[cursor_index];
        }
        for slot in previous.into_iter().rev() {
            text.push_str(self.character_data(slot)?);
        }
        text.push_str(self.character_data(node)?);
        let mut cursor = self.columns.next[index];
        while let Some(slot) = cursor {
            let cursor_index = self.must(slot)?;
            if !self.is_exclusive_text(cursor_index) {
                break;
            }
            text.push_str(self.character_data(slot)?);
            cursor = self.columns.next[cursor_index];
        }
        Ok(text)
    }

    /// Whether the row is an exclusive `Text` node (not a `CDATASection`), the
    /// unit of `normalize()` and `wholeText`.
    ///
    /// Spec: WHATWG DOM §4.4 "exclusive Text node".
    #[must_use]
    pub(crate) fn is_exclusive_text(&self, index: usize) -> bool {
        self.columns.kind.get(index) == Some(&NodeKind::Text) && !self.is_cdata(index)
    }

    /// Document type name.
    ///
    /// Spec: WHATWG DOM §4.6, `DocumentType.name`.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not a document type.
    pub fn doctype_name(&self, node: NodeSlot) -> Result<&str, DomError> {
        Ok(self.document_type_data(node)?.name.as_str())
    }

    /// Document type public identifier, or the empty string when it has none.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not a document type.
    pub fn doctype_public_id(&self, node: NodeSlot) -> Result<&str, DomError> {
        Ok(self.document_type_data(node)?.public_id.as_str())
    }

    /// Document type system identifier, or the empty string when it has none.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not a document type.
    pub fn doctype_system_id(&self, node: NodeSlot) -> Result<&str, DomError> {
        Ok(self.document_type_data(node)?.system_id.as_str())
    }

    fn document_type_data(&self, node: NodeSlot) -> Result<&DocumentTypeData, DomError> {
        let index = self.must(node)?;
        if self.columns.kind[index] != NodeKind::DocumentType {
            return Err(DomError::TypeMismatch);
        }
        self.columns.doctype[index]
            .as_ref()
            .ok_or(DomError::InvalidNode)
    }

    /// Character data at a row, for `Text`, `ProcessingInstruction`, and `Comment` rows.
    pub(crate) fn character_data_at(&self, index: usize) -> Result<&str, DomError> {
        match self.columns.kind[index] {
            NodeKind::Text => self.columns.text[index]
                .as_deref()
                .ok_or(DomError::InvalidNode),
            NodeKind::Comment | NodeKind::ProcessingInstruction => self.columns.comment[index]
                .as_deref()
                .ok_or(DomError::InvalidNode),
            _ => Err(DomError::TypeMismatch),
        }
    }

    /// Writes character data at a row, for `Text`, `ProcessingInstruction`, and `Comment` rows.
    pub(crate) fn set_character_data_at(
        &mut self,
        index: usize,
        data: String,
    ) -> Result<(), DomError> {
        let old = match self.columns.kind[index] {
            NodeKind::Text => self.columns.text[index].replace(data.clone()),
            NodeKind::Comment | NodeKind::ProcessingInstruction => {
                self.columns.comment[index].replace(data.clone())
            }
            _ => return Err(DomError::TypeMismatch),
        };
        if let Some(old_value) = old
            && old_value != data
            && let Some(node) = self.delta_slot_at(index)
        {
            self.record_delta(crate::DomDelta::CharacterDataChanged {
                node,
                old_value,
                new_value: data,
            });
        }
        Ok(())
    }

    /// `Node.nodeType`, WHATWG DOM §4.4.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale or vacant slot.
    pub fn node_type(&self, node: NodeSlot) -> Result<u16, DomError> {
        let index = self.must(node)?;
        match self.columns.kind[index] {
            NodeKind::Element => Ok(1),
            NodeKind::Text if self.is_cdata(index) => Ok(4),
            NodeKind::Text => Ok(3),
            NodeKind::ProcessingInstruction => Ok(7),
            NodeKind::Comment => Ok(8),
            NodeKind::Document => Ok(9),
            NodeKind::DocumentType => Ok(10),
            NodeKind::DocumentFragment | NodeKind::ShadowRoot => Ok(11),
            NodeKind::Vacant => Err(DomError::InvalidNode),
        }
    }

    /// `Node.nodeName`, WHATWG DOM §4.4. HTML element names are ASCII-uppercase;
    /// a document type reports its name as stored.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot or a missing name.
    pub fn node_name(&self, node: NodeSlot) -> Result<String, DomError> {
        let index = self.must(node)?;
        match self.columns.kind[index] {
            NodeKind::Document => Ok("#document".to_owned()),
            NodeKind::Text if self.is_cdata(index) => Ok("#cdata-section".to_owned()),
            NodeKind::Text => Ok("#text".to_owned()),
            NodeKind::ProcessingInstruction => self.columns.local_name[index]
                .clone()
                .ok_or(DomError::InvalidNode),
            NodeKind::Comment => Ok("#comment".to_owned()),
            NodeKind::DocumentType => Ok(self.columns.doctype[index]
                .as_ref()
                .ok_or(DomError::InvalidNode)?
                .name
                .clone()),
            NodeKind::DocumentFragment | NodeKind::ShadowRoot => {
                Ok("#document-fragment".to_owned())
            }
            NodeKind::Element => {
                let name = self.element_qualified_name_inner(index)?;
                // Spec: WHATWG DOM §4.4 — the ASCII-uppercase form is only for an
                // HTML-namespace element *in an HTML document*; the same element
                // adopted into an XML document reports its name verbatim.
                if self.columns.namespace[index] == Some(Namespace::Html) && self.is_html_document()
                {
                    Ok(name.to_ascii_uppercase())
                } else {
                    Ok(name)
                }
            }
            NodeKind::Vacant => Err(DomError::InvalidNode),
        }
    }

    /// Element local name as stored: ASCII-lowercase for HTML elements, verbatim for other
    /// namespaces.
    ///
    /// Spec: WHATWG DOM §4.6 `Element.localName`. The selector engine needs the local name
    /// and namespace separately; `Node.nodeName` cannot serve because it uppercases HTML
    /// names and thus loses the distinction between `localName` and a foreign-content name.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not an element.
    pub fn element_local_name(&self, node: NodeSlot) -> Result<&str, DomError> {
        let index = self.require_element(node)?;
        self.columns.local_name[index]
            .as_deref()
            .ok_or(DomError::InvalidNode)
    }

    /// Element namespace as the [`Namespace`] fast-path enum.
    ///
    /// Spec: WHATWG DOM §4.6 `Element.namespaceURI`. Every element is in a namespace in this
    /// tree; HTML-document elements created by [`Self::create_element`] use
    /// [`Namespace::Html`]. An element in the null namespace or in an arbitrary
    /// namespace has no enum value, so this reports [`DomError::NotSupported`];
    /// use [`Self::element_namespace_uri`] for the full URI (including `None` for
    /// the null namespace).
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not an element, or
    /// [`DomError::NotSupported`] when the namespace is not `HTML`, `SVG`, or
    /// `MathML`.
    pub fn element_namespace(&self, node: NodeSlot) -> Result<Namespace, DomError> {
        let index = self.require_element(node)?;
        self.columns.namespace[index].ok_or(DomError::NotSupported)
    }

    /// Element namespace URI, or `None` for the null namespace.
    ///
    /// Spec: WHATWG DOM §4.6 `Element.namespaceURI`. Elements created by
    /// [`Self::create_element_ns_uri`] with an arbitrary URI report that URI;
    /// elements created with a `None` or empty namespace report `None`.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not an element.
    pub fn element_namespace_uri(&self, node: NodeSlot) -> Result<Option<&str>, DomError> {
        let index = self.require_element(node)?;
        if let Some(namespace) = self.columns.namespace[index] {
            return Ok(Some(namespace.as_uri()));
        }
        Ok(self.columns.namespace_uri[index].as_deref())
    }

    /// Element namespace prefix, or `None` when the qualified name had none.
    ///
    /// Spec: WHATWG DOM §4.4 `Node.prefix` and §4.6 `Element.prefix`.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not an element.
    pub fn element_prefix(&self, node: NodeSlot) -> Result<Option<&str>, DomError> {
        let index = self.require_element(node)?;
        Ok(self.columns.prefix[index].as_deref())
    }

    /// Element qualified name: `prefix:local` when a prefix is present.
    ///
    /// Spec: WHATWG DOM §4.9 (an element's qualified name). `Element.tagName` and
    /// `Node.nodeName` report this value, ASCII-uppercased for HTML elements.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not an element.
    pub fn element_qualified_name(&self, node: NodeSlot) -> Result<String, DomError> {
        let index = self.require_element(node)?;
        self.element_qualified_name_inner(index)
    }

    pub(crate) fn element_qualified_name_inner(&self, index: usize) -> Result<String, DomError> {
        let local = self.columns.local_name[index]
            .as_deref()
            .ok_or(DomError::InvalidNode)?;
        Ok(match self.columns.prefix[index].as_deref() {
            Some(prefix) => format!("{prefix}:{local}"),
            None => local.to_owned(),
        })
    }

    /// `Node.textContent` getter for a document, element, fragment, character data,
    /// or document type.
    ///
    /// Spec: WHATWG DOM §4.4, get text content. Element and fragment results
    /// concatenate light descendant `Text` data in tree order, so comments and
    /// doctypes contribute nothing. A document returns the empty string here; the
    /// JavaScript binding substitutes `null`, as the interface requires, without
    /// making this data API nullable. A document type follows the same convention:
    /// the interface reports `null` and this data layer returns the empty string.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot or missing text row.
    pub fn text_content(&self, node: NodeSlot) -> Result<String, DomError> {
        let index = self.must(node)?;
        match self.columns.kind[index] {
            NodeKind::Document | NodeKind::DocumentType => Ok(String::new()),
            NodeKind::Text | NodeKind::ProcessingInstruction | NodeKind::Comment => {
                Ok(self.character_data_at(index)?.to_owned())
            }
            NodeKind::Element | NodeKind::DocumentFragment | NodeKind::ShadowRoot => {
                // Spec: WHATWG DOM §4.4, get text content. A template element
                // contributes its template contents, not its light children.
                let root = self.template_contents(node)?.unwrap_or(node);
                let mut text = String::new();
                let mut pending = self.children(root);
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
                        NodeKind::ProcessingInstruction
                        | NodeKind::Comment
                        | NodeKind::DocumentType
                        | NodeKind::Document
                        | NodeKind::Vacant => {}
                    }
                }
                Ok(text)
            }
            NodeKind::Vacant => Err(DomError::InvalidNode),
        }
    }

    /// `Node.textContent` setter.
    ///
    /// Spec: WHATWG DOM §4.4, set text content. A document or document type is a
    /// no-op. A text or comment node is wholly replaced through
    /// [`Document::replace_data`], so character-data mutation records and live range
    /// boundaries stay consistent. An element or fragment replaces its children with
    /// one text node, or none when `text` is empty.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot, or a tree mutation error.
    pub fn set_text_content(&mut self, node: NodeSlot, text: &str) -> Result<(), DomError> {
        let index = self.must(node)?;
        match self.columns.kind[index] {
            NodeKind::Document | NodeKind::DocumentType => Ok(()),
            NodeKind::Text | NodeKind::ProcessingInstruction | NodeKind::Comment => {
                let length = self.node_length(node)?;
                self.replace_data(node, 0, length, text)
            }
            NodeKind::Element | NodeKind::DocumentFragment | NodeKind::ShadowRoot => {
                // Spec: WHATWG DOM §4.4, string replace all. A template element's
                // text lives in its template contents.
                let target = self.template_contents(node)?.unwrap_or(node);
                let child = if text.is_empty() {
                    None
                } else {
                    Some(self.create_text(text)?)
                };
                self.replace_all(target, child)
            }
            NodeKind::Vacant => Err(DomError::InvalidNode),
        }
    }

    /// First element in tree order whose `id` attribute equals `id`.
    ///
    /// Spec: WHATWG DOM §4.5 `getElementById`. Only the document's light
    /// descendants are searched; shadow trees are separate trees and are not
    /// entered. Backed by the live document ID index (`O(1)` when unique).
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] when a traversed slot is stale.
    pub fn get_element_by_id(&self, id: &str) -> Result<Option<NodeSlot>, DomError> {
        let Some(bucket) = self.indexes.id_bucket(&self.atoms, id) else {
            return Ok(None);
        };
        if let Some(single) = bucket.single() {
            return Ok(Some(single));
        }
        let mut best: Option<NodeSlot> = None;
        bucket.for_each(|candidate| {
            best = match best {
                None => Some(candidate),
                Some(current) if self.compare_tree_order(candidate, current) == Ordering::Less => {
                    Some(candidate)
                }
                Some(current) => Some(current),
            };
        });
        Ok(best)
    }

    /// Live light-document-tree candidate bucket for `id` (non-empty only).
    #[must_use]
    pub fn id_candidates(&self, id: &str) -> Option<&SlotBucket> {
        self.indexes.id_bucket(&self.atoms, id)
    }

    /// Live light-document-tree candidate bucket for a single `class` token.
    #[must_use]
    pub fn class_candidates(&self, class: &str) -> Option<&SlotBucket> {
        self.indexes.class_bucket(&self.atoms, class)
    }

    /// Live light-document-tree candidate bucket for an ASCII-lowercased tag name.
    #[must_use]
    pub fn tag_candidates(&self, tag_lower: &str) -> Option<&SlotBucket> {
        self.indexes.tag_bucket(&self.atoms, tag_lower)
    }

    /// Whether `node` is currently connected under [`Self::root`] in the light DOM tree.
    #[must_use]
    pub fn is_in_document_tree(&self, node: NodeSlot) -> bool {
        self.must(node)
            .is_ok_and(|index| self.indexes.is_in_doc_tree(index))
    }

    /// Interned local-name atom for an element, if interned.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `element` is not an element.
    pub fn element_local_name_atom(&self, element: NodeSlot) -> Result<Option<Atom>, DomError> {
        let index = self.require_element(element)?;
        Ok(match self.columns.local_name_atom.get(index) {
            Some(Some(crate::storage::InternedStr::Atom(atom))) => Some(*atom),
            _ => None,
        })
    }

    /// Cached non-empty `id` attribute slice for `element`.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `element` is not an element.
    pub fn element_id(&self, element: NodeSlot) -> Result<Option<&str>, DomError> {
        let index = self.require_element(element)?;
        Ok(self
            .columns
            .attrs
            .get(index)
            .and_then(Option::as_deref)
            .and_then(|list| list.id.as_ref())
            .map(|id| id.as_str(&self.atoms)))
    }

    /// Zero-allocation class token check against pre-split interned class atoms.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `element` is not an element.
    pub fn has_class_token(
        &self,
        element: NodeSlot,
        token: &str,
        fold_case: bool,
    ) -> Result<bool, DomError> {
        let index = self.require_element(element)?;
        Ok(self
            .columns
            .attrs
            .get(index)
            .and_then(Option::as_deref)
            .is_some_and(|list| list.has_class_token(&self.atoms, token, fold_case)))
    }

    /// Precomputed `#id` and `.class` Bloom bits for `element`.
    #[must_use]
    pub fn element_attr_bloom_bits(&self, element: NodeSlot) -> u128 {
        self.must(element)
            .ok()
            .and_then(|index| self.columns.attrs.get(index)?.as_deref())
            .map_or(0, |list| list.bloom_bits)
    }

    /// First attribute value matching `local_name` in any namespace.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `element` is not an element.
    pub fn attribute_by_local_name(
        &self,
        element: NodeSlot,
        local_name: &str,
    ) -> Result<Option<&str>, DomError> {
        let index = self.require_element(element)?;
        Ok(self.attribute_local_at(index, local_name))
    }

    /// Whether `node` is a strict descendant of `ancestor` in light-DOM tree order.
    #[must_use]
    pub fn is_descendant_of(&self, node: NodeSlot, ancestor: NodeSlot) -> bool {
        let limit = self.columns.kind.len().saturating_add(1);
        let mut cursor = self
            .must(node)
            .ok()
            .and_then(|idx| self.columns.parent[idx]);
        for _ in 0..limit {
            let Some(current) = cursor else {
                return false;
            };
            if current == ancestor {
                return true;
            }
            cursor = self
                .must(current)
                .ok()
                .and_then(|idx| self.columns.parent[idx]);
        }
        false
    }

    /// Compares two nodes in the same light tree by preorder tree order.
    #[must_use]
    pub fn compare_tree_order(&self, a: NodeSlot, b: NodeSlot) -> Ordering {
        if a == b {
            return Ordering::Equal;
        }
        let path_a = self.ancestor_chain_to_root(a);
        let path_b = self.ancestor_chain_to_root(b);
        let min_len = path_a.len().min(path_b.len());
        let mut common = 0usize;
        while common < min_len
            && path_a[path_a.len() - 1 - common] == path_b[path_b.len() - 1 - common]
        {
            common += 1;
        }
        if common == path_a.len() {
            return Ordering::Less;
        }
        if common == path_b.len() {
            return Ordering::Greater;
        }
        let child_a = path_a[path_a.len() - 1 - common];
        let child_b = path_b[path_b.len() - 1 - common];
        let mut cursor = self
            .must(child_a)
            .ok()
            .and_then(|idx| self.columns.next[idx]);
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            let Some(sib) = cursor else {
                break;
            };
            if sib == child_b {
                return Ordering::Less;
            }
            cursor = self.must(sib).ok().and_then(|idx| self.columns.next[idx]);
        }
        Ordering::Greater
    }

    fn ancestor_chain_to_root(&self, mut node: NodeSlot) -> Vec<NodeSlot> {
        let mut chain = Vec::with_capacity(8);
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            chain.push(node);
            let Some(parent) = self
                .must(node)
                .ok()
                .and_then(|idx| self.columns.parent[idx])
            else {
                break;
            };
            node = parent;
        }
        chain
    }

    /// A node's length: UTF-16 code units in character data, or the child count.
    ///
    /// Spec: WHATWG DOM §4.2, node length. Text and comment rows report their data
    /// length; a document type has no children, so it reports zero and cannot anchor
    /// an internal boundary point (§5.6 rejects doctype boundary nodes). The result is
    /// the upper bound for a boundary point anchored on `node`.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot, [`DomError::Capacity`]
    /// when the child count does not fit in `u32`, or an encoding error when the
    /// stored text is not valid UTF-8.
    pub fn node_length(&self, node: NodeSlot) -> Result<u32, DomError> {
        let index = self.must(node)?;
        match self.columns.kind[index] {
            NodeKind::Text | NodeKind::ProcessingInstruction | NodeKind::Comment => {
                crate::editing::unit_len(self.character_data_at(index)?)
            }
            NodeKind::DocumentType => Ok(0),
            NodeKind::Document
            | NodeKind::Element
            | NodeKind::DocumentFragment
            | NodeKind::ShadowRoot
            | NodeKind::Vacant => {
                u32::try_from(self.children(node).len()).map_err(|_| DomError::Capacity)
            }
        }
    }

    /// Clones this `Document` into a fresh [`Document`] instance, copying
    /// `quirks_mode` and, when `subtree` is `true`, every child and template
    /// subtree in document order.
    ///
    /// Spec: WHATWG DOM §4.2.2 (`Document` cloning).
    ///
    /// # Errors
    /// Returns a DOM error on invalid links or capacity exhaustion.
    pub fn clone_document(&self, subtree: bool) -> Result<Self, DomError> {
        let mut dest = Self::new()?;
        dest.quirks_mode = self.quirks_mode;
        if subtree {
            let root = dest.root();
            for child in self.children(self.root_node) {
                let cloned = self.clone_node_into(&mut dest, child, true)?;
                dest.append_child(root, cloned)?;
            }
        }
        Ok(dest)
    }

    /// Clones `node` (and its subtree when `subtree` is true) into `dest`
    /// (WHATWG DOM §4.5, `Document.importNode`).
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot, [`DomError::NotSupported`]
    /// for a document or shadow root, or a table allocation error.
    pub fn clone_node_into(
        &self,
        dest: &mut Self,
        node: NodeSlot,
        subtree: bool,
    ) -> Result<NodeSlot, DomError> {
        self.clone_node_into_impl(dest, node, subtree, None)
    }

    /// Deep-clones `node`'s subtree into `dest` and returns `(new_root, mapping)`
    /// containing `(source_slot, dest_slot)` for every cloned node in preorder.
    ///
    /// Spec: WHATWG DOM §4.2.3 ("adopt") & §4.5 (`Document.adoptNode`).
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot, [`DomError::NotSupported`]
    /// for a document or shadow root, or a table allocation error.
    pub fn clone_subtree_into_with_map(
        &self,
        dest: &mut Self,
        node: NodeSlot,
    ) -> Result<(NodeSlot, Vec<(NodeSlot, NodeSlot)>), DomError> {
        let mut mapping = Vec::new();
        let root = self.clone_node_into_impl(dest, node, true, Some(&mut mapping))?;
        Ok((root, mapping))
    }

    fn clone_node_into_impl(
        &self,
        dest: &mut Self,
        node: NodeSlot,
        subtree: bool,
        mut mapping: Option<&mut Vec<(NodeSlot, NodeSlot)>>,
    ) -> Result<NodeSlot, DomError> {
        let index = self.must(node)?;
        let clone = match self.columns.kind[index] {
            NodeKind::Text if self.is_cdata(index) => {
                let data = self.columns.text[index]
                    .as_deref()
                    .ok_or(DomError::InvalidNode)?;
                dest.create_cdata_section_raw(data)?
            }
            NodeKind::Text => {
                let data = self.columns.text[index]
                    .as_deref()
                    .ok_or(DomError::InvalidNode)?;
                dest.create_text(data)?
            }
            NodeKind::ProcessingInstruction => {
                let target = self.columns.local_name[index]
                    .as_deref()
                    .ok_or(DomError::InvalidNode)?;
                let data = self.columns.comment[index]
                    .as_deref()
                    .ok_or(DomError::InvalidNode)?;
                dest.create_processing_instruction_raw(target, data)?
            }
            NodeKind::Comment => {
                let data = self.columns.comment[index]
                    .as_deref()
                    .ok_or(DomError::InvalidNode)?;
                dest.create_comment(data)?
            }
            NodeKind::DocumentType => {
                let data = self.columns.doctype[index]
                    .as_ref()
                    .ok_or(DomError::InvalidNode)?;
                dest.create_document_type(&data.name, &data.public_id, &data.system_id)?
            }
            NodeKind::Element => {
                let namespace = self.columns.namespace[index];
                let namespace_uri = self.columns.namespace_uri[index].clone();
                let prefix = self.columns.prefix[index].clone();
                let name = self.columns.local_name[index]
                    .clone()
                    .ok_or(DomError::InvalidNode)?;
                let clone = dest.create_node(NodeKind::Element)?;
                let clone_index = dest.must(clone)?;
                dest.columns.namespace[clone_index] = namespace;
                dest.columns.namespace_uri[clone_index] = namespace_uri;
                dest.columns.prefix[clone_index] = prefix;
                dest.columns.local_name[clone_index] = Some(name.clone());
                dest.columns.ce_state[clone_index] = self.columns.ce_state[index];
                dest.columns.ce_definition[clone_index] = self.columns.ce_definition[index];
                for attr in self.attribute_pairs_ns(node)? {
                    if let Some(ns) = attr.namespace.as_deref() {
                        dest.write_attribute_ns_raw(
                            clone,
                            Some(ns),
                            attr.prefix.as_deref(),
                            &attr.local_name,
                            &attr.value,
                        )?;
                    } else {
                        dest.write_attribute_raw(clone, &attr.name, &attr.value)?;
                    }
                }
                if namespace == Some(Namespace::Html) && name == "template" {
                    let contents = dest.create_document_fragment()?;
                    dest.columns.template[clone_index] = Some(contents);
                }
                clone
            }
            NodeKind::DocumentFragment => dest.create_document_fragment()?,
            NodeKind::Document | NodeKind::ShadowRoot | NodeKind::Vacant => {
                return Err(DomError::NotSupported);
            }
        };
        if let Some(map) = mapping.as_deref_mut() {
            map.push((node, clone));
        }
        if subtree {
            for child in self.children(node) {
                let child_clone =
                    self.clone_node_into_impl(dest, child, true, mapping.as_deref_mut())?;
                dest.append_child(clone, child_clone)?;
            }
            if let Some(source_contents) = self.template_contents(node)? {
                let clone_contents = dest
                    .template_contents(clone)?
                    .ok_or(DomError::InvalidNode)?;
                if let Some(map) = mapping.as_deref_mut() {
                    map.push((source_contents, clone_contents));
                }
                for child in self.children(source_contents) {
                    let child_clone =
                        self.clone_node_into_impl(dest, child, true, mapping.as_deref_mut())?;
                    dest.append_child(clone_contents, child_clone)?;
                }
            }
        }
        Ok(clone)
    }

    /// Clones `node`, optionally including its subtree.
    ///
    /// Spec: WHATWG DOM §4.2.2, clone a node, and §4.4, cloning a single node.
    /// Element attributes, namespace, local name, text and comment data, document
    /// type name and identifiers, and custom element state and definition are copied.
    /// Shadow roots are not cloned (spec throws `NotSupportedError`), and a
    /// document is not clonable while this value owns one `GC` heap per document.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot, [`DomError::NotSupported`]
    /// for a document or shadow root, or a table allocation error.
    pub fn clone_node(&mut self, node: NodeSlot, subtree: bool) -> Result<NodeSlot, DomError> {
        let index = self.must(node)?;
        let clone = match self.columns.kind[index] {
            NodeKind::Text if self.is_cdata(index) => {
                let data = self.columns.text[index]
                    .clone()
                    .ok_or(DomError::InvalidNode)?;
                self.create_cdata_section_raw(&data)?
            }
            NodeKind::Text => {
                let data = self.columns.text[index]
                    .clone()
                    .ok_or(DomError::InvalidNode)?;
                self.create_text(&data)?
            }
            NodeKind::ProcessingInstruction => {
                let target = self.columns.local_name[index]
                    .clone()
                    .ok_or(DomError::InvalidNode)?;
                let data = self.columns.comment[index]
                    .clone()
                    .ok_or(DomError::InvalidNode)?;
                self.create_processing_instruction_raw(&target, &data)?
            }
            NodeKind::Comment => {
                let data = self.columns.comment[index]
                    .clone()
                    .ok_or(DomError::InvalidNode)?;
                self.create_comment(&data)?
            }
            NodeKind::DocumentType => {
                let data = self.columns.doctype[index]
                    .clone()
                    .ok_or(DomError::InvalidNode)?;
                self.create_document_type(&data.name, &data.public_id, &data.system_id)?
            }
            NodeKind::Element => {
                let namespace = self.columns.namespace[index];
                let namespace_uri = self.columns.namespace_uri[index].clone();
                let prefix = self.columns.prefix[index].clone();
                let name = self.columns.local_name[index]
                    .clone()
                    .ok_or(DomError::InvalidNode)?;
                let clone = self.create_node(NodeKind::Element)?;
                let clone_index = self.must(clone)?;
                self.columns.namespace[clone_index] = namespace;
                self.columns.namespace_uri[clone_index] = namespace_uri;
                self.columns.prefix[clone_index] = prefix;
                self.columns.local_name[clone_index] = Some(name.clone());
                let name_atom = self.columns.local_name_atom[index].clone();
                let lower_atom = self.columns.local_name_lower_atom[index].clone();
                self.columns.local_name_atom[clone_index] = name_atom;
                self.columns.local_name_lower_atom[clone_index] = lower_atom;
                self.columns.ce_state[clone_index] = self.columns.ce_state[index];
                self.columns.ce_definition[clone_index] = self.columns.ce_definition[index];
                self.copy_attributes(index, clone_index)?;
                if namespace == Some(Namespace::Html) && name == "template" {
                    let contents = self.create_document_fragment()?;
                    self.columns.template[clone_index] = Some(contents);
                }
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
            // Template contents are a separate tree; clone them alongside the light
            // children so a cloned template keeps its parsed content.
            if let Some(source_contents) = self.template_contents(node)? {
                let clone_contents = self
                    .template_contents(clone)?
                    .ok_or(DomError::InvalidNode)?;
                for child in self.children(source_contents) {
                    let child_clone = self.clone_node(child, true)?;
                    self.append_child(clone_contents, child_clone)?;
                }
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

    /// Replaces every child of `parent` with `node` (if any).
    ///
    /// Spec: WHATWG DOM §4.2.3, replace all. Both halves run with the suppress
    /// observers flag and the operation queues one tree mutation record.
    ///
    /// # Errors
    /// Returns the insertion errors of `node`, or a table error.
    pub fn replace_all(
        &mut self,
        parent: NodeSlot,
        node: Option<NodeSlot>,
    ) -> Result<(), DomError> {
        let removed = self.children(parent);
        let added: Vec<NodeSlot> = match node {
            Some(node) => {
                let index = self.must(node)?;
                if self.columns.kind[index] == NodeKind::DocumentFragment {
                    self.children(node)
                } else {
                    vec![node]
                }
            }
            None => Vec::new(),
        };
        for child in &removed {
            self.remove_node(*child, true)?;
        }
        if let Some(node) = node {
            self.insert_node(node, parent, None, true)?;
        }
        self.queue_child_list(parent, &added, &removed, None, None);
        Ok(())
    }

    /// Replaces `child` with `node` inside `parent`.
    ///
    /// Spec: WHATWG DOM §4.2.3, replace. `node` need not already be a child;
    /// unlike pre-insert, the reference point is `child`'s next sibling, captured
    /// before `child` leaves the tree.
    ///
    /// # Errors
    /// Returns [`DomError::HierarchyRequest`] when `parent` cannot hold children
    /// or the insertion violates a document constraint, and [`DomError::NotFound`]
    /// when `child` is not a child of `parent`.
    pub fn replace_child(
        &mut self,
        parent: NodeSlot,
        node: NodeSlot,
        child: NodeSlot,
    ) -> Result<NodeSlot, DomError> {
        // Spec: WHATWG DOM §4.2.3, replace child step 1 — the full pre-insertion
        // validity check, in the spec's own order.
        self.ensure_pre_insert(parent, node, Some(child))?;
        let node_index = self.must(node)?;
        let child_index = self.must(child)?;
        // Steps 9–14 — one tree mutation
        // record for the whole replacement, with both halves suppressed.
        let after_node = self.columns.next[node_index];
        let mut reference = self.columns.next[child_index];
        // When `node` sat directly after `child`, removing `child` leaves the
        // reference pointing at the (soon to be detached) node itself, so seat it
        // at the node's own next sibling instead.
        if reference == Some(node) {
            reference = after_node;
        }
        let previous = self.columns.previous[child_index];
        self.remove_node(child, true)?;
        self.insert_node(node, parent, reference, true)?;
        self.queue_child_list(parent, &[node], &[child], previous, reference);
        Ok(child)
    }

    /// Whether `node` is `ancestor` or one of its descendants in tree order.
    ///
    /// Spec: WHATWG DOM §4.4, `Node.contains`. This is the inclusive-descendant
    /// relation; a shadow root is not a child of its host, so it is not reached.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot.
    pub fn contains(&self, ancestor: NodeSlot, node: NodeSlot) -> Result<bool, DomError> {
        self.must(ancestor)?;
        self.must(node)?;
        let limit = self.columns.kind.len().saturating_add(1);
        let mut cursor = Some(node);
        let mut steps = 0;
        while let Some(current) = cursor {
            if current == ancestor {
                return Ok(true);
            }
            steps += 1;
            if steps > limit {
                return Err(DomError::InvalidNode);
            }
            let index = self.must(current)?;
            cursor = self.columns.parent[index];
        }
        Ok(false)
    }

    /// Sets an unnamespaced attribute. HTML elements store an ASCII-lowercase name.
    ///
    /// Spec: WHATWG DOM §4.9 `setAttribute` and the attribute change steps.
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
        // Spec: WHATWG DOM §4.9 — `setAttribute` matches an existing attribute
        // by qualified name even when that attribute is in a namespace, and
        // changes only its value.
        let located = self.locate_attribute_by_qualified_name(index, &stored);
        let (old, local_name, attr_namespace) = match &located {
            Some((position, prev, local_name)) => (
                Some(prev.clone()),
                local_name.clone(),
                self.columns
                    .attrs
                    .get(index)
                    .and_then(Option::as_deref)
                    .and_then(|list| list.entries.get(*position))
                    .and_then(|entry| entry.namespace.as_ref())
                    .map(|ns| ns.as_str(&self.atoms).to_owned()),
            ),
            None => (None, stored, None),
        };
        match located {
            Some((position, _, _)) => {
                self.update_attribute_at_offset(element, index, position, value);
            }
            None => self.write_attribute(index, &local_name, value)?,
        }
        // Spec: WHATWG DOM §4.9 "set an attribute value" always changes the
        // attribute, even when the value is identical, so a record is queued
        // unconditionally (a same-value `classList.replace` still mutates).
        self.queue_attribute(element, &local_name, None, old.clone());
        self.note_attribute(element, &local_name, old.clone(), Some(value.to_owned()));
        self.record_delta(crate::DomDelta::AttributeChanged {
            element,
            namespace: attr_namespace,
            local_name: local_name.clone(),
            old_value: old.clone(),
            new_value: Some(value.to_owned()),
        });
        self.forms_attribute_changed(element, &local_name, old.as_deref(), Some(value))?;
        if local_name == "popover" {
            self.popover_attribute_changed(element, old.as_deref(), Some(value))?;
        }
        if local_name == "open" {
            self.dialog_open_attribute_changed(element, old.as_deref(), Some(value))?;
        }
        if local_name == "open" || local_name == "name" {
            self.details_attribute_changed(element, &local_name, old.as_deref(), Some(value))?;
        }
        self.html_attribute_changed(element, &local_name, old.as_deref(), Some(value))?;
        Ok(())
    }

    /// Sets a namespaced attribute.
    ///
    /// Spec: WHATWG DOM §4.9 `setAttributeNS`, §1.4 validate and extract. The
    /// prefix and local name are split at the first U+003A COLON and identity is
    /// `(namespace, local name)`, so the same local name in two namespaces can
    /// coexist. An existing attribute keeps its list position and prefix; only
    /// its value changes.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidCharacter`] for an invalid prefix or local
    /// name, [`DomError::Namespace`] for a namespace constraint violation, or
    /// [`DomError::TypeMismatch`] when `element` is not an element.
    pub fn set_attribute_ns(
        &mut self,
        element: NodeSlot,
        uri: Option<&str>,
        qualified_name: &str,
        value: &str,
    ) -> Result<(), DomError> {
        let index = self.require_element(element)?;
        let attribute = self.create_attribute_ns(uri, qualified_name, value)?;
        let namespace = attribute.namespace.clone();
        let old = self
            .attribute_ns_at(index, namespace.as_deref(), &attribute.local_name)
            .map(str::to_owned);
        self.write_attribute_ns(
            index,
            namespace.as_deref(),
            attribute.prefix.as_deref(),
            &attribute.local_name,
            value,
        )?;
        // Spec: WHATWG DOM §4.9 "set an attribute value" always changes the
        // attribute, even when the value is identical.
        self.queue_attribute(
            element,
            &attribute.local_name,
            namespace.as_deref(),
            old.clone(),
        );
        self.note_attribute(
            element,
            &attribute.local_name,
            old.clone(),
            Some(value.to_owned()),
        );
        self.record_delta(crate::DomDelta::AttributeChanged {
            element,
            namespace: namespace.clone(),
            local_name: attribute.local_name.clone(),
            old_value: old.clone(),
            new_value: Some(value.to_owned()),
        });
        // WHATWG HTML's attribute change steps only act on attributes in no
        // namespace; a namespaced `style` or `open` must not reach them.
        if namespace.is_none() {
            self.forms_attribute_changed(
                element,
                &attribute.local_name,
                old.as_deref(),
                Some(value),
            )?;
            if attribute.local_name == "popover" {
                self.popover_attribute_changed(element, old.as_deref(), Some(value))?;
            }
            if attribute.local_name == "open" {
                self.dialog_open_attribute_changed(element, old.as_deref(), Some(value))?;
            }
            if attribute.local_name == "open" || attribute.local_name == "name" {
                self.details_attribute_changed(
                    element,
                    &attribute.local_name,
                    old.as_deref(),
                    Some(value),
                )?;
            }
            self.html_attribute_changed(
                element,
                &attribute.local_name,
                old.as_deref(),
                Some(value),
            )?;
        }
        Ok(())
    }

    /// Removes an unnamespaced attribute. Missing names are a no-op.
    ///
    /// Spec: WHATWG DOM §4.9 remove an attribute by name.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidCharacter`] or [`DomError::TypeMismatch`].
    pub fn remove_attribute(&mut self, element: NodeSlot, name: &str) -> Result<(), DomError> {
        let index = self.require_element(element)?;
        let stored = self.attribute_name(index, name)?;
        let Some(old) = self.take_attribute(index, &stored)? else {
            return Ok(());
        };
        self.queue_attribute(element, &stored, None, Some(old.clone()));
        self.note_attribute(element, &stored, Some(old.clone()), None);
        self.record_delta(crate::DomDelta::AttributeChanged {
            element,
            namespace: None,
            local_name: stored.clone(),
            old_value: Some(old.clone()),
            new_value: None,
        });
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

    /// Whether `node` is a `ProcessingInstruction` row.
    fn is_processing_instruction(&self, index: usize) -> bool {
        self.columns.kind[index] == NodeKind::ProcessingInstruction
    }

    /// Validates a processing instruction's pseudo-attribute name.
    ///
    /// Spec: WICG declarative-partial-updates — names must match XML's `Name`
    /// production and are matched case-sensitively (a processing instruction is
    /// not an HTML element).
    #[allow(clippy::unused_self)]
    fn pi_attribute_name(&self, name: &str) -> Result<String, DomError> {
        if !crate::name::valid_xml_name(name) {
            return Err(DomError::InvalidCharacter);
        }
        Ok(name.to_owned())
    }

    fn pi_attribute_pairs(&self, index: usize) -> Result<Vec<(String, String)>, DomError> {
        let data = self.columns.comment[index]
            .as_deref()
            .ok_or(DomError::InvalidNode)?;
        Ok(crate::name::parse_pseudo_attributes(data))
    }

    /// Rewrites a processing instruction's data from `pairs` and queues the
    /// `characterData` record the mutation is observable through.
    ///
    /// Spec: WICG declarative-partial-updates ("update data from attributes") with
    /// WHATWG DOM §4.4 (`CharacterData` mutation records).
    fn write_pi_attributes(
        &mut self,
        node: NodeSlot,
        pairs: &[(String, String)],
    ) -> Result<(), DomError> {
        // Going through `replace_data` keeps live range boundaries and the
        // `characterData` record consistent with a data edit, which is what the
        // change is.
        let length = self.node_length(node)?;
        let data = crate::name::serialize_pseudo_attributes(pairs);
        self.replace_data(node, 0, length, &data)
    }

    /// `getAttribute` on a processing instruction.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidCharacter`] for an invalid name or
    /// [`DomError::TypeMismatch`] when `node` is not a processing instruction.
    pub fn pi_attribute(&self, node: NodeSlot, name: &str) -> Result<Option<String>, DomError> {
        let index = self.must(node)?;
        if !self.is_processing_instruction(index) {
            return Err(DomError::TypeMismatch);
        }
        let name = self.pi_attribute_name(name)?;
        Ok(self
            .pi_attribute_pairs(index)?
            .into_iter()
            .find(|(existing, _)| *existing == name)
            .map(|(_, value)| value))
    }

    /// `hasAttribute` on a processing instruction.
    ///
    /// # Errors
    /// Same conditions as [`Self::pi_attribute`].
    pub fn pi_has_attribute(&self, node: NodeSlot, name: &str) -> Result<bool, DomError> {
        self.pi_attribute(node, name).map(|value| value.is_some())
    }

    /// `getAttributeNames` on a processing instruction, in data order.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not a processing instruction.
    pub fn pi_attribute_names(&self, node: NodeSlot) -> Result<Vec<String>, DomError> {
        let index = self.must(node)?;
        if !self.is_processing_instruction(index) {
            return Err(DomError::TypeMismatch);
        }
        Ok(self
            .pi_attribute_pairs(index)?
            .into_iter()
            .map(|(name, _)| name)
            .collect())
    }

    /// `hasAttributes` on a processing instruction.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not a processing instruction.
    pub fn pi_has_attributes(&self, node: NodeSlot) -> Result<bool, DomError> {
        Ok(!self.pi_attribute_names(node)?.is_empty())
    }

    /// `setAttribute` on a processing instruction: validates both halves, then
    /// appends or updates in place.
    ///
    /// Spec: WICG declarative-partial-updates — an existing name keeps its
    /// position, a new name is appended to the end of the data.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidCharacter`] for a name outside XML's `Name` or a
    /// value outside XML's `Char`, and [`DomError::TypeMismatch`] for a non-instruction.
    pub fn pi_set_attribute(
        &mut self,
        node: NodeSlot,
        name: &str,
        value: &str,
    ) -> Result<(), DomError> {
        let index = self.must(node)?;
        if !self.is_processing_instruction(index) {
            return Err(DomError::TypeMismatch);
        }
        let name = self.pi_attribute_name(name)?;
        if !crate::name::valid_xml_char_value(value) {
            return Err(DomError::InvalidCharacter);
        }
        let mut pairs = self.pi_attribute_pairs(index)?;
        match pairs.iter_mut().find(|(existing, _)| *existing == name) {
            Some(pair) => value.clone_into(&mut pair.1),
            None => pairs.push((name, value.to_owned())),
        }
        self.write_pi_attributes(node, &pairs)
    }

    /// `removeAttribute` on a processing instruction.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidCharacter`] for an invalid name, or
    /// [`DomError::TypeMismatch`] when `node` is not a processing instruction.
    pub fn pi_remove_attribute(&mut self, node: NodeSlot, name: &str) -> Result<(), DomError> {
        let index = self.must(node)?;
        if !self.is_processing_instruction(index) {
            return Err(DomError::TypeMismatch);
        }
        let name = self.pi_attribute_name(name)?;
        let mut pairs = self.pi_attribute_pairs(index)?;
        let before = pairs.len();
        pairs.retain(|(existing, _)| *existing != name);
        if pairs.len() == before {
            return Ok(());
        }
        self.write_pi_attributes(node, &pairs)
    }

    /// `toggleAttribute` on a processing instruction. `force` decides the target
    /// state; the empty value a toggle writes is always a valid one.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidCharacter`] for an invalid name, or
    /// [`DomError::TypeMismatch`] when `node` is not a processing instruction.
    pub fn pi_toggle_attribute(
        &mut self,
        node: NodeSlot,
        name: &str,
        force: Option<bool>,
    ) -> Result<bool, DomError> {
        let index = self.must(node)?;
        if !self.is_processing_instruction(index) {
            return Err(DomError::TypeMismatch);
        }
        let name = self.pi_attribute_name(name)?;
        let present = self
            .pi_attribute_pairs(index)?
            .iter()
            .any(|(existing, _)| *existing == name);
        match force {
            Some(true) if present => Ok(true),
            Some(false) if !present => Ok(false),
            Some(true) => {
                self.pi_set_attribute(node, &name, "")?;
                Ok(true)
            }
            Some(false) => {
                self.pi_remove_attribute(node, &name)?;
                Ok(false)
            }
            None => {
                if present {
                    self.pi_remove_attribute(node, &name)?;
                    return Ok(false);
                }
                self.pi_set_attribute(node, &name, "")?;
                Ok(true)
            }
        }
    }

    /// Removes a namespaced attribute. Missing attributes are a no-op.
    ///
    /// Spec: WHATWG DOM §4.9 remove an attribute by namespace and local name.
    /// An empty namespace URI means the null namespace; the local name is used
    /// verbatim, so `("urn:x", "p:name")` removes an attribute whose local name
    /// is `p:name`, not one whose prefix is `p`.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `element` is not an element.
    pub fn remove_attribute_ns(
        &mut self,
        element: NodeSlot,
        uri: Option<&str>,
        local_name: &str,
    ) -> Result<(), DomError> {
        let index = self.require_element(element)?;
        let namespace = normalize_namespace(uri);
        let Some(old) = self.take_attribute_ns(index, namespace, local_name)? else {
            return Ok(());
        };
        // Spec: WHATWG DOM §4.9, a removal record carries the local name and
        // the (possibly null) namespace.
        self.queue_attribute(element, local_name, namespace, Some(old.clone()));
        self.note_attribute(element, local_name, Some(old.clone()), None);
        self.record_delta(crate::DomDelta::AttributeChanged {
            element,
            namespace: namespace.map(str::to_owned),
            local_name: local_name.to_owned(),
            old_value: Some(old.clone()),
            new_value: None,
        });
        if namespace.is_none() {
            self.forms_attribute_changed(element, local_name, Some(&old), None)?;
            if local_name == "popover" {
                self.popover_attribute_changed(element, Some(&old), None)?;
            }
            if local_name == "open" {
                self.dialog_open_attribute_changed(element, Some(&old), None)?;
            }
            if local_name == "open" || local_name == "name" {
                self.details_attribute_changed(element, local_name, Some(&old), None)?;
            }
            self.html_attribute_changed(element, local_name, Some(&old), None)?;
        }
        Ok(())
    }

    /// Attribute value by qualified name, if present.
    ///
    /// Spec: WHATWG DOM §4.9 `getAttribute`: the HTML namespace lowercases the
    /// name, and identity is the qualified name.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidCharacter`] or [`DomError::TypeMismatch`].
    pub fn attribute(&self, element: NodeSlot, name: &str) -> Result<Option<&str>, DomError> {
        let index = self.require_element(element)?;
        let stored = self.attribute_name(index, name)?;
        Ok(self.attribute_at(index, &stored))
    }

    /// Attribute value by namespace and local name, if present.
    ///
    /// Spec: WHATWG DOM §4.9 `getAttributeNS`: identity is
    /// `(namespace, local name)`, and the empty namespace URI is the null
    /// namespace.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `element` is not an element.
    pub fn get_attribute_ns(
        &self,
        element: NodeSlot,
        uri: Option<&str>,
        local_name: &str,
    ) -> Result<Option<&str>, DomError> {
        let index = self.require_element(element)?;
        Ok(self.attribute_ns_at(index, normalize_namespace(uri), local_name))
    }

    /// Whether an attribute with this namespace and local name exists.
    ///
    /// Spec: WHATWG DOM §4.9 `hasAttributeNS`.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `element` is not an element.
    pub fn has_attribute_ns(
        &self,
        element: NodeSlot,
        uri: Option<&str>,
        local_name: &str,
    ) -> Result<bool, DomError> {
        self.get_attribute_ns(element, uri, local_name)
            .map(|value| value.is_some())
    }

    /// Validates a namespaced attribute without attaching it.
    ///
    /// Spec: WHATWG DOM §4.9 `createAttributeNS` and §1.4 validate and extract
    /// with the `"attribute"` context. `Attr` wrappers are not part of this data
    /// layer, so the result is a value rather than a node.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidCharacter`] for an invalid prefix or local
    /// name, or [`DomError::Namespace`] for a namespace constraint violation.
    pub fn create_attribute_ns(
        &self,
        uri: Option<&str>,
        qualified_name: &str,
        value: &str,
    ) -> Result<AttributeValue, DomError> {
        let (namespace, prefix, local_name) =
            validate_qualified_name(uri, qualified_name, QualifiedNameContext::Attribute)?;
        Ok(AttributeValue::from_parts(
            namespace,
            prefix,
            local_name,
            value.to_owned(),
        ))
    }

    /// Validates a non-namespaced attribute without attaching it.
    ///
    /// Spec: WHATWG DOM §4.9 `createAttribute(localName)`. Unlike
    /// `createAttributeNS`, the name is used whole as both the qualified and
    /// local name with a null namespace and prefix: `"a:0"`, `":"`, and
    /// `"~"` are all accepted and only a name that is not a valid attribute
    /// local name (empty, whitespace, `/`, `=`, `>`, NUL) throws
    /// `InvalidCharacterError`. Case folding for HTML documents happens in the
    /// caller. `Attr` wrappers are not part of this data layer, so the result
    /// is a value rather than a node.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidCharacter`] when `name` is not a valid
    /// attribute local name.
    pub fn create_attribute(&self, name: &str, value: &str) -> Result<AttributeValue, DomError> {
        if !crate::name::valid_attribute_local_name(name) {
            return Err(DomError::InvalidCharacter);
        }
        Ok(AttributeValue::from_parts(
            None,
            None,
            name.to_owned(),
            value.to_owned(),
        ))
    }

    /// Ordered attribute names for an element, as stored.
    ///
    /// Spec: WHATWG DOM §4.6 `Element.getAttributeNames`. Names are the
    /// qualified names, so a parser-imported foreign attribute keeps its prefix
    /// (`xlink:href`, `xml:lang`) and round-trips through [`Self::attribute`].
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `element` is not an element.
    pub fn attribute_names(&self, element: NodeSlot) -> Result<Vec<String>, DomError> {
        Ok(self
            .attribute_pairs(element)?
            .into_iter()
            .map(|(name, _)| name)
            .collect())
    }

    /// [`Self::attribute_names`] under the interface method's name.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `element` is not an element.
    pub fn get_attribute_names(&self, element: NodeSlot) -> Result<Vec<String>, DomError> {
        self.attribute_names(element)
    }

    /// Ordered namespaced attribute snapshots, for `Attr` reflection.
    ///
    /// Spec: WHATWG DOM §4.9 (`Attr.namespaceURI`, `Attr.prefix`,
    /// `Attr.localName`, `Attr.name`, `Attr.value`).
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `element` is not an element.
    pub fn attribute_pairs_ns(&self, element: NodeSlot) -> Result<Vec<AttributeValue>, DomError> {
        let index = self.require_element(element)?;
        let Some(list) = self.columns.attrs.get(index).and_then(Option::as_deref) else {
            return Ok(Vec::new());
        };
        Ok(list
            .entries
            .iter()
            .map(|attr: &AttrEntry| attr.snapshot(&self.atoms))
            .collect())
    }

    /// Ordered `(name, value)` pairs for an element, as stored.
    ///
    /// Parser-imported elements keep their qualified foreign attribute names
    /// (`xlink:href`, `xml:lang`), so serialization can emit them unchanged.
    pub(crate) fn attribute_pairs(
        &self,
        element: NodeSlot,
    ) -> Result<Vec<(String, String)>, DomError> {
        let index = self.require_element(element)?;
        let Some(list) = self.columns.attrs.get(index).and_then(Option::as_deref) else {
            return Ok(Vec::new());
        };
        Ok(list
            .entries
            .iter()
            .map(|attr| {
                (
                    attr.name.as_str(&self.atoms).to_owned(),
                    attr.value.to_string(),
                )
            })
            .collect())
    }

    /// Creates one element row for the HTML fragment importer.
    ///
    /// The local name is kept verbatim: the parser records a token's tag name as the
    /// element's local name without splitting a `prefix:local` qualified name, and an
    /// arbitrary-namespace fragment element keeps the exact URI its context selected
    /// (WHATWG HTML §13.4). The empty string is the null namespace.
    pub(crate) fn import_element_ns_uri(
        &mut self,
        uri: &str,
        local: &str,
    ) -> Result<NodeSlot, DomError> {
        let (namespace, namespace_uri) = if uri.is_empty() {
            (None, None)
        } else if let Some(namespace) = Namespace::from_uri(uri) {
            (Some(namespace), None)
        } else {
            (None, Some(uri.to_owned()))
        };
        self.insert_element(namespace, namespace_uri, None, local)
    }

    /// Writes an already-qualified unnamespaced attribute name verbatim.
    ///
    /// Used by the HTML fragment importer, whose attribute names were validated by
    /// the `ae-html` tokenizer and already carry the HTML lowercasing rule.
    pub(crate) fn write_attribute_raw(
        &mut self,
        element: NodeSlot,
        name: &str,
        value: &str,
    ) -> Result<(), DomError> {
        let index = self.require_element(element)?;
        self.write_attribute(index, name, value)
    }

    /// Writes a parser-imported attribute with its foreign namespace identity.
    ///
    /// The tokenizer adjusted `xlink:*`, `xml:*`, and `xmlns*` attributes before
    /// the fragment importer saw them, so the qualified name and the
    /// `(namespace, local name)` identity both survive the import.
    pub(crate) fn write_attribute_ns_raw(
        &mut self,
        element: NodeSlot,
        namespace: Option<&str>,
        prefix: Option<&str>,
        local_name: &str,
        value: &str,
    ) -> Result<(), DomError> {
        let index = self.require_element(element)?;
        self.write_attribute_ns(
            index,
            normalize_namespace(namespace),
            prefix,
            local_name,
            value,
        )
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
        self.record_delta(crate::DomDelta::NodeCreated {
            node: root,
            kind: crate::DeltaNodeKind::ShadowRoot,
        });
        self.record_delta(crate::DomDelta::ShadowAttached {
            host,
            root,
            mode: options.mode,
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

    /// Spec: Web Animations 1 §5.4. The current sample for the marker image.
    #[must_use]
    pub fn animated_list_image(&self, node: NodeSlot) -> Option<&str> {
        self.animated_list_images.get(&node).map(String::as_str)
    }

    /// Spec: Web Animations 1 §5.4. Replace or clear the sampled effect.
    ///
    /// # Errors
    /// Returns a DOM error for a stale or non-element target.
    pub fn set_animated_list_image(
        &mut self,
        node: NodeSlot,
        image: Option<String>,
    ) -> Result<(), DomError> {
        self.require_element(node)?;
        if let Some(image) = image {
            self.animated_list_images.insert(node, image);
        } else {
            self.animated_list_images.remove(&node);
        }
        Ok(())
    }

    /// Spec: Web Animations 1 §5.4. The current display sample.
    #[must_use]
    pub fn animated_display(&self, node: NodeSlot) -> Option<&str> {
        self.animated_displays.get(&node).map(String::as_str)
    }
}
