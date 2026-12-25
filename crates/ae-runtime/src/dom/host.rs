use super::{
    AdoptedSheetMap, AnimationLayoutImpact, Arc, CDATA_NODE, DOCUMENT_FRAGMENT_NODE,
    DOCUMENT_SHIFT, Document, DocumentMeta, DocumentRef, DocumentView, DomError, DomHostError,
    ELEMENT_NODE, FIELD_MASK, GENERATION_SHIFT, HTML_NAMESPACE_URI, HitScene,
    LISTED_FORM_ASSOCIATED, LayoutCacheKey, LiveRangeId, MAX_DOCUMENTS, Namespace, NodeSlot,
    ObserverId, OfflineView, PARSERERROR_NAMESPACE, Rc, Ref, RefCell, RuntimeDomHost,
    ShadowRootMode, SharedDocuments, SharedDocumentsRef, SlotAssignmentMode, StyleInvalidation,
    StyledLayout, TEXT_NODE, XMLNS_NAMESPACE, XmlDocument, XmlEvent, XmlName, XmlNodeKind,
    XmlParser, hit_test, paint_scene, selectors, stylesheets,
};

pub(crate) fn primary_cssom_state(
    shared: Option<&SharedDocumentsRef>,
) -> (std::collections::HashMap<NodeSlot, String>, AdoptedSheetMap) {
    let mut overrides = std::collections::HashMap::new();
    let mut adopted = std::collections::HashMap::new();
    if let Some(shared) = shared
        && let Ok(guard) = shared.try_borrow()
    {
        for (&(doc_idx, slot), css) in &guard.cssom_sheet_overrides {
            if doc_idx == 0 {
                overrides.insert(slot, css.clone());
            }
        }
        for (&(doc_idx, scope), sheets) in &guard.adopted_sheets {
            if doc_idx == 0 {
                adopted.insert(scope, sheets.clone());
            }
        }
    }
    (overrides, adopted)
}

impl RuntimeDomHost {
    /// Creates the primary document with an `<html><body>` skeleton and its realm
    /// host.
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
        document.set_delta_recording(true);
        let document = Rc::new(RefCell::new(document));
        let shared = Rc::new(RefCell::new(SharedDocuments {
            documents: vec![Rc::clone(&document)],
            meta: vec![DocumentMeta::html()],
            nested: std::collections::HashMap::new(),
            cssom_sheet_overrides: std::collections::HashMap::new(),
            adopted_sheets: std::collections::HashMap::new(),
            pending_scripts: Vec::new(),
            pending_stylesheet_links: Vec::new(),
            delta_seq: 0,
            pending_deltas: Vec::new(),
            paint_epoch: 0,
            cached_layout: None,
            cached_hit_scene: None,
            nested_layouts: std::collections::HashMap::new(),
            layout_anim_impact: None,
            cached_styles: None,
            cached_cssom_styles: None,
            cached_base_href: None,
        }));
        Ok((
            Self {
                view: Rc::new(RefCell::new(Rc::new(OfflineView))),
                shared,
                selection_backwards: false,
                selection_live: None,
                accepted_submission: None,
                mutation_serial: std::cell::Cell::new(0),
                observers: Vec::new(),
                ranges: std::collections::HashMap::new(),
                next_range_handle: 0,
                // No style pass has run for this tree yet: the first rendering
                // opportunity must build so transitions can be discovered.
                style: StyleInvalidation::default(),
            },
            document,
        ))
    }

    /// Registers a live range belonging to `doc_index` under an opaque handle.
    pub(super) fn register_range(&mut self, doc_index: usize, live_id: LiveRangeId) -> u64 {
        self.next_range_handle = self.next_range_handle.wrapping_add(1).max(1);
        let handle = self.next_range_handle;
        self.ranges
            .insert(handle, (doc_index, live_id, doc_index, doc_index));
        handle
    }

    /// Resolves an opaque range handle to its owning document index and id.
    pub(super) fn lookup_range(&self, range: u64) -> Result<(usize, LiveRangeId), DomHostError> {
        self.ranges
            .get(&range)
            .map(|(document, id, _, _)| (*document, *id))
            .ok_or_else(|| dom_host_error(DomError::NotFound))
    }

    /// Full endpoint documents of a range handle.
    pub(super) fn lookup_range_documents(
        &self,
        range: u64,
    ) -> Result<(usize, usize), DomHostError> {
        self.ranges
            .get(&range)
            .map(|(_, _, start, end)| (*start, *end))
            .ok_or_else(|| dom_host_error(DomError::NotFound))
    }

    /// Updates live-range endpoints referencing nodes adopted from `src_doc`
    /// into `dest_doc` (WHATWG DOM §4.5 adopt / §5.6 live ranges).
    pub(super) fn remap_adopted_ranges(
        &mut self,
        src_doc: usize,
        dest_doc: usize,
        slot_pairs: &[(ae_base::NodeSlot, ae_base::NodeSlot)],
    ) -> Result<(), DomHostError> {
        if slot_pairs.is_empty() || self.ranges.is_empty() {
            return Ok(());
        }
        let map: std::collections::HashMap<ae_base::NodeSlot, ae_base::NodeSlot> =
            slot_pairs.iter().copied().collect();
        let handles: Vec<u64> = self.ranges.keys().copied().collect();
        for handle in handles {
            let Some(&(owner_doc, live_id, start_doc, end_doc)) = self.ranges.get(&handle) else {
                continue;
            };
            if start_doc != src_doc && end_doc != src_doc {
                continue;
            }
            let current = self.read_at(owner_doc, |tree| tree.range(live_id))?;
            let old_start = current.start();
            let old_end = current.end();
            let new_start = (start_doc == src_doc)
                .then(|| map.get(&old_start.node).copied())
                .flatten();
            let new_end = (end_doc == src_doc)
                .then(|| map.get(&old_end.node).copied())
                .flatten();
            if new_start.is_none() && new_end.is_none() {
                continue;
            }
            let next_start_doc = if new_start.is_some() {
                dest_doc
            } else {
                start_doc
            };
            let next_end_doc = if new_end.is_some() { dest_doc } else { end_doc };
            let next_start = ae_dom::BoundaryPoint {
                node: new_start.unwrap_or(old_start.node),
                offset: old_start.offset,
            };
            let next_end = ae_dom::BoundaryPoint {
                node: new_end.unwrap_or(old_end.node),
                offset: old_end.offset,
            };
            if next_start_doc == next_end_doc && next_start_doc != owner_doc {
                let new_id = self.with_at_no_layout(next_start_doc, |tree| {
                    tree.create_range(
                        next_start.node,
                        next_start.offset,
                        next_end.node,
                        next_end.offset,
                    )
                })?;
                let _ = self.with_at_no_layout(owner_doc, |tree| tree.release_range(live_id));
                self.ranges.insert(
                    handle,
                    (next_start_doc, new_id, next_start_doc, next_end_doc),
                );
            } else {
                self.with_at_no_layout(owner_doc, |tree| {
                    if new_start.is_some() {
                        tree.range_set_start_collapsing(live_id, next_start, false)?;
                    }
                    if new_end.is_some() {
                        tree.range_set_end_collapsing(live_id, next_end, false)?;
                    }
                    Ok(())
                })?;
                if let Some(entry) = self.ranges.get_mut(&handle) {
                    entry.2 = next_start_doc;
                    entry.3 = next_end_doc;
                }
            }
        }
        Ok(())
    }

    /// Executes a range boundary-setting operation against `node`, atomically
    /// re-rooting the live range into `node`'s document when it targets a
    /// different document tree (WHATWG DOM §5.6).
    pub(super) fn with_range_on_node<T>(
        &mut self,
        range: u64,
        node: u64,
        op: impl FnOnce(&mut Document, LiveRangeId, NodeSlot) -> Result<T, DomError>,
    ) -> Result<T, DomHostError> {
        let (old_doc, old_id) = self.lookup_range(range)?;
        let (target_doc, target_slot) = unpack(node);
        if old_doc == target_doc {
            return self.with_at_no_layout(old_doc, |tree| op(tree, old_id, target_slot));
        }
        let (new_id, value) = self.with_at_no_layout(target_doc, |tree| {
            let root = tree.root();
            let new_id = tree.create_range(root, 0, root, 0)?;
            match op(tree, new_id, target_slot) {
                Ok(value) => Ok((new_id, value)),
                Err(err) => {
                    let _ = tree.release_range(new_id);
                    Err(err)
                }
            }
        })?;
        let _ = self.with_at_no_layout(old_doc, |tree| tree.release_range(old_id));
        self.ranges
            .insert(range, (target_doc, new_id, target_doc, target_doc));
        Ok(value)
    }

    /// Gives a freshly inserted frame element its initial `about:blank`
    /// document.
    ///
    /// Spec: WHATWG HTML §4.8.5 — a nested browsing context is created when the
    /// element becomes a frame owner, synchronously with the insertion, so
    /// `contentDocument` is already available in the same task.
    pub(super) fn ensure_frame_document(
        &mut self,
        node: ae_base::NodeSlot,
    ) -> Result<(), DomHostError> {
        let is_frame = self.read_at(0, |document| {
            Ok(matches!(
                document.html_local_name(node)?,
                Some("iframe" | "object" | "embed")
            ))
        })?;
        if !is_frame {
            return Ok(());
        }
        let known = {
            let shared = self
                .shared
                .try_borrow()
                .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
            shared.nested.contains_key(&(0, node))
        };
        if known {
            return Ok(());
        }
        // The initial `about:blank` document carries the HTML skeleton, so
        // `contentDocument.body` exists immediately (WHATWG HTML §13.2.6.4).
        let mut child = Document::new().map_err(dom_host_error)?;
        let root = child.root();
        let html = child.create_element("html").map_err(dom_host_error)?;
        child.append_child(root, html).map_err(dom_host_error)?;
        let head = child.create_element("head").map_err(dom_host_error)?;
        child.append_child(html, head).map_err(dom_host_error)?;
        let body = child.create_element("body").map_err(dom_host_error)?;
        child.append_child(html, body).map_err(dom_host_error)?;
        let handle = self.push(child, DocumentMeta::html())?;
        let child_index = unpack(handle).0;
        self.shared
            .try_borrow_mut()
            .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?
            .nested
            .insert((0, node), ("about:blank".to_owned(), child_index));
        let _ = root;
        Ok(())
    }

    /// Error for an insertion whose node or reference child belongs to another
    /// document.
    ///
    /// Spec: WHATWG DOM §4.2.3 — the parent-kind rule (step 1) and the
    /// reference-child rule (step 3) are decided in the parent's own document and
    /// outrank the cross-document rules, so they run first. A `Document` node is
    /// never adoptable and is therefore a hierarchy error; every other foreign
    /// node is adoptable and only reaches here when the *child* was foreign.
    pub(super) fn document_insert_error(
        &mut self,
        index: usize,
        parent: ae_base::NodeSlot,
        child: Option<ae_base::NodeSlot>,
        node_document: usize,
        node_slot: ae_base::NodeSlot,
    ) -> Result<DomHostError, DomHostError> {
        let parent_document = index;
        let parent_kind = self.read_at(parent_document, |document| document.node_type(parent))?;
        if !matches!(parent_kind, 1 | 9 | 11) {
            return Ok(DomHostError::HierarchyRequest(
                "the parent cannot have children".to_owned(),
            ));
        }
        if let Some(child) = child
            && self.read_at(index, |document| document.parent(child))? != Some(parent)
        {
            return Ok(DomHostError::NotFound(
                "node is not in the expected parent".to_owned(),
            ));
        }
        let node_type = self.read_at(node_document, |document| document.node_type(node_slot))?;
        if node_type != 9 {
            return Ok(cross_document());
        }
        Ok(DomHostError::HierarchyRequest(
            "a Document cannot be inserted".to_owned(),
        ))
    }

    /// Applies a `setStart`/`setEnd` across documents.
    ///
    /// Spec: WHATWG DOM §5.6 — the new point must be validated in its own
    /// document, the range collapses when the two endpoints sit in different
    /// trees, and the stored range keeps the endpoint documents so later
    /// comparisons read the right arena.
    pub(super) fn range_set_endpoint(
        &mut self,
        range: u64,
        node: u64,
        offset: u32,
        is_start: bool,
    ) -> Result<(), DomHostError> {
        let (range_doc, id) = self.lookup_range(range)?;
        let (start_doc, end_doc) = self.lookup_range_documents(range)?;
        let (node_doc, node_slot) = unpack(node);
        let point = self.read_at(node_doc, |document| {
            document.validate_boundary_point(node_slot, offset)
        })?;
        let other_doc = if is_start { end_doc } else { start_doc };
        let other = self.with_at_no_layout(range_doc, |document| document.range(id))?;
        let other_point = if is_start { other.end() } else { other.start() };
        let collapse = node_doc != other_doc || {
            match self.read_at(node_doc, |document| {
                let order = document.compare_boundary_points(point, other_point)?;
                Ok(if is_start {
                    order == ae_dom::PointOrder::After
                } else {
                    order == ae_dom::PointOrder::Before
                })
            }) {
                Ok(collapse) => collapse,
                // The comparison reports `WrongDocument` for endpoints in two
                // different trees of one document (a detached subtree), which
                // §5.6 treats exactly like a foreign document.
                Err(DomHostError::WrongDocument(_)) => true,
                Err(error) => return Err(error),
            }
        };
        self.with_at_no_layout(range_doc, |document| {
            if is_start {
                document.range_set_start_collapsing(id, point, collapse)
            } else {
                document.range_set_end_collapsing(id, point, collapse)
            }
        })?;
        if let Some(entry) = self.ranges.get_mut(&range) {
            if is_start {
                entry.2 = node_doc;
            } else {
                entry.3 = node_doc;
            }
            // A collapse put both endpoints at the new point.
            if collapse {
                entry.2 = node_doc;
                entry.3 = node_doc;
            }
        }
        Ok(())
    }

    /// Creates the realm host around an already parsed XML document.
    ///
    /// Unlike [`Self::new`], this constructor does not insert an HTML skeleton:
    /// the parsed document is the primary document exactly as supplied. Keeping
    /// construction here preserves the host/shared-table invariant that document
    /// zero and its metadata describe the same tree.
    ///
    /// # Errors
    /// Returns [`DomError`] when the shared document table cannot be created.
    pub fn new_with_xml_document(
        document: Document,
        content_type: &str,
    ) -> Result<(Self, DocumentRef), DomError> {
        let mut document = document;
        document.set_delta_recording(true);
        let document = Rc::new(RefCell::new(document));
        let shared = Rc::new(RefCell::new(SharedDocuments {
            documents: vec![Rc::clone(&document)],
            meta: vec![DocumentMeta::xml(content_type)],
            nested: std::collections::HashMap::new(),
            cssom_sheet_overrides: std::collections::HashMap::new(),
            adopted_sheets: std::collections::HashMap::new(),
            pending_scripts: Vec::new(),
            pending_stylesheet_links: Vec::new(),
            delta_seq: 0,
            pending_deltas: Vec::new(),
            paint_epoch: 0,
            cached_layout: None,
            cached_hit_scene: None,
            nested_layouts: std::collections::HashMap::new(),
            layout_anim_impact: None,
            cached_styles: None,
            cached_cssom_styles: None,
            cached_base_href: None,
        }));
        Ok((
            Self {
                view: Rc::new(RefCell::new(Rc::new(OfflineView))),
                shared,
                selection_backwards: false,
                selection_live: None,
                accepted_submission: None,
                mutation_serial: std::cell::Cell::new(0),
                observers: Vec::new(),
                ranges: std::collections::HashMap::new(),
                next_range_handle: 0,
                style: StyleInvalidation::default(),
            },
            document,
        ))
    }

    /// Active CSSOM rule overrides and `adoptedStyleSheets` for the primary document.
    #[must_use]
    pub fn cssom_state(&self) -> (std::collections::HashMap<NodeSlot, String>, AdoptedSheetMap) {
        primary_cssom_state(Some(&self.shared))
    }

    /// Replaces the [`DocumentView`] backing CSSOM, layout, and media-query
    /// queries across every clone of this host, invalidating cached style and
    /// layout snapshots (CSSOM View §4 & §5).
    pub fn set_document_view(&self, view: Rc<dyn DocumentView>) {
        *self.view.borrow_mut() = view;
        self.record_primary_delta(ae_dom::DomDelta::DocumentReplaced);
        self.style.mark_dirty();
    }

    pub(super) fn view(&self) -> Rc<dyn DocumentView> {
        Rc::clone(&self.view.borrow())
    }

    pub(crate) fn shared_documents(&self) -> SharedDocumentsRef {
        Rc::clone(&self.shared)
    }

    /// The shared eager-restyle hint, cloned for the owning window.
    pub(crate) fn style_invalidation(&self) -> StyleInvalidation {
        self.style.clone()
    }
}

/// Whether replacing `node`'s children (or data) with `text` can change any
/// element's *computed style*, as opposed to only layout.
///
/// Spec: Selectors Level 4 §13.1 — `:empty` and `:has-slotted` are the selectors
/// that depend on character data. `:empty` ignores zero-length text nodes and
/// comments; `:has-slotted` (CSS Shadow 1 §3.2.5) does *not*, because it is
/// defined over `assignedNodes()`, where even an empty text node is a slottable.
/// Element children are matched by structural selectors (`:nth-child`,
/// `:first-child`, sibling combinators, `:has()`), so inserting or removing them
/// is a style change. Replacing one non-empty text run with another keeps
/// `:empty` false and cannot affect selector matching, so it only dirties layout
/// — unless the node is a slottable, where its presence is itself observable.
///
/// This classification is a pure optimization for the eager rendering-update
/// pass: every style consumer rebuilds the cascade from the live tree, so a
/// conservative `false` here can only defer an eager pass, never expose a stale
/// computed value. A `true` result costs one cascade.
///
/// Spec: WHATWG HTML §4.12.4 and CSS Shadow 1 §3.2.5 — the parent decides
/// whether a text node is slottable: a shadow host's children are assigned to
/// its slots, and a slot's children are its own flattened fallback.
fn slotable_parent(document: &Document, parent: NodeSlot) -> bool {
    if document
        .node_type(parent)
        .is_ok_and(|kind| kind != ELEMENT_NODE)
    {
        return false;
    }
    document.html_local_name(parent) == Ok(Some("slot"))
        || document
            .shadow_root_for_rendering(parent)
            .is_ok_and(|root| root.is_some())
}

pub(super) fn text_replacement_invalidates_style(
    document: &Document,
    node: NodeSlot,
    text: &str,
) -> Result<bool, DomError> {
    // Spec: CSS Shadow 1 §3.2.5 — `:has-slotted` reads the presence of a text
    // slottable, so an empty text child is not "no change" under a slot or a host.
    if let Some(parent) = document.parent(node)?
        && slotable_parent(document, parent)
        && matches!(document.node_type(node)?, TEXT_NODE | CDATA_NODE)
    {
        return Ok(true);
    }
    match document.node_type(node)? {
        ELEMENT_NODE => {
            let mut had_text = false;
            let mut child = document.first_child(node)?;
            while let Some(slot) = child {
                match document.node_type(slot)? {
                    ELEMENT_NODE => return Ok(true),
                    TEXT_NODE | CDATA_NODE => {
                        had_text |= !document.character_data(slot)?.is_empty();
                    }
                    _ => {}
                }
                child = document.next_sibling(slot)?;
            }
            Ok(had_text == text.is_empty())
        }
        TEXT_NODE | CDATA_NODE => {
            let had_text = !document.character_data(node)?.is_empty();
            Ok(had_text == text.is_empty())
        }
        // A comment or doctype is not matched by selectors and does not affect
        // `:empty` (Selectors Level 4 §13.1).
        _ => Ok(false),
    }
}

/// Whether inserting `child` into a tree can change computed style.
///
/// Spec: Selectors Level 4 §13.1. An element participates in structural
/// matching; a non-empty text or CDATA node can flip an ancestor's `:empty`,
/// while a comment, doctype, or zero-length text node cannot. A document
/// fragment inserts all of its children, so it is always conservative.
pub(super) fn node_insertion_invalidates_style(
    document: &Document,
    parent: NodeSlot,
    child: NodeSlot,
) -> Result<bool, DomError> {
    match document.node_type(child)? {
        ELEMENT_NODE | DOCUMENT_FRAGMENT_NODE => Ok(true),
        // Spec: CSS Shadow 1 §3.2.5 — a slottable text node is observable through
        // `:has-slotted` even at zero length, so only a non-slottable parent may
        // treat it as layout-only.
        TEXT_NODE | CDATA_NODE => {
            Ok(!document.character_data(child)?.is_empty() || slotable_parent(document, parent))
        }
        _ => Ok(false),
    }
}

pub(crate) fn pack_primary(slot: NodeSlot) -> u64 {
    pack(slot)
}

/// Deterministic 64-bit FNV-1a mixer for combining epoch/geometry revision fields.
pub(super) fn mix_revision(words: &[u64]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &word in words {
        hash ^= word;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

impl RuntimeDomHost {
    /// Appends `document` and returns its document-node handle.
    pub(super) fn push(
        &mut self,
        document: Document,
        meta: DocumentMeta,
    ) -> Result<u64, DomHostError> {
        let mut shared = self
            .shared
            .try_borrow_mut()
            .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
        if shared.documents.len() >= MAX_DOCUMENTS {
            return Err(DomHostError::Host(
                "this realm already owns the maximum number of documents".to_owned(),
            ));
        }
        let index = shared.documents.len();
        let root = document.root();
        let mut document = document;
        document.set_content_type(&meta.content_type);
        shared.documents.push(Rc::new(RefCell::new(document)));
        shared.meta.push(meta);
        Ok(pack_in(index, root))
    }

    pub(super) fn clear_sheet_override(&self, index: usize, slot: NodeSlot) {
        if let Ok(mut shared) = self.shared.try_borrow_mut()
            && let Some(old_css_text) = shared.cssom_sheet_overrides.remove(&(index, slot))
            && index == 0
        {
            shared.record_delta(ae_dom::DomDelta::StyleSheetChanged {
                owner: slot,
                old_css_text: Some(old_css_text),
                new_css_text: None,
            });
        }
    }

    /// Queues the HTML `script` elements of a host insertion that just landed
    /// in the primary document.
    ///
    /// Spec: WHATWG HTML §4.12.1, "when a script element becomes connected".
    /// The realm cannot re-enter itself from inside `appendChild`, so the
    /// element is recorded here and prepared by
    /// [`crate::WindowProxy::run_pending_scripts_with`] or the next evaluation.
    /// A queue failure is a host error, never a silent skip: the page would
    /// otherwise lose the script without a report.
    pub(super) fn note_inserted_scripts(
        &self,
        index: usize,
        candidates: &[NodeSlot],
    ) -> Result<(), DomHostError> {
        if index != 0 || candidates.is_empty() {
            return Ok(());
        }
        let document = self.document_at(index)?;
        let connected = {
            let document = document
                .try_borrow()
                .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
            let mut connected = Vec::new();
            for slot in candidates {
                if document.is_connected(*slot).map_err(dom_host_error)? {
                    connected.push(*slot);
                }
            }
            connected
        };
        if connected.is_empty() {
            return Ok(());
        }
        let mut shared = self
            .shared
            .try_borrow_mut()
            .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
        for slot in connected {
            shared.queue_pending_script(slot);
        }
        Ok(())
    }

    /// Queues connected HTML `<link rel="stylesheet">` elements from a host
    /// tree insertion so the realm schedules their asynchronous `load`/`error`
    /// networking tasks (WHATWG HTML §4.2.4 & §4.2.4.11).
    pub(super) fn note_inserted_stylesheet_links(
        &self,
        index: usize,
        candidates: &[NodeSlot],
    ) -> Result<(), DomHostError> {
        if candidates.is_empty() {
            return Ok(());
        }
        let document = self.document_at(index)?;
        let active = {
            let document = document
                .try_borrow()
                .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
            let mut active = Vec::new();
            for slot in candidates {
                if document.is_connected(*slot).map_err(dom_host_error)?
                    && stylesheets::is_active_stylesheet_link(&document, *slot)
                        .map_err(dom_host_error)?
                {
                    active.push(pack_in(index, *slot));
                }
            }
            active
        };
        if active.is_empty() {
            return Ok(());
        }
        let mut shared = self
            .shared
            .try_borrow_mut()
            .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
        for handle in active {
            shared.queue_pending_stylesheet_link(handle);
        }
        Ok(())
    }

    /// Queues a connected `<link rel="stylesheet">` element when a relevant
    /// attribute (`href`, `rel`, `disabled`, `type`) changes in a way that
    /// triggers stylesheet resource loading (WHATWG HTML §4.2.4.11).
    pub(super) fn note_mutated_stylesheet_link_attr(
        &self,
        index: usize,
        slot: NodeSlot,
        attr_name: &str,
        changed: bool,
    ) -> Result<(), DomHostError> {
        if !changed
            || !(attr_name.eq_ignore_ascii_case("href")
                || attr_name.eq_ignore_ascii_case("rel")
                || attr_name.eq_ignore_ascii_case("disabled")
                || attr_name.eq_ignore_ascii_case("type"))
        {
            return Ok(());
        }
        self.note_inserted_stylesheet_links(index, &[slot])
    }

    pub(super) fn cssom_state_for_doc(
        &self,
        index: usize,
    ) -> Result<
        (
            std::collections::HashMap<NodeSlot, String>,
            hit_test::AdoptedSheetMap,
        ),
        DomHostError,
    > {
        let shared = self
            .shared
            .try_borrow()
            .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
        let mut overrides = std::collections::HashMap::new();
        for (&(doc_idx, slot), css) in &shared.cssom_sheet_overrides {
            if doc_idx == index {
                overrides.insert(slot, css.clone());
            }
        }
        let mut adopted = std::collections::HashMap::new();
        for (&(doc_idx, scope), sheets) in &shared.adopted_sheets {
            if doc_idx == index {
                adopted.insert(scope, sheets.clone());
            }
        }
        Ok((overrides, adopted))
    }

    /// Metadata for the document at `index`, or `NotFoundError`.
    pub(super) fn meta_at(&self, index: usize) -> Result<DocumentMeta, DomHostError> {
        let shared = self
            .shared
            .try_borrow()
            .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
        shared.meta.get(index).cloned().ok_or_else(|| {
            DomHostError::NotFound("node handle names an unknown document".to_owned())
        })
    }

    /// The document at `index`, or `NotFoundError` for a forged handle.
    pub(super) fn document_at(&self, index: usize) -> Result<DocumentRef, DomHostError> {
        let shared = self
            .shared
            .try_borrow()
            .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
        shared.documents.get(index).cloned().ok_or_else(|| {
            DomHostError::NotFound("node handle names an unknown document".to_owned())
        })
    }

    pub(super) fn cached_anim_impact(
        &self,
        shared: &SharedDocuments,
        state_version: u64,
    ) -> Option<AnimationLayoutImpact> {
        let style_epoch = self.style.epoch();
        shared
            .layout_anim_impact
            .filter(|&(de, se, sv, _)| {
                de == shared.delta_seq && se == style_epoch && sv == state_version
            })
            .map(|(_, _, _, impact)| impact)
    }

    pub(super) fn resample_time_for_layout(&self, document: &Document) -> Option<f64> {
        if !self.view().samples_live_animation_clock() {
            return None;
        }
        let shared = self.shared.try_borrow().ok()?;
        let state_version = document.state_version();
        (self.cached_anim_impact(&shared, state_version)
            == Some(AnimationLayoutImpact::CompositorTransformOnly))
        .then(|| document.transition_time_ms())
    }

    fn style_cache_key(&self, document: &Document) -> Option<LayoutCacheKey> {
        let shared = self.shared.try_borrow().ok()?;
        let (vw, vh) = self.view().viewport();
        // Spec: CSS Transitions 1 §3 / CSS Animations 1 §4 / CSSOM View.
        // `cached_styles` (`getComputedStyle`) depends on the document timeline
        // while any transition or `@keyframes` animation is active.
        let transition_clock = (document.has_active_transitions()
            || document.has_active_css_animations())
        .then(|| document.transition_time_ms().to_bits());
        Some((
            shared.delta_seq,
            self.style.epoch(),
            transition_clock,
            vw.to_bits(),
            vh.to_bits(),
            document.state_version(),
        ))
    }

    fn layout_cache_key(&self, document: &Document) -> Option<LayoutCacheKey> {
        let shared = self.shared.try_borrow().ok()?;
        let view = self.view();
        let (vw, vh) = view.viewport();
        // Spec: CSS Transitions 1 §3 / CSS Animations 1 §3 / CSSOM View.
        // `cached_layout` (`StyleMap` + `Fragment`) only depends on the
        // document timeline when a geometry-affecting transition is running or
        // the view samples live `@keyframes` that require a full layout rebuild
        // (`AnimationLayoutImpact::FullRebuild`). Strictly paint-only or
        // `CompositorTransformOnly` animations leave `Fragment` invariant.
        let state_version = document.state_version();
        let layout_depends_on_clock = document.has_geometry_affecting_transitions()
            || (view.samples_live_animation_clock()
                && document.has_active_css_animations()
                && !matches!(
                    self.cached_anim_impact(&shared, state_version),
                    Some(
                        AnimationLayoutImpact::None
                            | AnimationLayoutImpact::CompositorTransformOnly
                    )
                ));
        let transition_clock =
            layout_depends_on_clock.then(|| document.transition_time_ms().to_bits());
        Some((
            shared.delta_seq,
            self.style.epoch(),
            transition_clock,
            vw.to_bits(),
            vh.to_bits(),
            state_version,
        ))
    }

    pub(super) fn cached_layout(
        &self,
        document: &Document,
        overrides: &std::collections::HashMap<NodeSlot, String>,
        adopted: &hit_test::AdoptedSheetMap,
    ) -> Result<Arc<StyledLayout>, DomHostError> {
        let key = self.layout_cache_key(document);
        if let Some(key) = key
            && let Ok(shared) = self.shared.try_borrow()
            && let Some((cached_key, cached)) = &shared.cached_layout
            && *cached_key == key
        {
            return Ok(Arc::clone(cached));
        }
        let view = self.view();
        let (styles, fragment, impact) = if self.styles_are_current(document) {
            view.layout_after_styles(document, overrides, adopted)?
        } else {
            view.layout_with_cssom_classified(document, overrides, adopted)?
        };
        let built = Arc::new((Arc::new(styles), fragment));
        self.style.clear_dirty();
        let style_epoch = self.style.epoch();
        if let Ok(mut shared) = self.shared.try_borrow_mut() {
            let delta_seq = shared.delta_seq;
            let state_version = document.state_version();
            shared.layout_anim_impact = Some((delta_seq, style_epoch, state_version, impact));
        }
        if let Some(key) = self.layout_cache_key(document)
            && let Ok(mut shared) = self.shared.try_borrow_mut()
        {
            shared.cached_layout = Some((key, Arc::clone(&built)));
        }
        Ok(built)
    }

    /// The viewport of the nested document `index`: the content box of the
    /// element showing it. `None` for a document nothing renders (parsed or
    /// detached documents, and frames without a box).
    ///
    /// Spec: WHATWG HTML §15.4.1 — a nested browsing context's viewport is
    /// its container's content box.
    pub(super) fn nested_viewport(&self, index: usize) -> Result<Option<(f64, f64)>, DomHostError> {
        let host = self.shared.try_borrow().ok().and_then(|shared| {
            shared
                .nested
                .iter()
                .find(|(_, (_, child))| *child == index)
                .map(|(&(_, host), _)| host)
        });
        let Some(host) = host else {
            return Ok(None);
        };
        let (overrides, adopted) = self.cssom_state_for_doc(0)?;
        let viewport = self.view().viewport();
        self.read_host_at(0, |document| {
            let cached = self.cached_layout(document, &overrides, &adopted)?;
            let sizes = paint_scene::frame_content_sizes(&cached.0, &cached.1, viewport, |slot| {
                slot == host
            });
            Ok(sizes.first().map(|&(_, width, height)| (width, height)))
        })
    }

    /// The layout of the nested document `index` in its own `viewport`, kept
    /// until the document, the containing page or the style inputs change.
    pub(super) fn cached_nested_layout(
        &self,
        index: usize,
        viewport: (f64, f64),
    ) -> Result<Arc<StyledLayout>, DomHostError> {
        let document = self.document_at(index)?;
        let changed = {
            let mut document = document
                .try_borrow_mut()
                .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
            // The nested document's own delta log tells when it changed.
            let recorded = document.delta_recording();
            document.set_delta_recording(true);
            !recorded
                || document
                    .take_deltas()
                    .iter()
                    .any(ae_dom::DomDelta::invalidates_layout)
        };
        let document = document
            .try_borrow()
            .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
        let state_version = document.state_version();
        let key = {
            let shared = self
                .shared
                .try_borrow()
                .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
            let clock = (document.has_active_transitions() || document.has_active_css_animations())
                .then(|| document.transition_time_ms().to_bits());
            (
                shared.delta_seq,
                self.style.epoch(),
                clock,
                viewport.0.to_bits(),
                viewport.1.to_bits(),
                state_version,
            )
        };
        if !changed
            && let Ok(shared) = self.shared.try_borrow()
            && let Some((cached_key, cached)) = shared.nested_layouts.get(&index)
            && *cached_key == key
        {
            return Ok(Arc::clone(cached));
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        let (styles, fragment) = self
            .view()
            .layout_in_viewport(&document, viewport, &overrides, &adopted)?;
        let built = Arc::new((Arc::new(styles), fragment));
        if let Ok(mut shared) = self.shared.try_borrow_mut() {
            shared
                .nested_layouts
                .insert(index, (key, Arc::clone(&built)));
        }
        Ok(built)
    }

    /// The primary document's hit-test boxes, in viewport coordinates.
    pub(super) fn cached_hit_scene(
        &self,
        document: &Document,
        overrides: &std::collections::HashMap<NodeSlot, String>,
        adopted: &hit_test::AdoptedSheetMap,
    ) -> Result<Arc<ae_paint::HitTestScene>, DomHostError> {
        let layout = self.cached_layout(document, overrides, adopted)?;
        let scroll = document.scroll_offset();
        if let Ok(shared) = self.shared.try_borrow()
            && let Some(cached) = &shared.cached_hit_scene
            && cached.layout.as_ptr() == Arc::as_ptr(&layout)
            && cached.scroll == scroll
            && cached.element_scrolls == *document.element_scroll_offsets()
        {
            return Ok(Arc::clone(&cached.scene));
        }
        let scene = Arc::new(
            paint_scene::hit_test_scene(document, &layout.0, &layout.1).map_err(dom_host_error)?,
        );
        if let Ok(mut shared) = self.shared.try_borrow_mut() {
            shared.cached_hit_scene = Some(HitScene {
                layout: Arc::downgrade(&layout),
                scroll,
                element_scrolls: document.element_scroll_offsets().clone(),
                scene: Arc::clone(&scene),
            });
        }
        Ok(scene)
    }

    /// Whether the last style read of this document still holds: one of the
    /// cached style maps was built from the present DOM, CSSOM state, viewport
    /// and clock.
    fn styles_are_current(&self, document: &Document) -> bool {
        let Some(key) = self.style_cache_key(document) else {
            return false;
        };
        self.shared.try_borrow().is_ok_and(|shared| {
            [&shared.cached_styles, &shared.cached_cssom_styles]
                .into_iter()
                .flatten()
                .any(|(cached_key, _)| *cached_key == key)
        })
    }

    pub(super) fn cached_styles(
        &self,
        document: &Document,
        cssom: bool,
        overrides: &std::collections::HashMap<NodeSlot, String>,
        adopted: &hit_test::AdoptedSheetMap,
    ) -> Result<Arc<ae_render_tree::StyleMap>, DomHostError> {
        let key = self.style_cache_key(document);
        if let Some(key) = key
            && let Ok(shared) = self.shared.try_borrow()
        {
            let slot = if cssom {
                &shared.cached_cssom_styles
            } else {
                &shared.cached_styles
            };
            if let Some((cached_key, cached)) = slot
                && *cached_key == key
            {
                return Ok(Arc::clone(cached));
            }
            // The keys agree only when both hold the same clock, or none.
            if self.view().layout_styles_answer_cssom()
                && let Some((cached_key, cached)) = &shared.cached_layout
                && *cached_key == key
            {
                return Ok(Arc::clone(&cached.0));
            }
        }
        let view = self.view();
        let built = Arc::new(if cssom {
            view.styles_for_cssom(document, overrides, adopted)?
        } else {
            view.styles_with_cssom(document, overrides, adopted)?
        });
        self.style.clear_dirty();
        if let Some(key) = key
            && let Ok(mut shared) = self.shared.try_borrow_mut()
        {
            if cssom {
                shared.cached_cssom_styles = Some((key, Arc::clone(&built)));
            } else {
                shared.cached_styles = Some((key, Arc::clone(&built)));
            }
        }
        Ok(built)
    }

    pub(super) fn with_at<T>(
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
        self.mutation_serial
            .set(self.mutation_serial.get().wrapping_add(1));
        let out = call(&mut document).map_err(dom_host_error);
        let drained = if out.is_ok() && index == 0 {
            document.take_deltas()
        } else {
            Vec::new()
        };
        drop(document);
        if !drained.is_empty()
            && let Ok(mut shared) = self.shared.try_borrow_mut()
        {
            for delta in drained {
                shared.record_delta(delta);
            }
        }
        out
    }

    pub(super) fn sync_primary_deltas(&self) {
        if let Ok(mut shared) = self.shared.try_borrow_mut() {
            shared.sync_deltas();
        }
    }

    pub(super) fn record_primary_delta(&self, delta: ae_dom::DomDelta) {
        if let Ok(mut shared) = self.shared.try_borrow_mut() {
            shared.sync_deltas();
            shared.record_delta(delta);
        }
    }

    /// Mutates `Document` in `index` without invalidating layout/style caches.
    /// Used for detached node creation, observer bookkeeping, live `Range`
    /// boundary moves, cookies, and selection updates that do not alter the
    /// connected box tree.
    pub(super) fn with_at_no_layout<T>(
        &self,
        index: usize,
        call: impl FnOnce(&mut Document) -> Result<T, DomError>,
    ) -> Result<T, DomHostError> {
        let document = self.document_at(index)?;
        let mut document = document
            .try_borrow_mut()
            .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
        self.mutation_serial
            .set(self.mutation_serial.get().wrapping_add(1));
        call(&mut document).map_err(dom_host_error)
    }

    pub(super) fn with_no_layout<T>(
        &self,
        call: impl FnOnce(&mut Document) -> Result<T, DomError>,
    ) -> Result<T, DomHostError> {
        self.with_at_no_layout(0, call)
    }

    /// Mutates a canvas bitmap in `index` without invalidating DOM style/layout caches.
    pub(super) fn with_canvas_at<T>(
        &self,
        index: usize,
        call: impl FnOnce(&mut Document) -> Result<T, DomError>,
    ) -> Result<T, DomHostError> {
        let out = self.with_at_no_layout(index, call);
        if out.is_ok()
            && index == 0
            && let Ok(mut shared) = self.shared.try_borrow_mut()
        {
            shared.paint_epoch = shared.paint_epoch.wrapping_add(1);
        }
        out
    }

    pub(super) fn read_at<T>(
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
    pub(super) fn read_host_at<T>(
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
    pub(super) fn with<T>(
        &self,
        call: impl FnOnce(&mut Document) -> Result<T, DomError>,
    ) -> Result<T, DomHostError> {
        self.with_at(0, call)
    }

    pub(super) fn read<T>(
        &self,
        call: impl FnOnce(&Document) -> Result<T, DomError>,
    ) -> Result<T, DomHostError> {
        self.read_at(0, call)
    }

    /// Parses a complete HTML document into a fresh `Document`.
    pub(super) fn html_document(text: &str) -> Result<Document, DomHostError> {
        let mut document = Document::new().map_err(dom_host_error)?;
        document.set_document_html(text).map_err(dom_host_error)?;
        Ok(document)
    }

    /// Parses XML into a fresh `Document`, or a `parsererror` document.
    ///
    /// Spec: WHATWG DOM Parsing §3. XML well-formedness failures are reported as
    /// a document whose root is a `parsererror` element, never as an exception.
    pub(super) fn xml_document(text: &str) -> Result<Document, DomHostError> {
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

/// Parses an XHTML document.
///
/// XHTML is XML. A `<style>` element's `<![CDATA[ ... ]]>` is character data,
/// not CSS source text. A well-formedness error is returned to the caller;
/// `DOMParser` still turns that error into a `parsererror` document.
///
/// Spec: XML 1.0 §2.7 (CDATA sections), WHATWG DOM Parsing §3.
///
/// # Errors
/// Returns the XML parser's message, or a DOM error if the tree cannot be imported.
pub fn document_from_xhtml(text: &str) -> Result<Document, String> {
    let mut parser = XmlParser::new(text);
    let mut events = Vec::new();
    loop {
        match parser.next_event() {
            Ok(Some(event)) => events.push(event),
            Ok(None) => break,
            Err(error) => return Err(error.to_string()),
        }
    }
    let mut document = Document::new().map_err(|error| error.to_string())?;
    import_xml(&mut document, &events, parser.document()).map_err(|error| error.to_string())?;
    Ok(document)
}

/// Packs `slot` from document `index`.
pub(super) fn pack_in(index: usize, slot: NodeSlot) -> u64 {
    let document = u64::try_from(index).unwrap_or_default() & FIELD_MASK;
    let generation = u64::from(slot.generation()) & FIELD_MASK;
    (document << DOCUMENT_SHIFT) | (generation << GENERATION_SHIFT) | u64::from(slot.raw_index())
}

/// Packs a node slot into the opaque handle the realm stores.
pub(super) fn pack(slot: NodeSlot) -> u64 {
    pack_in(0, slot)
}

/// The slot of `handle` in its own document.
pub(super) fn slot_of(handle: u64) -> NodeSlot {
    unpack(handle).1
}

/// Unpacks a handle into its document index and node slot.
///
/// A forged document index cannot name another live document: the index is
/// bounds-checked by [`RuntimeDomHost::document_at`]. A forged slot cannot name
/// another live node because `ae-dom` compares both index and generation.
pub(super) fn unpack(handle: u64) -> (usize, NodeSlot) {
    let document = usize::try_from((handle >> DOCUMENT_SHIFT) & FIELD_MASK).unwrap_or_default();
    let generation = u32::try_from((handle >> GENERATION_SHIFT) & FIELD_MASK).unwrap_or_default();
    let index = u32::try_from(handle & u64::from(u32::MAX)).unwrap_or_default();
    (document, NodeSlot::new(index, generation))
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
    slot_of(handle)
}

pub(super) fn convert_canvas_blend(blend: ae_js_vm::CanvasBlend) -> ae_dom::CanvasBlendMode {
    match blend {
        ae_js_vm::CanvasBlend::SourceOver => ae_dom::CanvasBlendMode::SourceOver,
        ae_js_vm::CanvasBlend::Lighter => ae_dom::CanvasBlendMode::Lighter,
        ae_js_vm::CanvasBlend::Copy => ae_dom::CanvasBlendMode::Copy,
        ae_js_vm::CanvasBlend::DestinationOver => ae_dom::CanvasBlendMode::DestinationOver,
        ae_js_vm::CanvasBlend::SourceAtop => ae_dom::CanvasBlendMode::SourceAtop,
        ae_js_vm::CanvasBlend::DestinationOut => ae_dom::CanvasBlendMode::DestinationOut,
    }
}

pub(super) fn convert_canvas_commands(
    commands: &[ae_js_vm::CanvasPathOp],
) -> Vec<ae_dom::CanvasPathCommand> {
    commands
        .iter()
        .map(|cmd| match *cmd {
            ae_js_vm::CanvasPathOp::MoveTo { x, y } => ae_dom::CanvasPathCommand::MoveTo { x, y },
            ae_js_vm::CanvasPathOp::LineTo { x, y } => ae_dom::CanvasPathCommand::LineTo { x, y },
            ae_js_vm::CanvasPathOp::QuadTo { cx, cy, x, y } => {
                ae_dom::CanvasPathCommand::QuadTo { cx, cy, x, y }
            }
            ae_js_vm::CanvasPathOp::CubicTo {
                c1x,
                c1y,
                c2x,
                c2y,
                x,
                y,
            } => ae_dom::CanvasPathCommand::CubicTo {
                c1x,
                c1y,
                c2x,
                c2y,
                x,
                y,
            },
            ae_js_vm::CanvasPathOp::Close => ae_dom::CanvasPathCommand::Close,
        })
        .collect()
}

pub(super) fn convert_canvas_paint<'a>(
    paint: &ae_js_vm::CanvasPathPaint<'_>,
    commands: &'a [ae_dom::CanvasPathCommand],
) -> ae_dom::CanvasPathPaint<'a> {
    ae_dom::CanvasPathPaint {
        bitmap_width: paint.bitmap_width,
        bitmap_height: paint.bitmap_height,
        color_space: if paint.display_p3 {
            ae_dom::CanvasColorSpace::DisplayP3
        } else {
            ae_dom::CanvasColorSpace::Srgb
        },
        commands,
        color: paint.color,
        alpha: paint.alpha,
        blend: convert_canvas_blend(paint.blend),
        even_odd: paint.even_odd,
    }
}

/// Selector failures carry their own DOM exception name: the selector string is script
/// input, so a parse failure is `SyntaxError` rather than a host bug.
pub(super) fn selector_host_error(error: selectors::SelectorError) -> DomHostError {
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

/// Collects `root`'s descendants in tree order, excluding `root` itself.
pub(super) fn collect_preorder(
    document: &Document,
    root: NodeSlot,
    found: &mut Vec<NodeSlot>,
) -> Result<(), DomError> {
    let mut child = document.first_child(root)?;
    while let Some(node) = child {
        found.push(node);
        collect_preorder(document, node, found)?;
        child = document.next_sibling(node)?;
    }
    Ok(())
}

/// Whether `node` is an HTML element named `name`, WHATWG HTML §4.4.
pub(super) fn is_html_element(
    document: &Document,
    node: NodeSlot,
    name: &str,
) -> Result<bool, DomError> {
    Ok(document.node_type(node)? == 1
        && document.element_local_name(node)? == name
        && document.element_namespace_uri(node)? == Some(HTML_NAMESPACE_URI))
}

/// Whether `node` is a listed form-associated element (HTML §4.10.18.1).
pub(super) fn is_listed_form_associated(
    document: &Document,
    node: NodeSlot,
) -> Result<bool, DomError> {
    if document.node_type(node)? != 1 {
        return Ok(false);
    }
    Ok(LISTED_FORM_ASSOCIATED.contains(&document.element_local_name(node)?))
}

/// HTML `script` elements in `node`'s subtree, following the child tree.
///
/// A document fragment contributes the children it is about to move, so the
/// caller must collect before the insertion detaches them.
pub(super) fn script_candidates(
    document: &Document,
    node: NodeSlot,
) -> Result<Vec<NodeSlot>, DomError> {
    let mut descendants = Vec::new();
    collect_preorder(document, node, &mut descendants)?;
    let mut scripts = Vec::new();
    if is_html_element(document, node, "script")? {
        scripts.push(node);
    }
    for slot in descendants {
        if is_html_element(document, slot, "script")? {
            scripts.push(slot);
        }
    }
    Ok(scripts)
}

/// HTML `link` elements in `node`'s subtree, collected before a fragment moves
/// its children into the target parent.
pub(super) fn stylesheet_link_candidates(
    document: &Document,
    node: NodeSlot,
) -> Result<Vec<NodeSlot>, DomError> {
    let mut descendants = Vec::new();
    collect_preorder(document, node, &mut descendants)?;
    let mut links = Vec::new();
    if is_html_element(document, node, "link")? {
        links.push(node);
    }
    for slot in descendants {
        if is_html_element(document, slot, "link")? {
            links.push(slot);
        }
    }
    Ok(links)
}

/// Host report for a tree move that would need document adoption.
///
/// Spec: WHATWG DOM §4.2.3 "adopt". `ae-dom` rows belong to one heap, so this
/// host cannot move a node to another document's tree.
pub(super) fn cross_document() -> DomHostError {
    DomHostError::NotSupported("moving a node between documents is not implemented".to_owned())
}

/// First element child of `parent`, skipping doctypes and comments.
pub(super) fn element_child(
    document: &Document,
    parent: NodeSlot,
) -> Result<Option<NodeSlot>, DomError> {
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
/// shadow-including connectivity: an element can take focus only while it is in
/// the document, including inside an open or closed shadow tree. The
/// remaining clauses are the click-focusable element set, any element carrying a
/// `tabindex` attribute, and the disabled/`input type=hidden`/inert exclusions. A
/// stale slot is not focusable; focus is a no-op rather than an error.
pub(super) fn is_focusable(document: &Document, slot: NodeSlot) -> Result<bool, DomError> {
    let Ok(node_type) = document.node_type(slot) else {
        return Ok(false);
    };
    if node_type != 1 || !document.is_connected(slot)? || document.in_inert_subtree(slot)? {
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
pub(super) fn qualified_name(name: &XmlName) -> String {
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
            XmlEvent::ProcessingInstruction { target, data } => {
                if target != "xml" {
                    let pi = document.create_processing_instruction(target, data)?;
                    let parent = parents.last().copied().ok_or(DomError::InvalidState)?;
                    document.append_child(parent, pi)?;
                }
            }
            XmlEvent::StartDocument | XmlEvent::EndDocument => {}
        }
    }
    Ok(())
}

/// Strips an XML declaration and the prolog whitespace that follows it.
///
/// `ae-xslt` emits `<?xml version="1.0" encoding="UTF-8"?>` before XML-method
/// output. A fragment parse wraps the body in an element, where a declaration
/// is forbidden and the post-declaration newline would otherwise become a text
/// node in the fragment.
pub(super) fn strip_xml_declaration(xml: &str) -> &str {
    let xml = xml.strip_prefix('\u{feff}').unwrap_or(xml);
    if let Some(rest) = xml.strip_prefix("<?xml")
        && let Some(end) = rest.find("?>")
    {
        return rest[end + 2..].trim_start_matches(|c: char| c.is_ascii_whitespace());
    }
    xml
}

/// Imports the children of `tree_node` from an XML parser tree into `parent`.
///
/// Spec: WHATWG DOM Parsing and Serialization §3, XML parsing. The traversal
/// is iterative so deeply nested result trees cannot exhaust the native stack.
/// Namespace declarations survive as `xmlns` attributes, matching
/// [`import_xml`]. XSLT result trees have no document type nodes; one in the
/// input is skipped rather than inserted inside a fragment.
pub(super) fn import_xml_tree_children(
    document: &mut Document,
    parent: ae_base::NodeSlot,
    tree: &XmlDocument,
    tree_node: usize,
) -> Result<(), DomError> {
    let mut pending: Vec<(usize, ae_base::NodeSlot)> = tree
        .children(tree_node)
        .iter()
        .rev()
        .map(|&child| (child, parent))
        .collect();
    while let Some((node, parent)) = pending.pop() {
        match tree.node_kind(node) {
            Some(XmlNodeKind::Document) => {
                for &child in tree.children(node).iter().rev() {
                    pending.push((child, parent));
                }
            }
            Some(XmlNodeKind::Element) => {
                let source = tree.element(node).ok_or(DomError::InvalidState)?;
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
                document.append_child(parent, element)?;
                for &child in tree.children(node).iter().rev() {
                    pending.push((child, element));
                }
            }
            Some(XmlNodeKind::Text) => {
                append_text(document, parent, tree.text(node).unwrap_or(""))?;
            }
            Some(XmlNodeKind::Comment) => {
                let comment = document.create_comment(tree.comment(node).unwrap_or(""))?;
                document.append_child(parent, comment)?;
            }
            Some(XmlNodeKind::ProcessingInstruction) => {
                if let Some((target, data)) = tree.processing_instruction(node)
                    && target != "xml"
                {
                    let pi = document.create_processing_instruction(target, data)?;
                    document.append_child(parent, pi)?;
                }
            }
            Some(XmlNodeKind::Doctype) | None => {}
        }
    }
    Ok(())
}

impl RuntimeDomHost {
    /// Copies the live selection range into the primary document's legacy
    /// selection value (or clears it when the selection moved elsewhere).
    pub(super) fn mirror_primary_selection_from_live(&mut self) -> Result<(), DomHostError> {
        let Some((index, id, _)) = self.selection_live else {
            self.with_at_no_layout(0, |tree| {
                tree.clear_selection();
                Ok(())
            })?;
            return Ok(());
        };
        if index != 0 {
            self.with_at_no_layout(0, |tree| {
                tree.clear_selection();
                Ok(())
            })?;
            return Ok(());
        }
        let valid = self.read_at(0, |tree| {
            let range = tree.range(id)?;
            let start = range.start();
            let end = range.end();
            Ok(tree
                .validate_boundary_point(start.node, start.offset)
                .is_ok()
                && tree.validate_boundary_point(end.node, end.offset).is_ok())
        })?;
        if valid {
            let range = self.read_at(0, |tree| tree.range(id))?;
            self.with_at_no_layout(0, |tree| {
                tree.set_selection_range(range);
                Ok(())
            })?;
        } else {
            self.with_at_no_layout(0, |tree| {
                tree.clear_selection();
                Ok(())
            })?;
        }
        Ok(())
    }
}

/// First HTML `<base href>` attribute in tree order under `scope` (WHATWG HTML §2.5.1.2).
pub(super) fn first_html_base_href(
    document: &Document,
    scope: NodeSlot,
) -> Result<Option<String>, DomError> {
    let mut stack = Vec::new();
    let mut child = document.first_child(scope)?;
    while let Some(node) = child {
        stack.push(node);
        child = document.next_sibling(node)?;
    }
    stack.reverse();
    while let Some(node) = stack.pop() {
        if document.node_type(node)? == 1
            && document.element_namespace_uri(node)? == Some(HTML_NAMESPACE_URI)
            && document.element_local_name(node)? == "base"
            && let Some(raw) = document.attribute(node, "href")?
        {
            return Ok(Some(raw.to_owned()));
        }
        let start = stack.len();
        let mut grandchild = document.first_child(node)?;
        while let Some(next) = grandchild {
            stack.push(next);
            grandchild = document.next_sibling(next)?;
        }
        stack[start..].reverse();
    }
    Ok(None)
}

/// The VM-facing `ShadowRootMode` string.
pub(super) fn shadow_mode_name(mode: ShadowRootMode) -> &'static str {
    match mode {
        ShadowRootMode::Open => "open",
        ShadowRootMode::Closed => "closed",
    }
}

/// The VM-facing `SlotAssignmentMode` string.
pub(super) fn slot_assignment_name(mode: SlotAssignmentMode) -> &'static str {
    match mode {
        SlotAssignmentMode::Named => "named",
        SlotAssignmentMode::Manual => "manual",
    }
}

/// Unpacks the opaque live-range handle the VM passes back verbatim.
/// The spec's -1/0/1 comparison result (WHATWG DOM §5.6).
pub(super) fn ordering_code(ordering: std::cmp::Ordering) -> i8 {
    match ordering {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// The first `body` element child of the document element, skipping other nodes.
pub(super) fn body_of(document: &Document) -> Result<Option<NodeSlot>, DomError> {
    let Some(html) = element_child(document, document.root())? else {
        return Ok(None);
    };
    let mut child = document.first_child(html)?;
    while let Some(node) = child {
        // WHATWG HTML §4.3.1. The body element is an HTML-namespace `body`
        // (or frameset) child of the root `html` element. XML node names keep
        // their lowercase source spelling, so this cannot compare `nodeName`
        // with the uppercase form used by HTML documents.
        if document.node_type(node)? == 1
            && document.element_namespace_uri(node)? == Some(HTML_NAMESPACE_URI)
            && matches!(document.element_local_name(node)?, "body" | "frameset")
        {
            return Ok(Some(node));
        }
        child = document.next_sibling(node)?;
    }
    Ok(None)
}

impl RuntimeDomHost {
    /// Resolves the opaque observer handle the realm stores.
    pub(super) fn observer(&self, handle: u64) -> Result<ObserverId, DomHostError> {
        usize::try_from(handle)
            .ok()
            .and_then(|index| self.observers.get(index).copied())
            .ok_or_else(|| DomHostError::NotFound("unknown mutation observer".to_owned()))
    }
}

/// A borrowed runtime document for embedder assertions.
///
/// Held only while the borrower reads the tree; no script runs during that
/// borrow.
pub(crate) fn borrow(document: &DocumentRef) -> Ref<'_, Document> {
    document.borrow()
}
