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
//! documents adopts its subtree via [`DomHost::adopt_node`] (WHATWG DOM §4.2.3
//! & §4.5) and returns handle remappings so the VM preserves JS wrapper identity.
//!
//! Selector queries are answered by the [`selectors`] adapter, which projects the tree onto
//! `ae-style`'s `Element` trait through [`StyleElement`](crate::dom::StyleElement) and
//! matches with `ae-css` selector lists. That projection is shared: it reads the live tree,
//! so a selector sees the same nodes through `document.querySelector` and through a style
//! pass.
//!
//! Focus lives here: [`RuntimeDomHost`] owns the document's focused element
//! (WHATWG HTML §6.6.2), which backs `document.activeElement` and the
//! `focus`/`blur` event sequence the VM runs. A node leaving the tree clears
//! that focus on the next read, per the focus fixup rule. `ae_dom` keeps a
//! separate focus slot for modal dialogs, so a dialog focus set outside the DOM
//! bridge is not reported by `document.activeElement` in this tier.
//!
//! Replaced content lives in `replaced`: image bytes decode through `ae-codec`
//! into intrinsic sizes, and `<img>` resolves its used content-box size from the
//! resource state, the dimension attributes, and the cascaded sizes.

use std::cell::{Cell, Ref, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_dom::{
    CollapseTo, CompareHow, Document, DomError, LiveRangeId, Namespace, ObserverId, Range,
    ShadowOptions, ShadowRootMode, SlotAssignmentMode,
};
pub use ae_js_vm::DomHostError;
use ae_js_vm::{
    AttributeName, AttributeValue, ClientRect, DomHost, MutationObserverInit, MutationRecord,
    MutationRecordKind, SelectionPoint, ShadowRootInfo,
};
use ae_xml::{XmlDocument, XmlEvent, XmlName, XmlNodeKind, XmlParser};

mod hit_test;
pub use hit_test::{
    AdoptedSheetMap, AnimationLayoutImpact, DocumentView, FileDocumentView, OfflineView,
    classify_animation_layout_impact,
};
pub mod layout_tree;
pub mod replaced;
mod selectors;
pub mod style_element;
pub mod stylesheets;
pub mod svg;

pub use style_element::{HostElementState, StyleElement};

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

/// Web-exposed per-document metadata (WHATWG DOM §4.5: document type and
/// content type). Index-aligned with [`RuntimeDomHost::documents`]; the tree
/// itself stays in `ae-dom` while the embedding-facing classification lives
/// here, where the parser and creator know which flavor they built.
#[derive(Debug, Clone)]
struct DocumentMeta {
    /// Whether this is an HTML document (name lowercasing, `contentType`).
    is_html: bool,
    /// Serialization of the document's content type (`contentType`).
    content_type: String,
}

impl DocumentMeta {
    /// Metadata for an HTML document served as `text/html`.
    fn html() -> Self {
        Self {
            is_html: true,
            content_type: "text/html".to_owned(),
        }
    }

    /// Metadata for an XML document served as `content_type`.
    fn xml(content_type: &str) -> Self {
        Self {
            is_html: false,
            content_type: content_type.to_owned(),
        }
    }
}

/// The runtime documents shared between the realm host and the embedder.
///
/// Cloning shares the same documents: an embedder can install one handle in a
/// realm and keep another for devtools bridges. Document 0 is the realm's
/// primary document; `DOMParser` and `createHTMLDocument` append more.
type LayoutCacheKey = (u64, u64, Option<u64>, u64, u64);

/// A layout with the styles it was built from.
type StyledLayout = (Arc<ae_render_tree::StyleMap>, ae_layout::Fragment);

#[derive(Debug)]
pub(crate) struct SharedDocuments {
    documents: Vec<Rc<RefCell<Document>>>,
    /// Per-document [`DocumentMeta`], index-aligned with `documents`.
    meta: Vec<DocumentMeta>,
    /// Nested browsing contexts (`iframe`, `object`): `(parent_doc, host_slot) -> (source, child_doc)`.
    nested: std::collections::HashMap<(usize, NodeSlot), (String, usize)>,
    /// Active CSSOM rule overrides for `<style>`/`<link>` owners: `(doc_idx, owner_slot) -> css_text`.
    cssom_sheet_overrides: std::collections::HashMap<(usize, NodeSlot), String>,
    /// Active `adoptedStyleSheets` per tree scope: `(doc_idx, shadow_host) -> parsed_sheets`.
    adopted_sheets: std::collections::HashMap<
        (usize, Option<NodeSlot>),
        Vec<std::sync::Arc<ae_css::stylesheet::Stylesheet>>,
    >,
    /// Connected HTML `<script>` elements the realm inserted through the host
    /// and that still await classic-script preparation, in insertion order.
    ///
    /// Spec: WHATWG HTML §4.12.1. The host cannot re-enter the realm from a
    /// mutation callback, so it records the element here and the window
    /// prepares the batch at its next safe point.
    pending_scripts: Vec<NodeSlot>,
    /// Connected HTML `<link rel="stylesheet">` handles whose linked resource
    /// load task must be queued on the realm event loop (WHATWG HTML §4.2.4.11).
    pending_stylesheet_links: Vec<u64>,
    /// Monotonic revision bumped whenever primary-document tree/CSSOM state changes.
    doc_epoch: u64,
    /// Monotonic revision bumped on paint-only mutations (e.g. `<canvas>` 2D
    /// draws) that require repaint without invalidating DOM layout caches.
    paint_epoch: u64,
    cached_layout: Option<(LayoutCacheKey, Arc<StyledLayout>)>,
    /// Classified layout/geometry impact of active `@keyframes` animations for
    /// `(doc_epoch, style_epoch)`.
    layout_anim_impact: Option<(u64, u64, AnimationLayoutImpact)>,
    cached_styles: Option<(LayoutCacheKey, Arc<ae_render_tree::StyleMap>)>,
    cached_cssom_styles: Option<(LayoutCacheKey, Arc<ae_render_tree::StyleMap>)>,
    /// Cached first HTML `<base href>` attribute in primary document (`(doc_epoch, raw_href)`).
    cached_base_href: Option<(u64, Option<String>)>,
}

pub(crate) type SharedDocumentsRef = Rc<RefCell<SharedDocuments>>;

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

/// Shared "this document's computed style may be stale" signal.
///
/// # Model
///
/// Spec: WHATWG HTML, "update the rendering" (the style/recalc step) and
/// CSSOM §5.2 (the style-recalculation boundary). The document has no retained
/// computed-style table in this tier: every style consumer (CSSOM reads,
/// `getBoundingClientRect`/`elementFromPoint`, layout for paint) rebuilds the
/// cascade from the live tree. The flag is therefore an *eager-restyle hint*,
/// not a cache validity bit:
///
/// - [`crate::WindowProxy::pump_animation_frames`] consumes it to run one
///   cascade at a rendering opportunity, which is what detects/starts CSS
///   transitions and lets the host dispatch `transitionend` at the right frame.
/// - [`crate::WindowProxy::flush_styles`] is the explicit boundary for an
///   embedder that presents a frame without going through the update step.
/// - A successful build clears it; every host mutation that can change selector
///   matching or a declaration sets it.
///
/// Because no consumer reads a stale style table, a missed invalidation can only
/// defer the *eager* pass (and with it transition discovery), never return a
/// stale computed value. That is why the flag is deliberately conservative
/// rather than a precise invalidation set: the style engine's
/// [`ae_style::invalidation`] analysis answers "which elements may need
/// restyling", and this tier has no incremental cascade to feed that answer
/// into.
///
/// # Limits
///
/// - Granularity is the whole document. A mutation costs a full cascade (the
///   next style consumer rebuilds anyway); there is no subtree restyle.
/// - Character-data changes are layout-only unless the element's `:empty` state
///   can flip, because that is the only selector that reads text. A host that
///   adds a selector on text (none exists in CSS) would have to widen this.
/// - Changes the DOM cannot see — a viewport or container size change, a media
///   feature change, a stylesheet that finished loading outside the document —
///   need [`crate::WindowProxy::mark_style_dirty`] from the embedder.
/// - CSS animations are not sampled by the rendering update. Their sampled value
///   is a pure function of [`ae_dom::Document::transition_time_ms`], which the
///   update still advances every frame, and every consumer that needs the value
///   rebuilds it from that clock. Only transitions carry cross-frame state
///   (active phase, `transitionend`), so only transitions force the eager pass.
/// - Transitions are display and opacity in this tier; other properties switch
///   without an interpolation.
#[derive(Debug, Clone, Default)]
pub struct StyleInvalidation {
    /// Set by a host mutation or embedder signal, cleared by a successful build.
    dirty: Rc<Cell<bool>>,
    /// Full style passes this host's rendering-update seam has performed.
    builds: Rc<Cell<u64>>,
    /// Monotonic epoch bumped whenever `mark_dirty` is called.
    epoch: Rc<Cell<u64>>,
}

impl StyleInvalidation {
    /// Marks the document's computed style stale.
    pub fn mark_dirty(&self) {
        self.dirty.set(true);
        self.epoch.set(self.epoch.get().wrapping_add(1));
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.get()
    }

    /// Whether a mutation or embedder signal arrived since the last build.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.dirty.get()
    }

    /// Records a successful full style build and clears the stale flag.
    pub fn note_build(&self) {
        self.builds.set(self.builds.get().saturating_add(1));
        self.dirty.set(false);
    }

    /// Clears the stale flag after a full build performed outside this seam.
    ///
    /// CSSOM and geometry reads rebuild the whole cascade through the document
    /// view; the eager rendering-update pass has nothing left to do, so it can
    /// skip the frame (CSSOM §5.2 style-recalculation boundary).
    pub fn clear_dirty(&self) {
        self.dirty.set(false);
    }

    /// Number of full style passes performed through this seam.
    #[must_use]
    pub fn builds(&self) -> u64 {
        self.builds.get()
    }
}

#[derive(Clone, Debug)]
pub struct RuntimeDomHost {
    view: Rc<RefCell<Rc<dyn DocumentView>>>,
    shared: SharedDocumentsRef,
    /// The primary document's focused element, `None` while focus rests on the
    /// viewport.
    ///
    /// Spec: WHATWG HTML §6.6.2, "focused area of the document". This is the
    /// storage behind `document.activeElement` and the `focus`/`blur` event
    /// sequence.
    focused: Option<NodeSlot>,
    /// `true` when the selection's focus precedes its anchor (Selection API
    /// §Definition, "direction"). `ae-dom` stores the range in tree order, so
    /// the direction lives beside it.
    selection_backwards: bool,
    /// The selection's live range: owning document, registry id, and the opaque
    /// handle its wrapper uses. The selection is a real live range, so
    /// `getRangeAt()` returns a view that mutations keep adjusting, and its points
    /// may live in another document than the primary one.
    selection_live: Option<(usize, LiveRangeId, u64)>,
    /// Bumped on every mutating document borrow. The mutation epoch mixed into
    /// live-collection cache keys also covers detached subtrees, which never bump
    /// the document/layout epochs.
    mutation_serial: std::cell::Cell<u64>,
    /// Host observers in creation order. The realm stores the returned index as
    /// the opaque observer handle; the identifier itself is not representation-
    /// stable across documents, so the host owns the mapping.
    observers: Vec<ObserverId>,
    /// Live `Range` handles mapped to `(document_index, LiveRangeId)` so ranges
    /// created on secondary documents (e.g. `createHTMLDocument`) or moved
    /// across documents (WHATWG DOM §5.6) dispatch to their owning tree.
    /// Range handle → (range document, live id, start document, end document).
    ///
    /// A range may hold one endpoint in another document (`setEnd` of a foreign
    /// node), so each endpoint remembers the document that validates it.
    ranges: std::collections::HashMap<u64, (usize, LiveRangeId, usize, usize)>,
    /// Monotonic counter for opaque host range handles.
    next_range_handle: u64,
    /// Shared eager-restyle hint with the window that owns this host.
    style: StyleInvalidation,
}

/// The embedder-visible half of one installed document.
pub type DocumentRef = Rc<RefCell<Document>>;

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
        let document = Rc::new(RefCell::new(document));
        let shared = Rc::new(RefCell::new(SharedDocuments {
            documents: vec![Rc::clone(&document)],
            meta: vec![DocumentMeta::html()],
            nested: std::collections::HashMap::new(),
            cssom_sheet_overrides: std::collections::HashMap::new(),
            adopted_sheets: std::collections::HashMap::new(),
            pending_scripts: Vec::new(),
            pending_stylesheet_links: Vec::new(),
            doc_epoch: 0,
            paint_epoch: 0,
            cached_layout: None,
            layout_anim_impact: None,
            cached_styles: None,
            cached_cssom_styles: None,
            cached_base_href: None,
        }));
        Ok((
            Self {
                view: Rc::new(RefCell::new(Rc::new(OfflineView))),
                shared,
                focused: None,
                selection_backwards: false,
                selection_live: None,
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
    fn register_range(&mut self, doc_index: usize, live_id: LiveRangeId) -> u64 {
        self.next_range_handle = self.next_range_handle.wrapping_add(1).max(1);
        let handle = self.next_range_handle;
        self.ranges
            .insert(handle, (doc_index, live_id, doc_index, doc_index));
        handle
    }

    /// Resolves an opaque range handle to its owning document index and id.
    fn lookup_range(&self, range: u64) -> Result<(usize, LiveRangeId), DomHostError> {
        self.ranges
            .get(&range)
            .map(|(document, id, _, _)| (*document, *id))
            .ok_or_else(|| dom_host_error(DomError::NotFound))
    }

    /// Full endpoint documents of a range handle.
    fn lookup_range_documents(&self, range: u64) -> Result<(usize, usize), DomHostError> {
        self.ranges
            .get(&range)
            .map(|(_, _, start, end)| (*start, *end))
            .ok_or_else(|| dom_host_error(DomError::NotFound))
    }

    /// Executes a range boundary-setting operation against `node`, atomically
    /// re-rooting the live range into `node`'s document when it targets a
    /// different document tree (WHATWG DOM §5.6).
    fn with_range_on_node<T>(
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

    /// Updates live-range endpoints referencing nodes adopted from `src_doc`
    /// into `dest_doc` (WHATWG DOM §4.5 adopt / §5.6 live ranges).
    fn remap_adopted_ranges(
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

    /// Gives a freshly inserted frame element its initial `about:blank`
    /// document.
    ///
    /// Spec: WHATWG HTML §4.8.5 — a nested browsing context is created when the
    /// element becomes a frame owner, synchronously with the insertion, so
    /// `contentDocument` is already available in the same task.
    fn ensure_frame_document(&mut self, node: ae_base::NodeSlot) -> Result<(), DomHostError> {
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
    fn document_insert_error(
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
    fn range_set_endpoint(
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
        let document = Rc::new(RefCell::new(document));
        let shared = Rc::new(RefCell::new(SharedDocuments {
            documents: vec![Rc::clone(&document)],
            meta: vec![DocumentMeta::xml(content_type)],
            nested: std::collections::HashMap::new(),
            cssom_sheet_overrides: std::collections::HashMap::new(),
            adopted_sheets: std::collections::HashMap::new(),
            pending_scripts: Vec::new(),
            pending_stylesheet_links: Vec::new(),
            doc_epoch: 0,
            paint_epoch: 0,
            cached_layout: None,
            layout_anim_impact: None,
            cached_styles: None,
            cached_cssom_styles: None,
            cached_base_href: None,
        }));
        Ok((
            Self {
                view: Rc::new(RefCell::new(Rc::new(OfflineView))),
                shared,
                focused: None,
                selection_backwards: false,
                selection_live: None,
                mutation_serial: std::cell::Cell::new(0),
                observers: Vec::new(),
                ranges: std::collections::HashMap::new(),
                next_range_handle: 0,
                style: StyleInvalidation::default(),
            },
            document,
        ))
    }

    /// Replaces the [`DocumentView`] backing CSSOM, layout, and media-query
    /// queries across every clone of this host, invalidating cached style and
    /// layout snapshots (CSSOM View §4 & §5).
    pub fn set_document_view(&self, view: Rc<dyn DocumentView>) {
        *self.view.borrow_mut() = view;
        self.bump_primary_layout_epoch();
        self.style.mark_dirty();
    }

    fn view(&self) -> Rc<dyn DocumentView> {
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

/// `Node.ELEMENT_NODE` (WHATWG DOM §4.4).
const ELEMENT_NODE: u16 = 1;
/// `Node.TEXT_NODE` (WHATWG DOM §4.4).
const TEXT_NODE: u16 = 3;
/// `Node.PROCESSING_INSTRUCTION_NODE` (WHATWG DOM §4.4).
const PROCESSING_INSTRUCTION_NODE: u16 = 7;
/// `Node.CDATA_SECTION_NODE` (WHATWG DOM §4.4).
const CDATA_NODE: u16 = 4;
/// `Node.DOCUMENT_FRAGMENT_NODE` (WHATWG DOM §4.4).
const DOCUMENT_FRAGMENT_NODE: u16 = 11;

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

fn text_replacement_invalidates_style(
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
fn node_insertion_invalidates_style(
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
fn mix_revision(words: &[u64]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &word in words {
        hash ^= word;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

impl SharedDocuments {
    pub(crate) fn bump_layout_epoch(&mut self) {
        self.doc_epoch = self.doc_epoch.wrapping_add(1);
        self.cached_layout = None;
        self.cached_styles = None;
        self.cached_cssom_styles = None;
        self.cached_base_href = None;
    }

    pub(crate) fn clear_primary_nested(&mut self) {
        self.nested.retain(|&(parent_doc, _), _| parent_doc != 0);
        self.cssom_sheet_overrides
            .retain(|&(doc_idx, _), _| doc_idx != 0);
        self.adopted_sheets.retain(|&(doc_idx, _), _| doc_idx != 0);
        // The queued elements belong to the replaced tree; their slots are
        // stale once the new document body is installed.
        self.pending_scripts.clear();
        self.pending_stylesheet_links.clear();
        self.bump_layout_epoch();
    }

    /// Records `slot` for classic-script preparation unless it is already queued.
    pub(crate) fn queue_pending_script(&mut self, slot: NodeSlot) {
        if !self.pending_scripts.contains(&slot) {
            self.pending_scripts.push(slot);
        }
    }

    /// Removes every queued script element, in insertion order.
    pub(crate) fn take_pending_scripts(&mut self) -> Vec<NodeSlot> {
        std::mem::take(&mut self.pending_scripts)
    }

    /// Records `handle` for asynchronous `<link rel="stylesheet">` load event
    /// delivery unless it is already queued.
    pub(crate) fn queue_pending_stylesheet_link(&mut self, handle: u64) {
        if !self.pending_stylesheet_links.contains(&handle) {
            self.pending_stylesheet_links.push(handle);
        }
    }

    /// Drains queued `<link rel="stylesheet">` handles in insertion order.
    pub(crate) fn take_pending_stylesheet_links(&mut self) -> Vec<u64> {
        if self.pending_stylesheet_links.is_empty() {
            return Vec::new();
        }
        std::mem::take(&mut self.pending_stylesheet_links)
    }

    pub(crate) fn has_nested_source(&self, host_slot: NodeSlot, source: &str) -> bool {
        self.nested
            .get(&(0, host_slot))
            .is_some_and(|(existing, _)| existing == source)
    }

    pub(crate) fn attach_nested_document(
        &mut self,
        host_slot: NodeSlot,
        source: &str,
        child_ref: DocumentRef,
    ) -> Result<(DocumentRef, bool), DomError> {
        if let Some((existing_source, child_idx)) = self.nested.get(&(0, host_slot))
            && existing_source == source
            && let Some(doc) = self.documents.get(*child_idx)
        {
            return Ok((Rc::clone(doc), false));
        }
        if self.documents.len() >= MAX_DOCUMENTS {
            return Err(DomError::InvalidState);
        }
        let child_idx = self.documents.len();
        self.documents.push(Rc::clone(&child_ref));
        self.meta.push(DocumentMeta::html());
        self.nested
            .insert((0, host_slot), (source.to_owned(), child_idx));
        self.bump_layout_epoch();
        Ok((child_ref, true))
    }
}

impl RuntimeDomHost {
    /// Appends `document` and returns its document-node handle.
    fn push(&mut self, document: Document, meta: DocumentMeta) -> Result<u64, DomHostError> {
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

    fn clear_sheet_override(&self, index: usize, slot: NodeSlot) {
        if let Ok(mut shared) = self.shared.try_borrow_mut()
            && shared
                .cssom_sheet_overrides
                .remove(&(index, slot))
                .is_some()
            && index == 0
        {
            shared.bump_layout_epoch();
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
    fn note_inserted_scripts(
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
    fn note_inserted_stylesheet_links(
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
    fn note_mutated_stylesheet_link_attr(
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

    fn cssom_state_for_doc(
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
    fn meta_at(&self, index: usize) -> Result<DocumentMeta, DomHostError> {
        let shared = self
            .shared
            .try_borrow()
            .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
        shared.meta.get(index).cloned().ok_or_else(|| {
            DomHostError::NotFound("node handle names an unknown document".to_owned())
        })
    }

    /// The document at `index`, or `NotFoundError` for a forged handle.
    fn document_at(&self, index: usize) -> Result<DocumentRef, DomHostError> {
        let shared = self
            .shared
            .try_borrow()
            .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
        shared.documents.get(index).cloned().ok_or_else(|| {
            DomHostError::NotFound("node handle names an unknown document".to_owned())
        })
    }

    fn cached_anim_impact(&self, shared: &SharedDocuments) -> Option<AnimationLayoutImpact> {
        let style_epoch = self.style.epoch();
        shared
            .layout_anim_impact
            .filter(|&(de, se, _)| de == shared.doc_epoch && se == style_epoch)
            .map(|(_, _, impact)| impact)
    }

    fn resample_time_for_layout(&self, document: &Document) -> Option<f64> {
        if !self.view().samples_live_animation_clock() {
            return None;
        }
        let shared = self.shared.try_borrow().ok()?;
        (self.cached_anim_impact(&shared) == Some(AnimationLayoutImpact::CompositorTransformOnly))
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
            shared.doc_epoch,
            self.style.epoch(),
            transition_clock,
            vw.to_bits(),
            vh.to_bits(),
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
        let layout_depends_on_clock = document.has_geometry_affecting_transitions()
            || (view.samples_live_animation_clock()
                && document.has_active_css_animations()
                && !matches!(
                    self.cached_anim_impact(&shared),
                    Some(
                        AnimationLayoutImpact::None
                            | AnimationLayoutImpact::CompositorTransformOnly
                    )
                ));
        let transition_clock =
            layout_depends_on_clock.then(|| document.transition_time_ms().to_bits());
        Some((
            shared.doc_epoch,
            self.style.epoch(),
            transition_clock,
            vw.to_bits(),
            vh.to_bits(),
        ))
    }

    fn cached_layout(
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
            let doc_epoch = shared.doc_epoch;
            shared.layout_anim_impact = Some((doc_epoch, style_epoch, impact));
        }
        if let Some(key) = self.layout_cache_key(document)
            && let Ok(mut shared) = self.shared.try_borrow_mut()
        {
            shared.cached_layout = Some((key, Arc::clone(&built)));
        }
        Ok(built)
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

    fn cached_styles(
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
        self.mutation_serial
            .set(self.mutation_serial.get().wrapping_add(1));
        let out = call(&mut document).map_err(dom_host_error);
        if out.is_ok()
            && index == 0
            && let Ok(mut shared) = self.shared.try_borrow_mut()
        {
            shared.bump_layout_epoch();
        }
        out
    }

    fn bump_primary_layout_epoch(&self) {
        if let Ok(mut shared) = self.shared.try_borrow_mut() {
            shared.bump_layout_epoch();
        }
    }

    /// Mutates `Document` in `index` without invalidating layout/style caches.
    /// Used for detached node creation, observer bookkeeping, live `Range`
    /// boundary moves, cookies, and selection updates that do not alter the
    /// connected box tree.
    fn with_at_no_layout<T>(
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

    fn with_no_layout<T>(
        &self,
        call: impl FnOnce(&mut Document) -> Result<T, DomError>,
    ) -> Result<T, DomHostError> {
        self.with_at_no_layout(0, call)
    }

    /// Mutates a canvas bitmap in `index` without invalidating DOM style/layout caches.
    fn with_canvas_at<T>(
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
fn pack_in(index: usize, slot: NodeSlot) -> u64 {
    let document = u64::try_from(index).unwrap_or_default() & FIELD_MASK;
    let generation = u64::from(slot.generation()) & FIELD_MASK;
    (document << DOCUMENT_SHIFT) | (generation << GENERATION_SHIFT) | u64::from(slot.raw_index())
}

/// Packs a node slot into the opaque handle the realm stores.
fn pack(slot: NodeSlot) -> u64 {
    pack_in(0, slot)
}

/// The slot of `handle` in its own document.
fn slot_of(handle: u64) -> NodeSlot {
    unpack(handle).1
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

fn convert_canvas_blend(blend: ae_js_vm::CanvasBlend) -> ae_dom::CanvasBlendMode {
    match blend {
        ae_js_vm::CanvasBlend::SourceOver => ae_dom::CanvasBlendMode::SourceOver,
        ae_js_vm::CanvasBlend::Lighter => ae_dom::CanvasBlendMode::Lighter,
        ae_js_vm::CanvasBlend::Copy => ae_dom::CanvasBlendMode::Copy,
        ae_js_vm::CanvasBlend::DestinationOver => ae_dom::CanvasBlendMode::DestinationOver,
        ae_js_vm::CanvasBlend::SourceAtop => ae_dom::CanvasBlendMode::SourceAtop,
        ae_js_vm::CanvasBlend::DestinationOut => ae_dom::CanvasBlendMode::DestinationOut,
    }
}

fn convert_canvas_commands(commands: &[ae_js_vm::CanvasPathOp]) -> Vec<ae_dom::CanvasPathCommand> {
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

fn convert_canvas_paint<'a>(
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

/// The HTML namespace, WHATWG Infra §6.
const HTML_NAMESPACE_URI: &str = "http://www.w3.org/1999/xhtml";
/// SVG namespace URI (WHATWG DOM §4.5.1 `createDocument` content-type mapping).
const SVG_NAMESPACE_URI: &str = "http://www.w3.org/2000/svg";

/// HTML's listed form-associated element local names, WHATWG HTML §4.10.18.1.
const LISTED_FORM_ASSOCIATED: [&str; 7] = [
    "input", "textarea", "button", "select", "fieldset", "object", "output",
];

/// Collects `root`'s descendants in tree order, excluding `root` itself.
fn collect_preorder(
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
fn is_html_element(document: &Document, node: NodeSlot, name: &str) -> Result<bool, DomError> {
    Ok(document.node_type(node)? == 1
        && document.element_local_name(node)? == name
        && document.element_namespace_uri(node)? == Some(HTML_NAMESPACE_URI))
}

/// Whether `node` is a listed form-associated element (HTML §4.10.18.1).
fn is_listed_form_associated(document: &Document, node: NodeSlot) -> Result<bool, DomError> {
    if document.node_type(node)? != 1 {
        return Ok(false);
    }
    Ok(LISTED_FORM_ASSOCIATED.contains(&document.element_local_name(node)?))
}

/// HTML `script` elements in `node`'s subtree, following the child tree.
///
/// A document fragment contributes the children it is about to move, so the
/// caller must collect before the insertion detaches them.
fn script_candidates(document: &Document, node: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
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
fn stylesheet_link_candidates(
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

/// Whether `slot` is a focusable area (WHATWG HTML §6.6.2).
///
/// This tier has no layout, so "being rendered" and "not inert" reduce to
/// shadow-including connectivity: an element can take focus only while it is in
/// the document, including inside an open or closed shadow tree. The
/// remaining clauses are the click-focusable element set, any element carrying a
/// `tabindex` attribute, and the disabled/`input type=hidden` exclusions. A stale
/// slot is not focusable; focus is a no-op rather than an error.
fn is_focusable(document: &Document, slot: NodeSlot) -> Result<bool, DomError> {
    let Ok(node_type) = document.node_type(slot) else {
        return Ok(false);
    };
    if node_type != 1 || !document.is_connected(slot)? {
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
fn strip_xml_declaration(xml: &str) -> &str {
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
fn import_xml_tree_children(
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
    fn mirror_primary_selection_from_live(&mut self) -> Result<(), DomHostError> {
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

impl DomHost for RuntimeDomHost {
    fn create_element(&mut self, name: &str) -> Result<u64, DomHostError> {
        self.with_no_layout(|document| document.create_element(name))
            .map(pack)
    }

    fn create_element_in(&mut self, document: u64, name: &str) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        self.with_at_no_layout(index, |target| target.create_element(name))
            .map(|slot| pack_in(index, slot))
    }

    fn create_element_xml_in(&mut self, document: u64, name: &str) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        let xhtml = self
            .meta_at(index)
            .is_ok_and(|meta| meta.content_type == "application/xhtml+xml");
        self.with_at_no_layout(index, |target| {
            if xhtml {
                // WHATWG DOM §4.5. An `application/xhtml+xml` document is XML
                // for casing, but `createElement` still uses the HTML namespace.
                target.create_element_ns_uri(Some(HTML_NAMESPACE_URI), name)
            } else {
                target.create_element_xml(name)
            }
        })
        .map(|slot| pack_in(index, slot))
    }

    fn create_element_ns(
        &mut self,
        namespace: Option<&str>,
        qualified_name: &str,
    ) -> Result<u64, DomHostError> {
        self.with_no_layout(|document| document.create_element_ns_uri(namespace, qualified_name))
            .map(pack)
    }

    fn create_element_ns_in(
        &mut self,
        document_handle: u64,
        namespace: Option<&str>,
        qualified_name: &str,
    ) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document_handle);
        self.with_at_no_layout(index, |document| {
            document.create_element_ns_uri(namespace, qualified_name)
        })
        .map(|slot| pack_in(index, slot))
    }

    fn create_text(&mut self, data: &str) -> Result<u64, DomHostError> {
        self.with_no_layout(|document| document.create_text(data))
            .map(pack)
    }

    fn create_text_in(&mut self, document: u64, data: &str) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        self.with_at_no_layout(index, |target| target.create_text(data))
            .map(|slot| pack_in(index, slot))
    }

    fn create_document_fragment(&mut self) -> Result<u64, DomHostError> {
        self.with_no_layout(Document::create_document_fragment)
            .map(pack)
    }

    fn create_document_fragment_in(&mut self, document: u64) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        self.with_at_no_layout(index, Document::create_document_fragment)
            .map(|slot| pack_in(index, slot))
    }

    fn create_comment(&mut self, data: &str) -> Result<u64, DomHostError> {
        self.with_no_layout(|document| document.create_comment(data))
            .map(pack)
    }

    /// `Document.createCDATASection(data)` on `document`, WHATWG DOM §4.11.
    ///
    /// Returns `NotSupported` for an HTML document, which the bridge maps onto
    /// `NotSupportedError` (WHATWG DOM §4.5).
    fn create_cdata_section_in(&mut self, document: u64, data: &str) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        self.with_at_no_layout(index, |target| target.create_cdata_section(data))
            .map(|slot| pack_in(index, slot))
    }

    fn create_comment_in(&mut self, document: u64, data: &str) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        self.with_at_no_layout(index, |target| target.create_comment(data))
            .map(|slot| pack_in(index, slot))
    }

    fn create_processing_instruction_in(
        &mut self,
        document: u64,
        target: &str,
        data: &str,
    ) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        self.with_at_no_layout(index, |doc| doc.create_processing_instruction(target, data))
            .map(|slot| pack_in(index, slot))
    }

    fn processing_instruction_target(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |doc| {
            doc.processing_instruction_target(slot).map(str::to_owned)
        })
    }

    fn set_html_unsafe(&mut self, handle: u64, html: &str) -> Result<(), DomHostError> {
        let (index, slot) = unpack(handle);
        self.with_at(index, |doc| doc.set_html_unsafe(slot, html))?;
        self.style.mark_dirty();
        self.clear_sheet_override(index, slot);
        Ok(())
    }

    fn drain_details_toggles(&mut self) -> Result<Vec<(u64, String, String)>, DomHostError> {
        let count = self
            .shared
            .try_borrow()
            .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?
            .documents
            .len();
        let mut out = Vec::new();
        for index in 0..count {
            let toggles =
                self.with_at_no_layout(index, |doc| Ok(doc.drain_details_toggles_for_host()))?;
            for toggle in toggles {
                out.push((
                    pack_in(index, toggle.element),
                    toggle.old_state.to_owned(),
                    toggle.new_state.to_owned(),
                ));
            }
        }
        Ok(out)
    }

    fn create_document_type(
        &mut self,
        name: &str,
        public_id: &str,
        system_id: &str,
    ) -> Result<u64, DomHostError> {
        self.with_no_layout(|document| document.create_document_type(name, public_id, system_id))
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
        self.with_at_no_layout(index, |target| {
            target.create_document_type(name, public_id, system_id)
        })
        .map(|slot| pack_in(index, slot))
    }

    fn parse_html_document(&mut self, text: &str) -> Result<u64, DomHostError> {
        let document = Self::html_document(text)?;
        self.push(document, DocumentMeta::html())
    }

    fn parse_xml_document(&mut self, text: &str, content_type: &str) -> Result<u64, DomHostError> {
        let document = Self::xml_document(text)?;
        // Spec: WHATWG DOM Parsing §3 — the document's content type is the
        // SupportedType it was parsed as.
        self.push(document, DocumentMeta::xml(content_type))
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
        self.push(document, DocumentMeta::html())
    }

    fn append_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
        let (index, parent_slot) = unpack(parent);
        let (child_document, child_slot) = unpack(child);
        if child_document != index {
            return Err(self.document_insert_error(
                index,
                parent_slot,
                None,
                child_document,
                child_slot,
            )?);
        }
        // Collected before the insertion: a fragment detaches its children as
        // it moves them, so the subtree is only readable now.
        let (scripts, links) = self.read_at(index, |document| {
            Ok((
                script_candidates(document, child_slot)?,
                stylesheet_link_candidates(document, child_slot)?,
            ))
        })?;
        let (affects_connected, style_changed) = self
            .read_at(index, |document| {
                let connected = index == 0
                    && (document.is_connected(parent_slot)?
                        || document.is_connected(child_slot)?);
                let style = connected
                    && node_insertion_invalidates_style(document, parent_slot, child_slot)?;
                Ok((connected, style))
            })
            .unwrap_or((index == 0, index == 0));
        self.with_at_no_layout(index, |document| {
            document.append_child(parent_slot, child_slot).map(|_| ())
        })?;
        if affects_connected {
            self.bump_primary_layout_epoch();
            if style_changed {
                self.style.mark_dirty();
            }
        }
        self.clear_sheet_override(index, parent_slot);
        self.note_inserted_scripts(index, &scripts)?;
        self.note_inserted_stylesheet_links(index, &links)?;
        if index == 0 {
            self.ensure_frame_document(child_slot)?;
        }
        Ok(())
    }

    fn insert_before(
        &mut self,
        parent: u64,
        node: u64,
        child: Option<u64>,
    ) -> Result<u64, DomHostError> {
        let (index, parent_slot) = unpack(parent);
        let (node_document, node_slot) = unpack(node);
        let child_slot = match child {
            Some(child) => {
                let (child_document, slot) = unpack(child);
                if child_document != index || node_document != index {
                    // The parent's document decides the rules; the error path
                    // orders the parent-kind and reference-child checks before
                    // the cross-document ones.
                    return Err(self.document_insert_error(
                        index,
                        parent_slot,
                        Some(slot),
                        node_document,
                        node_slot,
                    )?);
                }
                Some(slot)
            }
            None => None,
        };
        if node_document != index {
            // Spec: WHATWG DOM §4.2.3 — a Document node is never adopted, and
            // inserting one is invalid; the reference-child check (step 3) has to
            // win first, so look at `child` before reporting the hierarchy error.
            return Err(self.document_insert_error(
                index,
                parent_slot,
                child_slot,
                node_document,
                node_slot,
            )?);
        }
        let (scripts, links) = self.read_at(index, |document| {
            Ok((
                script_candidates(document, node_slot)?,
                stylesheet_link_candidates(document, node_slot)?,
            ))
        })?;
        let (affects_connected, style_changed) = self
            .read_at(index, |document| {
                let connected = index == 0
                    && (document.is_connected(parent_slot)? || document.is_connected(node_slot)?);
                let style = connected
                    && node_insertion_invalidates_style(document, parent_slot, node_slot)?;
                Ok((connected, style))
            })
            .unwrap_or((index == 0, index == 0));
        let inserted = self.with_at_no_layout(index, |document| match child_slot {
            Some(child) => document.insert_before(parent_slot, node_slot, child),
            None => document.append_child(parent_slot, node_slot),
        })?;
        if affects_connected {
            self.bump_primary_layout_epoch();
            if style_changed {
                self.style.mark_dirty();
            }
        }
        self.clear_sheet_override(index, parent_slot);
        self.note_inserted_scripts(index, &scripts)?;
        self.note_inserted_stylesheet_links(index, &links)?;
        if index == 0 {
            self.ensure_frame_document(inserted)?;
        }
        Ok(pack_in(index, inserted))
    }

    fn replace_child(&mut self, parent: u64, node: u64, child: u64) -> Result<u64, DomHostError> {
        let (index, parent_slot) = unpack(parent);
        let (node_document, node_slot) = unpack(node);
        let (child_document, child_slot) = unpack(child);
        if child_document != index || node_document != index {
            return Err(self.document_insert_error(
                index,
                parent_slot,
                Some(child_slot),
                node_document,
                node_slot,
            )?);
        }
        let (scripts, links) = self.read_at(index, |document| {
            Ok((
                script_candidates(document, node_slot)?,
                stylesheet_link_candidates(document, node_slot)?,
            ))
        })?;
        // A replacement removes the old child and inserts the new one, so either
        // side can change structural matching (`:nth-child`, `:empty`, `:has`).
        let (affects_connected, style_changed) = self
            .read_at(index, |document| {
                let connected = index == 0
                    && (document.is_connected(parent_slot)?
                        || document.is_connected(node_slot)?
                        || document.is_connected(child_slot)?);
                let style = connected
                    && (node_insertion_invalidates_style(document, parent_slot, node_slot)?
                        || node_insertion_invalidates_style(document, parent_slot, child_slot)?);
                Ok((connected, style))
            })
            .unwrap_or((index == 0, index == 0));
        let replaced = self.with_at_no_layout(index, |document| {
            document.replace_child(parent_slot, node_slot, child_slot)
        })?;
        if affects_connected {
            self.bump_primary_layout_epoch();
            if style_changed {
                self.style.mark_dirty();
            }
        }
        self.clear_sheet_override(index, parent_slot);
        self.note_inserted_scripts(index, &scripts)?;
        self.note_inserted_stylesheet_links(index, &links)?;
        if index == 0 {
            self.ensure_frame_document(node_slot)?;
        }
        Ok(pack_in(index, replaced))
    }

    fn clone_node(&mut self, handle: u64, deep: bool) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(handle);
        let node_type = self.read_at(index, |document| document.node_type(slot))?;
        if node_type == 9 {
            let cloned = self.read_at(index, |document| document.clone_document(deep))?;
            let meta = {
                let shared = self
                    .shared
                    .try_borrow()
                    .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
                shared
                    .meta
                    .get(index)
                    .cloned()
                    .unwrap_or_else(DocumentMeta::html)
            };
            return self.push(cloned, meta);
        }
        self.with_at_no_layout(index, |document| document.clone_node(slot, deep))
            .map(|slot| pack_in(index, slot))
    }

    fn import_node(&mut self, doc: u64, handle: u64, deep: bool) -> Result<u64, DomHostError> {
        let (doc_index, doc_slot) = unpack(doc);
        let doc_type = self.read_at(doc_index, |document| document.node_type(doc_slot))?;
        if doc_type != 9 {
            return Err(DomHostError::InvalidNodeType(
                "importNode receiver must be a Document".to_owned(),
            ));
        }
        let (src_index, src_slot) = unpack(handle);
        if doc_index == src_index {
            return self
                .with_at(doc_index, |document| document.clone_node(src_slot, deep))
                .map(|slot| pack_in(doc_index, slot));
        }
        let dest_ref = self.document_at(doc_index)?;
        let src_ref = self.document_at(src_index)?;
        let mut dest = dest_ref
            .try_borrow_mut()
            .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
        let src = src_ref
            .try_borrow()
            .map_err(|_| DomHostError::Host("source document is busy".to_owned()))?;
        let cloned = src
            .clone_node_into(&mut dest, src_slot, deep)
            .map_err(dom_host_error)?;
        Ok(pack_in(doc_index, cloned))
    }

    fn adopt_node(
        &mut self,
        doc: u64,
        handle: u64,
    ) -> Result<(u64, Vec<(u64, u64)>), DomHostError> {
        let (doc_index, doc_slot) = unpack(doc);
        let doc_type = self.read_at(doc_index, |document| document.node_type(doc_slot))?;
        if doc_type != 9 {
            return Err(DomHostError::InvalidNodeType(
                "adoptNode receiver must be a Document".to_owned(),
            ));
        }
        let (src_index, src_slot) = unpack(handle);
        let src_type = self.read_at(src_index, |document| document.node_type(src_slot))?;
        // WHATWG DOM §4.5 `adoptNode` step 1: Document throws NotSupportedError;
        // ShadowRoot throws HierarchyRequestError.
        if src_type == 9 {
            return Err(DomHostError::NotSupported(
                "adoptNode cannot adopt a Document".to_owned(),
            ));
        }
        if self.shadow_root_info(handle)?.is_some() {
            return Err(DomHostError::HierarchyRequest(
                "adoptNode cannot adopt a ShadowRoot".to_owned(),
            ));
        }
        if doc_index == src_index {
            if let Some(parent) = self.read_at(src_index, |document| document.parent(src_slot))? {
                self.with_at(src_index, |document| {
                    document.remove_child(parent, src_slot).map(|_| ())
                })?;
                if src_index == 0 {
                    self.style.mark_dirty();
                }
            }
            return Ok((handle, Vec::new()));
        }
        let dest_ref = self.document_at(doc_index)?;
        let src_ref = self.document_at(src_index)?;
        let (new_root, slot_pairs) = {
            let mut dest = dest_ref
                .try_borrow_mut()
                .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
            let src = src_ref
                .try_borrow()
                .map_err(|_| DomHostError::Host("source document is busy".to_owned()))?;
            src.clone_subtree_into_with_map(&mut dest, src_slot)
                .map_err(dom_host_error)?
        };
        if let Some(parent) = self.read_at(src_index, |document| document.parent(src_slot))? {
            self.with_at(src_index, |document| {
                document.remove_child(parent, src_slot).map(|_| ())
            })?;
            if src_index == 0 {
                self.style.mark_dirty();
            }
        }
        let new_handle = pack_in(doc_index, new_root);
        self.remap_adopted_ranges(src_index, doc_index, &slot_pairs)?;
        let pairs = slot_pairs
            .into_iter()
            .map(|(old_s, new_s)| (pack_in(src_index, old_s), pack_in(doc_index, new_s)))
            .collect();
        Ok((new_handle, pairs))
    }

    fn template_contents(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.template_contents(slot))
            .map(|contents| contents.map(|fragment| pack_in(index, fragment)))
    }

    fn content_document(&mut self, element: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(element);
        // Spec: WHATWG HTML §4.8.5 — the content document survives removal (it is
        // only replaced or discarded by a later navigation), so a detached frame
        // still reports it.
        let child_index = {
            let shared = self
                .shared
                .try_borrow()
                .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
            shared.nested.get(&(index, slot)).map(|(_, child)| *child)
        };
        let Some(child_index) = child_index else {
            return Ok(None);
        };
        let root = self.read_at(child_index, |document| Ok(document.root()))?;
        Ok(Some(pack_in(child_index, root)))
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
        self.read(|document| document.get_element_by_id(id))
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

    fn is_connected(&mut self, node: u64) -> Result<bool, DomHostError> {
        let (index, slot) = unpack(node);
        self.read_host_at(index, |document| {
            document.is_connected(slot).map_err(dom_host_error)
        })
    }

    fn shadow_including_elements(&mut self, scope: u64) -> Result<Vec<u64>, DomHostError> {
        let (index, scope) = unpack(scope);
        self.read_host_at(index, |document| {
            let mut ordered = Vec::new();
            let mut stack = vec![scope];
            while let Some(node) = stack.pop() {
                if document.node_type(node).map_err(dom_host_error)? == 1 {
                    ordered.push(pack_in(index, node));
                }
                let mut children = Vec::new();
                let mut child = document.first_child(node).map_err(dom_host_error)?;
                while let Some(current) = child {
                    children.push(current);
                    child = document.next_sibling(current).map_err(dom_host_error)?;
                }
                for child in children.into_iter().rev() {
                    stack.push(child);
                }
                if document.node_type(node).map_err(dom_host_error)? == 1
                    && let Some(shadow) = document
                        .shadow_root_for_rendering(node)
                        .map_err(dom_host_error)?
                {
                    stack.push(shadow);
                }
            }
            Ok(ordered)
        })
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
        let is_html = self.meta_at(index).map_or(true, |meta| meta.is_html);
        self.read_host_at(index, |document| {
            selectors::get_elements_by_tag_name(document, scope, name, is_html)
                .map_err(selector_host_error)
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

    fn get_elements_by_name(&mut self, scope: u64, name: &str) -> Result<Vec<u64>, DomHostError> {
        let (index, scope) = unpack(scope);
        self.read_host_at(index, |document| {
            selectors::get_elements_by_name(document, scope, name).map_err(selector_host_error)
        })
        .map(|found| found.into_iter().map(|slot| pack_in(index, slot)).collect())
    }

    fn set_attribute(&mut self, handle: u64, name: &str, value: &str) -> Result<(), DomHostError> {
        let (index, slot) = unpack(handle);
        let (value_changed, layout_changed) = self.with_at_no_layout(index, |document| {
            if document.node_type(slot) == Ok(PROCESSING_INSTRUCTION_NODE) {
                let same =
                    document.pi_attribute(slot, name).ok().flatten() == Some(value.to_owned());
                document.pi_set_attribute(slot, name, value)?;
                let connected = document.is_connected(slot)?;
                return Ok((!same && connected, index == 0 && !same && connected));
            }
            let same = document.attribute(slot, name).ok().flatten() == Some(value);
            document.set_attribute(slot, name, value)?;
            let connected = document.is_connected(slot)?;
            Ok((!same && connected, index == 0 && !same && connected))
        })?;
        if layout_changed {
            self.bump_primary_layout_epoch();
            self.style.mark_dirty();
        }
        self.note_mutated_stylesheet_link_attr(index, slot, name, value_changed)?;
        Ok(())
    }

    fn set_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        qualified_name: &str,
        value: &str,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(handle);
        let (value_changed, connected) = self.with_at_no_layout(index, |document| {
            let same = namespace.is_none()
                && document.attribute(slot, qualified_name).ok().flatten() == Some(value);
            document.set_attribute_ns(slot, namespace, qualified_name, value)?;
            let is_conn = document.is_connected(slot)?;
            Ok((!same && is_conn, index == 0 && is_conn))
        })?;
        if connected {
            self.bump_primary_layout_epoch();
            self.style.mark_dirty();
        }
        if namespace.is_none() {
            self.note_mutated_stylesheet_link_attr(index, slot, qualified_name, value_changed)?;
        }
        Ok(())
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

    fn create_attribute(
        &mut self,
        name: &str,
        value: &str,
    ) -> Result<AttributeValue, DomHostError> {
        self.read(|document| {
            document
                .create_attribute(name, value)
                .map(|attribute| AttributeValue {
                    name: attribute.name,
                    local_name: attribute.local_name,
                    prefix: attribute.prefix,
                    namespace: attribute.namespace,
                    value: attribute.value,
                })
        })
    }

    fn document_is_html(&mut self, document: u64) -> Result<bool, DomHostError> {
        let (index, _) = unpack(document);
        self.meta_at(index).map(|meta| meta.is_html)
    }

    fn document_in_quirks_mode(&mut self, document: u64) -> Result<bool, DomHostError> {
        let (index, _) = unpack(document);
        self.read_at(index, |doc| Ok(doc.in_quirks_mode()))
    }

    fn document_content_type(&mut self, document: u64) -> Result<String, DomHostError> {
        let (index, _) = unpack(document);
        self.meta_at(index).map(|meta| meta.content_type.clone())
    }

    fn document_cookie(&mut self, document: u64) -> Result<String, DomHostError> {
        let (index, _) = unpack(document);
        self.read_at(index, |doc| Ok(doc.cookie_string()))
    }

    fn document_set_cookie(&mut self, document: u64, cookie: &str) -> Result<(), DomHostError> {
        let (index, _) = unpack(document);
        self.with_at_no_layout(index, |doc| {
            doc.set_cookie(cookie);
            Ok(())
        })
    }

    fn create_document(
        &mut self,
        namespace: Option<&str>,
        qualified_name: &str,
        doctype: Option<u64>,
    ) -> Result<u64, DomHostError> {
        // Spec: WHATWG DOM §4.5.1 `createDocument`. Validation runs before any
        // mutation: an invalid qualified name throws before a document exists.
        // The doctype is read out of its current document and recreated in the
        // new one (adoption across `Document` arenas has no move primitive).
        let doctype_data = doctype
            .map(|handle| {
                let (index, slot) = unpack(handle);
                self.read_at(index, |document| {
                    Ok((
                        document.doctype_name(slot)?.to_owned(),
                        document.doctype_public_id(slot)?.to_owned(),
                        document.doctype_system_id(slot)?.to_owned(),
                    ))
                })
            })
            .transpose()?;
        let content_type = match namespace {
            Some(uri) if uri == HTML_NAMESPACE_URI => "application/xhtml+xml",
            Some(uri) if uri == SVG_NAMESPACE_URI => "image/svg+xml",
            _ => "application/xml",
        };
        let mut document = Document::new().map_err(dom_host_error)?;
        if let Some((name, public_id, system_id)) = doctype_data {
            let created = document
                .create_document_type(&name, &public_id, &system_id)
                .map_err(dom_host_error)?;
            let root = document.root();
            document
                .append_child(root, created)
                .map_err(dom_host_error)?;
        }
        if !qualified_name.is_empty() {
            let created = document
                .create_element_ns_uri(namespace, qualified_name)
                .map_err(dom_host_error)?;
            let root = document.root();
            document
                .append_child(root, created)
                .map_err(dom_host_error)?;
        }
        self.push(document, DocumentMeta::xml(content_type))
    }

    fn get_attribute(&mut self, handle: u64, name: &str) -> Result<Option<String>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| {
            // A processing instruction answers from its pseudo-attributes.
            if document.node_type(slot) == Ok(PROCESSING_INSTRUCTION_NODE) {
                return document.pi_attribute(slot, name);
            }
            document
                .attribute(slot, name)
                .map(|value| value.map(str::to_owned))
        })
    }

    fn cryptographic_nonce(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.cryptographic_nonce(slot))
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
        let (existed_connected, connected) = self.with_at_no_layout(index, |document| {
            let existed = namespace.is_none()
                && document
                    .attribute(slot, local_name)
                    .ok()
                    .flatten()
                    .is_some();
            document.remove_attribute_ns(slot, namespace, local_name)?;
            let is_conn = document.is_connected(slot)?;
            Ok((existed && is_conn, index == 0 && is_conn))
        })?;
        if connected {
            self.bump_primary_layout_epoch();
            self.style.mark_dirty();
        }
        if namespace.is_none() {
            self.note_mutated_stylesheet_link_attr(index, slot, local_name, existed_connected)?;
        }
        Ok(())
    }

    fn remove_attribute(&mut self, handle: u64, name: &str) -> Result<(), DomHostError> {
        let (index, slot) = unpack(handle);
        let (existed_connected, changed) = self.with_at_no_layout(index, |document| {
            if document.node_type(slot) == Ok(PROCESSING_INSTRUCTION_NODE) {
                let existed = document.pi_has_attribute(slot, name).unwrap_or(false);
                document.pi_remove_attribute(slot, name)?;
                let is_conn = document.is_connected(slot)?;
                return Ok((existed && is_conn, index == 0 && existed && is_conn));
            }
            let existed = document.attribute(slot, name).ok().flatten().is_some();
            document.remove_attribute(slot, name)?;
            let is_conn = document.is_connected(slot)?;
            Ok((existed && is_conn, index == 0 && existed && is_conn))
        })?;
        if changed {
            self.bump_primary_layout_epoch();
            self.style.mark_dirty();
        }
        self.note_mutated_stylesheet_link_attr(index, slot, name, existed_connected)?;
        Ok(())
    }

    fn attribute_names(&mut self, handle: u64) -> Result<Vec<String>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| {
            if document.node_type(slot) == Ok(PROCESSING_INSTRUCTION_NODE) {
                return document.pi_attribute_names(slot);
            }
            document.attribute_names(slot)
        })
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
        let links = self.with_at(index, |document| {
            document.set_inner_html(slot, html)?;
            stylesheet_link_candidates(document, slot)
        })?;
        // The fragment parser can insert elements and non-empty text, so this
        // always participates in structural matching.
        self.style.mark_dirty();
        self.clear_sheet_override(index, slot);
        self.note_inserted_stylesheet_links(index, &links)?;
        Ok(())
    }

    fn outer_html(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.outer_html(slot))
    }

    fn serialize_xml(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.serialize_xml(slot))
    }

    fn xslt_document_from_xml(&mut self, xml: &str) -> Result<Option<u64>, DomHostError> {
        let Ok(tree) = XmlParser::parse_document(xml) else {
            return Ok(None);
        };
        let mut document = Document::new().map_err(dom_host_error)?;
        let root = document.root();
        if import_xml_tree_children(&mut document, root, &tree, tree.document_node()).is_err() {
            return Ok(None);
        }
        let handle = self.push(document, DocumentMeta::xml("text/xml"))?;
        Ok(Some(handle))
    }

    fn xslt_fragment_from_xml(
        &mut self,
        document: u64,
        xml: &str,
    ) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(document);
        if self.read_at(index, |tree| tree.node_type(slot))? != 9 {
            return Err(DomHostError::TypeMismatch(
                "parameter 2 is not of type 'Document'".to_owned(),
            ));
        }
        let is_html = self.meta_at(index)?.is_html;
        let body = strip_xml_declaration(xml);
        let wrapped = format!("<ae-xslt-fragment>{body}</ae-xslt-fragment>");
        if let Ok(tree) = XmlParser::parse_document(&wrapped) {
            let fragment = self.with_at_no_layout(index, |target| {
                let fragment = target.create_document_fragment()?;
                let result_root = tree.root_element().ok_or(DomError::InvalidState)?;
                import_xml_tree_children(target, fragment, &tree, result_root)?;
                Ok(fragment)
            })?;
            return Ok(Some(pack_in(index, fragment)));
        }
        if is_html {
            let fragment = self.with_at_no_layout(index, |target| {
                target.create_contextual_fragment(None, true, xml)
            })?;
            return Ok(Some(pack_in(index, fragment)));
        }
        Ok(None)
    }

    fn text_content(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.text_content(slot))
    }

    fn set_text_content(&mut self, handle: u64, text: &str) -> Result<(), DomHostError> {
        let (index, slot) = unpack(handle);
        let parent = self.read_at(index, |document| document.parent(slot))?;
        // Classify before the mutation: replacing one non-empty text run with
        // another only dirties layout (Selectors 4 §13.1 `:empty`), so an
        // animation loop that rewrites one label does not restyle the document
        // on every frame.
        let (connected, style_changed) = self
            .read_at(index, |document| {
                let connected = index == 0 && document.is_connected(slot)?;
                let style = connected && text_replacement_invalidates_style(document, slot, text)?;
                Ok((connected, style))
            })
            .unwrap_or((index == 0, index == 0));
        self.with_at_no_layout(index, |document| document.set_text_content(slot, text))?;
        if connected {
            self.bump_primary_layout_epoch();
            if style_changed {
                self.style.mark_dirty();
            }
        }
        self.clear_sheet_override(index, slot);
        if let Some(parent_slot) = parent {
            self.clear_sheet_override(index, parent_slot);
        }
        Ok(())
    }

    fn split_text(&mut self, node: u64, offset: u32) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(node);
        let created = self.with_at(index, |document| document.split_text(slot, offset))?;
        Ok(pack_in(index, created))
    }

    /// `CharacterData` replace-data, WHATWG DOM §4.10.
    fn replace_data_range(
        &mut self,
        node: u64,
        offset: u32,
        count: u32,
        data: &str,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(node);
        self.with_at_no_layout(index, |document| {
            document.replace_data(slot, offset, count, data)
        })
    }

    /// `ParentNode.replaceChildren` core, WHATWG DOM §4.2.3 (`replace all`).
    fn replace_all(&mut self, parent: u64, node: Option<u64>) -> Result<(), DomHostError> {
        let (index, parent_slot) = unpack(parent);
        let node_slot = node.map(|node| unpack(node).1);
        let (scripts, links) = self.read_at(index, |document| {
            Ok(match node_slot {
                Some(node) => (
                    script_candidates(document, node)?,
                    stylesheet_link_candidates(document, node)?,
                ),
                None => (Vec::new(), Vec::new()),
            })
        })?;
        self.with_at_no_layout(index, |document| {
            document.replace_all(parent_slot, node_slot)
        })?;
        self.bump_primary_layout_epoch();
        self.style.mark_dirty();
        self.clear_sheet_override(index, parent_slot);
        self.note_inserted_scripts(index, &scripts)?;
        self.note_inserted_stylesheet_links(index, &links)?;
        Ok(())
    }

    /// `Text.wholeText`, WHATWG DOM §4.11.
    fn whole_text(&mut self, node: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(node);
        self.read_at(index, |document| document.whole_text(slot))
    }

    fn normalize(&mut self, node: u64) -> Result<(), DomHostError> {
        let (index, slot) = unpack(node);
        self.with_at(index, |document| document.normalize(slot))
    }

    fn remove_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
        let (index, parent_slot) = unpack(parent);
        let (child_document, child_slot) = unpack(child);
        if child_document != index {
            return Err(cross_document());
        }
        let (connected, style_changed) = self
            .read_at(index, |document| {
                let connected = index == 0 && document.is_connected(parent_slot)?;
                let style = connected
                    && node_insertion_invalidates_style(document, parent_slot, child_slot)?;
                Ok((connected, style))
            })
            .unwrap_or((index == 0, index == 0));
        self.with_at_no_layout(index, |document| {
            document.remove_child(parent_slot, child_slot).map(|_| ())
        })?;
        if connected {
            self.bump_primary_layout_epoch();
            if style_changed {
                self.style.mark_dirty();
            }
        }
        self.clear_sheet_override(index, parent_slot);
        self.clear_sheet_override(index, child_slot);
        Ok(())
    }

    fn node_type(&mut self, handle: u64) -> Result<u16, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.node_type(slot))
    }

    fn node_name(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.node_name(slot))
    }

    fn update_font_layout(&mut self) -> Result<(), DomHostError> {
        let (overrides, adopted) = self.cssom_state_for_doc(0)?;
        self.read_host_at(0, |document| {
            self.cached_layout(document, &overrides, &adopted)
                .map(|_| ())
        })?;
        self.style.clear_dirty();
        Ok(())
    }

    fn handle_of_document(&mut self) -> u64 {
        let root = self.shared.borrow().documents[0].borrow().root();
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

    fn focused_element(&mut self) -> Result<Option<u64>, DomHostError> {
        let Some(slot) = self.focused else {
            return Ok(None);
        };
        // Focus never survives the focused node leaving the tree (WHATWG HTML
        // §6.6.4, focus fixup), so a slot that no longer names a connected node
        // is a cleared focus rather than a stale `activeElement`.
        let connected = self.read(|document| {
            Ok(document.node_type(slot).is_ok() && document.is_connected(slot)?)
        })?;
        if connected {
            return Ok(Some(pack(slot)));
        }
        self.focused = None;
        Ok(None)
    }

    fn is_focusable(&mut self, handle: u64) -> Result<bool, DomHostError> {
        let index = unpack(handle).0;
        self.read_at(index, |document| is_focusable(document, slot_of(handle)))
    }

    fn set_focused_element(&mut self, handle: Option<u64>) -> Result<(), DomHostError> {
        let slot = handle.map(slot_of);
        if self.focused == slot {
            return Ok(());
        }
        self.focused = slot;
        self.with(|document| {
            document.set_focused_element(slot);
            Ok(())
        })?;
        // `:focus`, `:focus-visible`, and `:focus-within` are host state
        // (Selectors 4 §9.3), so a focus move is a style change.
        self.style.mark_dirty();
        Ok(())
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

    fn forms(&mut self) -> Result<Vec<u64>, DomHostError> {
        self.read(|document| {
            let mut nodes = Vec::new();
            collect_preorder(document, document.root(), &mut nodes)?;
            let mut forms = Vec::new();
            for node in nodes {
                if is_html_element(document, node, "form")? {
                    forms.push(node);
                }
            }
            Ok(forms)
        })
        .map(|found| found.into_iter().map(pack).collect())
    }

    fn form_controls(&mut self, form: u64) -> Result<Vec<u64>, DomHostError> {
        let index = unpack(form).0;
        self.with_at_no_layout(index, |document| {
            let form = slot_of(form);
            // A detached form still owns its descendants, so scan the tree root
            // that contains the form rather than the document.
            let mut root = form;
            while let Some(parent) = document.parent(root)? {
                root = parent;
            }
            let mut nodes = Vec::new();
            collect_preorder(document, root, &mut nodes)?;
            let mut controls = Vec::new();
            for node in nodes {
                if !is_listed_form_associated(document, node)? {
                    continue;
                }
                if document.form_owner(node)? == Some(form) {
                    controls.push(node);
                }
            }
            Ok(controls)
        })
        .map(|found| found.into_iter().map(pack).collect())
    }

    fn form_owner(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let index = unpack(handle).0;
        self.with_at_no_layout(index, |document| document.form_owner(slot_of(handle)))
            .map(|found| found.map(pack))
    }

    fn control_value(&mut self, handle: u64) -> Result<String, DomHostError> {
        let index = unpack(handle).0;
        self.with_at_no_layout(index, |document| document.control_value(slot_of(handle)))
    }

    fn set_control_value(&mut self, handle: u64, value: &str) -> Result<(), DomHostError> {
        let index = unpack(handle).0;
        self.with_at(index, |document| {
            document.set_control_value(slot_of(handle), value)
        })?;
        // `:placeholder-shown` and the widget presentation read control state.
        self.style.mark_dirty();
        Ok(())
    }

    fn control_checked(&mut self, handle: u64) -> Result<bool, DomHostError> {
        let index = unpack(handle).0;
        // `checked` exists only on checkable inputs; a text input reports false
        // rather than a host type error (WHATWG HTML §4.10.5.1.1).
        self.with_at_no_layout(index, |document| {
            match document.is_checked(slot_of(handle)) {
                Ok(checked) => Ok(checked),
                Err(DomError::TypeMismatch) => Ok(false),
                Err(error) => Err(error),
            }
        })
    }

    fn set_control_checked(&mut self, handle: u64, checked: bool) -> Result<(), DomHostError> {
        let index = unpack(handle).0;
        self.with_at(index, |document| {
            match document.set_checked(slot_of(handle), checked) {
                Ok(()) | Err(DomError::TypeMismatch) => Ok(()),
                Err(error) => Err(error),
            }
        })?;
        self.style.mark_dirty();
        Ok(())
    }

    fn control_disabled(&mut self, handle: u64) -> Result<bool, DomHostError> {
        let index = unpack(handle).0;
        self.read_at(index, |document| {
            document
                .attribute(slot_of(handle), "disabled")
                .map(|v| v.is_some())
        })
    }

    fn set_control_disabled(&mut self, handle: u64, disabled: bool) -> Result<(), DomHostError> {
        let index = unpack(handle).0;
        self.with_at(index, |document| {
            let node = slot_of(handle);
            if disabled {
                document.set_attribute(node, "disabled", "")?;
            } else {
                document.remove_attribute(node, "disabled")?;
            }
            // Keep the host's stored disabled flag in step with the attribute
            // so the entry list and reset behavior see the same state.
            let local_name = document.element_local_name(node)?.to_owned();
            if matches!(
                local_name.as_str(),
                "input" | "textarea" | "button" | "select"
            ) {
                document.set_disabled(node, disabled)?;
            }
            Ok(())
        })?;
        // The `disabled` attribute (and the stored disabled flag) drive
        // `:disabled`/`:enabled` and the UA widget presentation.
        self.style.mark_dirty();
        Ok(())
    }

    fn submit_form(
        &mut self,
        form: u64,
        submitter: Option<u64>,
    ) -> Result<Vec<(String, String)>, DomHostError> {
        let index = unpack(form).0;
        self.with_at_no_layout(index, |document| {
            document.submit_form(slot_of(form), submitter.map(slot_of))
        })
        .map(|entries| {
            entries
                .into_iter()
                .map(|entry| (entry.name, entry.value))
                .collect()
        })
    }

    fn reset_form(&mut self, form: u64) -> Result<(), DomHostError> {
        let index = unpack(form).0;
        self.with_at(index, |document| document.reset_form(slot_of(form)))?;
        // Reset restores control values and checkedness.
        self.style.mark_dirty();
        Ok(())
    }

    fn check_validity(&mut self, node: u64) -> Result<bool, DomHostError> {
        let index = unpack(node).0;
        self.with_at_no_layout(index, |document| {
            match document.check_validity(slot_of(node)) {
                Ok(valid) => Ok(valid),
                // HTMLObjectElement is barred from constraint validation.
                Err(ae_dom::DomError::TypeMismatch) => Ok(true),
                Err(error) => Err(error),
            }
        })
    }

    fn report_validity(&mut self, node: u64) -> Result<bool, DomHostError> {
        let index = unpack(node).0;
        self.with_at_no_layout(index, |document| {
            match document.report_validity(slot_of(node)) {
                Ok(report) => Ok(report.valid),
                Err(ae_dom::DomError::TypeMismatch) => Ok(true),
                Err(error) => Err(error),
            }
        })
    }

    fn control_will_validate(&mut self, node: u64) -> Result<bool, DomHostError> {
        let index = unpack(node).0;
        self.with_at_no_layout(index, |document| document.will_validate(slot_of(node)))
    }

    fn control_validity(&mut self, node: u64) -> Result<ae_js_vm::ControlValidity, DomHostError> {
        let index = unpack(node).0;
        self.with_at_no_layout(index, |document| {
            let flags = match document.validity(slot_of(node)) {
                Ok(flags) => flags,
                // Barred elements (output, fieldset, object) have no flags.
                Err(ae_dom::DomError::TypeMismatch) => {
                    return Ok(ae_js_vm::ControlValidity::default());
                }
                Err(error) => return Err(error),
            };
            Ok(ae_js_vm::ControlValidity {
                value_missing: flags.value_missing(),
                type_mismatch: flags.type_mismatch(),
                pattern_mismatch: flags.pattern_mismatch(),
                too_long: flags.too_long(),
                too_short: flags.too_short(),
                range_underflow: flags.range_underflow(),
                range_overflow: flags.range_overflow(),
                step_mismatch: flags.step_mismatch(),
                bad_input: flags.bad_input(),
                custom_error: flags.custom_error(),
            })
        })
    }

    fn control_validation_message(&mut self, node: u64) -> Result<String, DomHostError> {
        let index = unpack(node).0;
        self.with_at_no_layout(index, |document| {
            match document.validation_message(slot_of(node)) {
                Ok(message) => Ok(message),
                Err(ae_dom::DomError::TypeMismatch | ae_dom::DomError::InvalidNode) => {
                    Ok(String::new())
                }
                Err(error) => Err(error),
            }
        })
    }

    fn set_control_validity(&mut self, node: u64, error: &str) -> Result<(), DomHostError> {
        let index = unpack(node).0;
        self.with_at_no_layout(index, |document| {
            match document.set_custom_validity(slot_of(node), error) {
                // Barred validation elements keep no custom error entry in
                // this tier; setting one is a successful no-op like the DOM
                // host's other unsupported-element guards.
                Ok(()) | Err(ae_dom::DomError::TypeMismatch | ae_dom::DomError::InvalidNode) => {
                    Ok(())
                }
                Err(error) => Err(error),
            }
        })
    }

    fn selected_options(&mut self, select: u64) -> Result<Vec<u64>, DomHostError> {
        let (index, slot) = unpack(select);
        self.with_at_no_layout(index, |document| document.selected_options(slot))
            .map(|found| found.into_iter().map(|slot| pack_in(index, slot)).collect())
    }

    fn table_caption(&mut self, table: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at_no_layout(index, |document| document.table_caption(slot))
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }

    fn set_table_caption(&mut self, table: u64, caption: Option<u64>) -> Result<(), DomHostError> {
        let (index, slot) = unpack(table);
        let caption_slot = match caption {
            Some(handle) => {
                let (caption_doc, caption_slot) = unpack(handle);
                if caption_doc != index {
                    return Err(DomHostError::WrongDocument(
                        "the caption belongs to another document".to_owned(),
                    ));
                }
                Some(caption_slot)
            }
            None => None,
        };
        self.with_at(index, |document| {
            document.set_table_caption(slot, caption_slot)
        })
    }

    fn create_table_caption(&mut self, table: u64) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at(index, |document| document.create_table_caption(slot))
            .map(|slot| pack_in(index, slot))
    }

    fn delete_table_caption(&mut self, table: u64) -> Result<(), DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at(index, |document| document.delete_table_caption(slot))
    }

    fn table_head(&mut self, table: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at_no_layout(index, |document| document.table_head(slot))
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }

    fn set_table_head(&mut self, table: u64, head: Option<u64>) -> Result<(), DomHostError> {
        let (index, slot) = unpack(table);
        let head = match head {
            Some(handle) => {
                let (head_doc, head_slot) = unpack(handle);
                if head_doc != index {
                    return Err(DomHostError::WrongDocument(
                        "the thead belongs to another document".to_owned(),
                    ));
                }
                Some(head_slot)
            }
            None => None,
        };
        self.with_at(index, |document| document.set_table_head(slot, head))
    }

    fn create_table_head(&mut self, table: u64) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at(index, |document| document.create_table_head(slot))
            .map(|slot| pack_in(index, slot))
    }

    fn delete_table_head(&mut self, table: u64) -> Result<(), DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at(index, |document| document.delete_table_head(slot))
    }

    fn table_foot(&mut self, table: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at_no_layout(index, |document| document.table_foot(slot))
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }

    fn set_table_foot(&mut self, table: u64, foot: Option<u64>) -> Result<(), DomHostError> {
        let (index, slot) = unpack(table);
        let foot = match foot {
            Some(handle) => {
                let (foot_doc, foot_slot) = unpack(handle);
                if foot_doc != index {
                    return Err(DomHostError::WrongDocument(
                        "the tfoot belongs to another document".to_owned(),
                    ));
                }
                Some(foot_slot)
            }
            None => None,
        };
        self.with_at(index, |document| document.set_table_foot(slot, foot))
    }

    fn create_table_foot(&mut self, table: u64) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at(index, |document| document.create_table_foot(slot))
            .map(|slot| pack_in(index, slot))
    }

    fn delete_table_foot(&mut self, table: u64) -> Result<(), DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at(index, |document| document.delete_table_foot(slot))
    }

    fn create_table_body(&mut self, table: u64) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at(index, |document| document.create_table_body(slot))
            .map(|slot| pack_in(index, slot))
    }

    fn table_bodies(&mut self, table: u64) -> Result<Vec<u64>, DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at_no_layout(index, |document| document.table_bodies(slot))
            .map(|found| found.into_iter().map(|slot| pack_in(index, slot)).collect())
    }

    fn table_rows(&mut self, table: u64) -> Result<Vec<u64>, DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at_no_layout(index, |document| document.table_rows(slot))
            .map(|found| found.into_iter().map(|slot| pack_in(index, slot)).collect())
    }

    fn table_section_rows(&mut self, section: u64) -> Result<Vec<u64>, DomHostError> {
        let (index, slot) = unpack(section);
        self.with_at_no_layout(index, |document| document.table_section_rows(slot))
            .map(|found| found.into_iter().map(|slot| pack_in(index, slot)).collect())
    }

    fn table_row_cells(&mut self, row: u64) -> Result<Vec<u64>, DomHostError> {
        let (index, slot) = unpack(row);
        self.with_at_no_layout(index, |document| document.table_row_cells(slot))
            .map(|found| found.into_iter().map(|slot| pack_in(index, slot)).collect())
    }

    fn table_insert_row(&mut self, table: u64, row_index: i32) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at(index, |document| document.table_insert_row(slot, row_index))
            .map(|slot| pack_in(index, slot))
    }

    fn table_delete_row(&mut self, table: u64, row_index: i32) -> Result<(), DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at(index, |document| document.table_delete_row(slot, row_index))
    }

    fn table_section_insert_row(
        &mut self,
        section: u64,
        row_index: i32,
    ) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(section);
        self.with_at(index, |document| {
            document.table_section_insert_row(slot, row_index)
        })
        .map(|slot| pack_in(index, slot))
    }

    fn table_section_delete_row(
        &mut self,
        section: u64,
        row_index: i32,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(section);
        self.with_at(index, |document| {
            document.table_section_delete_row(slot, row_index)
        })
    }

    fn table_row_insert_cell(&mut self, row: u64, cell_index: i32) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(row);
        self.with_at(index, |document| {
            document.table_row_insert_cell(slot, cell_index)
        })
        .map(|slot| pack_in(index, slot))
    }

    fn table_row_delete_cell(&mut self, row: u64, cell_index: i32) -> Result<(), DomHostError> {
        let (index, slot) = unpack(row);
        self.with_at(index, |document| {
            document.table_row_delete_cell(slot, cell_index)
        })
    }

    fn table_row_index(&mut self, row: u64) -> Result<i32, DomHostError> {
        let (index, slot) = unpack(row);
        self.with_at_no_layout(index, |document| document.table_row_index(slot))
    }

    fn table_row_section_index(&mut self, row: u64) -> Result<i32, DomHostError> {
        let (index, slot) = unpack(row);
        self.with_at_no_layout(index, |document| document.table_row_section_index(slot))
    }

    fn table_cell_index(&mut self, cell: u64) -> Result<i32, DomHostError> {
        let (index, slot) = unpack(cell);
        self.with_at_no_layout(index, |document| document.table_cell_index(slot))
    }

    fn dialog_show(&mut self, dialog: u64) -> Result<(), DomHostError> {
        let (index, slot) = unpack(dialog);
        self.with_at(index, |document| document.show_dialog(slot))
    }

    fn dialog_show_modal(&mut self, dialog: u64) -> Result<(), DomHostError> {
        let (index, slot) = unpack(dialog);
        self.with_at(index, |document| document.show_modal_dialog(slot))
    }

    fn dialog_close(
        &mut self,
        dialog: u64,
        return_value: Option<&str>,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(dialog);
        self.with_at(index, |document| document.close_dialog(slot, return_value))
    }

    fn dialog_request_close(
        &mut self,
        dialog: u64,
        return_value: Option<&str>,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(dialog);
        self.with_at(index, |document| {
            document.request_close_dialog(slot, return_value)
        })
    }

    fn dialog_return_value(&mut self, dialog: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(dialog);
        self.with_at_no_layout(index, |document| document.dialog_return_value(slot))
    }

    fn set_dialog_return_value(&mut self, dialog: u64, value: &str) -> Result<(), DomHostError> {
        let (index, slot) = unpack(dialog);
        self.with_at_no_layout(index, |document| {
            document.set_dialog_return_value(slot, value)
        })
    }

    fn dialog_closed_by(&mut self, dialog: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(dialog);
        self.with_at_no_layout(index, |document| {
            document
                .dialog_closed_by(slot)
                .map(|closed_by| match closed_by {
                    ae_dom::ClosedBy::Any => "any",
                    ae_dom::ClosedBy::CloseRequest => "closerequest",
                    ae_dom::ClosedBy::None => "none",
                })
        })
        .map(str::to_owned)
    }

    fn set_dialog_closed_by(&mut self, dialog: u64, value: &str) -> Result<(), DomHostError> {
        let (index, slot) = unpack(dialog);
        self.with_at(index, |document| {
            document.set_attribute(slot, "closedby", value)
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

    // `Range` (WHATWG DOM §5.6). The live-range registry and every algorithm
    // stay in `ae-dom`; this host only packs the opaque handle and forwards the
    // boundary points. `i8` comparison results collapse `Ordering` to the
    // spec's -1/0/1.

    fn create_range(&mut self, document: u64) -> Result<u64, DomHostError> {
        let index = unpack(document).0;
        let root = slot_of(document);
        let live_id = self.with_at_no_layout(index, |tree| tree.create_range(root, 0, root, 0))?;
        Ok(self.register_range(index, live_id))
    }

    fn range_release(&mut self, range: u64) -> Result<(), DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        self.with_at_no_layout(doc_index, |tree| tree.release_range(live_id))?;
        self.ranges.remove(&range);
        Ok(())
    }

    fn range_start_container(&mut self, range: u64) -> Result<u64, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (start_doc, _) = self.lookup_range_documents(range)?;
        self.read_at(doc_index, |tree| {
            tree.range(live_id)
                .map(|value| pack_in(start_doc, value.start().node))
        })
    }

    fn range_start_offset(&mut self, range: u64) -> Result<u32, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        self.read_at(doc_index, |tree| {
            tree.range(live_id).map(|value| value.start().offset)
        })
    }

    fn range_end_container(&mut self, range: u64) -> Result<u64, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (_, end_doc) = self.lookup_range_documents(range)?;
        self.read_at(doc_index, |tree| {
            tree.range(live_id)
                .map(|value| pack_in(end_doc, value.end().node))
        })
    }

    fn range_end_offset(&mut self, range: u64) -> Result<u32, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        self.read_at(doc_index, |tree| {
            tree.range(live_id).map(|value| value.end().offset)
        })
    }

    fn range_collapsed(&mut self, range: u64) -> Result<bool, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        self.read_at(doc_index, |tree| {
            tree.range(live_id).map(Range::is_collapsed)
        })
    }

    fn range_common_ancestor(&mut self, range: u64) -> Result<u64, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        self.read_at(doc_index, |tree| tree.range_common_ancestor(live_id))
            .map(|slot| pack_in(doc_index, slot))
    }

    fn range_set_start(&mut self, range: u64, node: u64, offset: u32) -> Result<(), DomHostError> {
        self.range_set_endpoint(range, node, offset, true)
    }

    fn range_set_end(&mut self, range: u64, node: u64, offset: u32) -> Result<(), DomHostError> {
        self.range_set_endpoint(range, node, offset, false)
    }

    fn range_set_start_before(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with_range_on_node(range, node, |tree, live_id, slot| {
            tree.range_set_start_before(live_id, slot)
        })
    }

    fn range_set_start_after(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with_range_on_node(range, node, |tree, live_id, slot| {
            tree.range_set_start_after(live_id, slot)
        })
    }

    fn range_set_end_before(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with_range_on_node(range, node, |tree, live_id, slot| {
            tree.range_set_end_before(live_id, slot)
        })
    }

    fn range_set_end_after(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with_range_on_node(range, node, |tree, live_id, slot| {
            tree.range_set_end_after(live_id, slot)
        })
    }

    fn range_collapse(&mut self, range: u64, to_start: bool) -> Result<(), DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let to = if to_start {
            CollapseTo::Start
        } else {
            CollapseTo::End
        };
        self.with_at_no_layout(doc_index, |tree| tree.range_collapse(live_id, to))
    }

    fn range_select_node(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with_range_on_node(range, node, |tree, live_id, slot| {
            tree.range_select_node(live_id, slot)
        })
    }

    fn range_select_node_contents(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with_range_on_node(range, node, |tree, live_id, slot| {
            tree.range_select_node_contents(live_id, slot)
        })
    }

    fn range_compare_point(
        &mut self,
        range: u64,
        node: u64,
        offset: u32,
    ) -> Result<i8, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (node_doc, slot) = unpack(node);
        if doc_index != node_doc {
            return Err(dom_host_error(DomError::WrongDocument));
        }
        self.read_at(doc_index, |tree| {
            tree.range_compare_point(live_id, slot, offset)
        })
        .map(ordering_code)
    }

    fn range_compare_boundary_points(
        &mut self,
        range: u64,
        how: u16,
        source: u64,
    ) -> Result<i8, DomHostError> {
        let how = CompareHow::try_from(how).map_err(dom_host_error)?;
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (source_doc, source_id) = self.lookup_range(source)?;
        if doc_index != source_doc {
            return Err(dom_host_error(DomError::WrongDocument));
        }
        self.read_at(doc_index, |tree| {
            let source = tree.range(source_id)?;
            tree.range_compare_boundary_points(live_id, how, &source)
        })
        .map(ordering_code)
    }

    fn range_clone_contents(&mut self, range: u64) -> Result<u64, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        self.with_at_no_layout(doc_index, |tree| tree.range_clone_contents(live_id))
            .map(|slot| pack_in(doc_index, slot))
    }

    fn range_delete_contents(&mut self, range: u64) -> Result<(), DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        self.with_at(doc_index, |tree| tree.range_delete_contents(live_id))?;
        if doc_index == 0 {
            self.style.mark_dirty();
        }
        Ok(())
    }

    fn range_extract_contents(&mut self, range: u64) -> Result<u64, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let extracted = self.with_at(doc_index, |tree| tree.range_extract_contents(live_id))?;
        if doc_index == 0 {
            self.style.mark_dirty();
        }
        Ok(pack_in(doc_index, extracted))
    }

    fn range_create_contextual_fragment(
        &mut self,
        range: u64,
        html: &str,
    ) -> Result<u64, DomHostError> {
        if range == 0 {
            let is_html = self.meta_at(0).map_or(true, |meta| meta.is_html);
            let fragment = self.with_at_no_layout(0, |tree| {
                tree.create_contextual_fragment(None, is_html, html)
            })?;
            return Ok(pack_in(0, fragment));
        }
        let (doc_index, live_id) = self.lookup_range(range)?;
        let is_html = self.meta_at(doc_index).map_or(true, |meta| meta.is_html);
        let fragment = self.with_at_no_layout(doc_index, |tree| {
            tree.range_create_contextual_fragment(live_id, is_html, html)
        })?;
        Ok(pack_in(doc_index, fragment))
    }

    fn range_insert_node(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (node_doc, slot) = unpack(node);
        if doc_index != node_doc {
            return Err(dom_host_error(DomError::WrongDocument));
        }
        self.with_at(doc_index, |tree| tree.range_insert_node(live_id, slot))?;
        if doc_index == 0 {
            self.style.mark_dirty();
        }
        Ok(())
    }

    fn range_surround_contents(&mut self, range: u64, new_parent: u64) -> Result<(), DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (node_doc, slot) = unpack(new_parent);
        if doc_index != node_doc {
            return Err(dom_host_error(DomError::WrongDocument));
        }
        self.with_at(doc_index, |tree| {
            tree.range_surround_contents(live_id, slot)
        })?;
        if doc_index == 0 {
            self.style.mark_dirty();
        }
        Ok(())
    }

    fn range_to_string(&mut self, range: u64) -> Result<String, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        self.read_at(doc_index, |tree| tree.range_to_string(live_id))
    }

    fn range_is_point_in_range(
        &mut self,
        range: u64,
        node: u64,
        offset: u32,
    ) -> Result<bool, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (node_doc, slot) = unpack(node);
        if doc_index != node_doc {
            return Ok(false);
        }
        self.read_at(doc_index, |tree| {
            tree.range_is_point_in_range(live_id, slot, offset)
        })
    }

    fn range_intersects_node(&mut self, range: u64, node: u64) -> Result<bool, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (node_doc, slot) = unpack(node);
        if doc_index != node_doc {
            return Ok(false);
        }
        self.read_at(doc_index, |tree| tree.range_intersects_node(live_id, slot))
    }

    fn range_clone(&mut self, range: u64) -> Result<u64, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (start_doc, end_doc) = self.lookup_range_documents(range)?;
        let cloned = self.with_at_no_layout(doc_index, |tree| tree.range_clone(live_id))?;
        let handle = self.register_range(doc_index, cloned);
        // The copy inherited the source's endpoints, so it inherits the
        // documents that validate them.
        if let Some(entry) = self.ranges.get_mut(&handle) {
            entry.2 = start_doc;
            entry.3 = end_doc;
        }
        Ok(handle)
    }

    fn range_detach(&mut self, range: u64) -> Result<(), DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        self.read_at(doc_index, |tree| tree.range_detach(live_id))
    }
    fn attach_shadow(
        &mut self,
        host: u64,
        mode: &str,
        delegates_focus: bool,
        slot_assignment: &str,
        serializable: bool,
        clonable: bool,
    ) -> Result<u64, DomHostError> {
        let index = unpack(host).0;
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
            clonable,
            serializable,
        };
        let root = self.with_at(index, |document| {
            document.attach_shadow(slot_of(host), options)
        })?;
        // A new tree scope changes inheritance and `:host`/`::slotted` matching.
        self.style.mark_dirty();
        Ok(pack_in(index, root))
    }

    fn shadow_root(&mut self, host: u64) -> Result<Option<u64>, DomHostError> {
        let index = unpack(host).0;
        self.read_at(index, |document| document.shadow_root(slot_of(host)))
            .map(|found| found.map(|node| pack_in(index, node)))
    }

    fn shadow_root_info(&mut self, root: u64) -> Result<Option<ShadowRootInfo>, DomHostError> {
        let (index, slot) = unpack(root);
        self.read_at(index, |document| {
            let Some(host) = document.shadow_host(slot)? else {
                return Ok(None);
            };
            let options = document.shadow_options(slot)?;
            Ok(Some(ShadowRootInfo {
                host: pack_in(index, host),
                mode: shadow_mode_name(options.mode).to_owned(),
                slot_assignment: slot_assignment_name(options.slot_assignment).to_owned(),
                delegates_focus: options.delegates_focus,
                serializable: options.serializable,
                clonable: options.clonable,
            }))
        })
    }

    fn style_sheet_owners(&mut self, root: u64) -> Result<Vec<u64>, DomHostError> {
        let (index, slot) = unpack(root);
        self.read_at(index, |document| stylesheets::sheet_owners(document, slot))
            .map(|owners| {
                owners
                    .into_iter()
                    .map(|node| pack_in(index, node))
                    .collect()
            })
    }

    fn style_sheet_disabled(&mut self, owner: u64) -> Result<Option<bool>, DomHostError> {
        let (index, node) = unpack(owner);
        self.read_at(index, |document| {
            if !document.is_connected(node)? || !stylesheets::is_sheet_owner(document, node)? {
                return Ok(None);
            }
            document.style_sheet_disabled(node).map(Some)
        })
    }

    fn set_style_sheet_disabled(&mut self, owner: u64, disabled: bool) -> Result<(), DomHostError> {
        let (index, node) = unpack(owner);
        self.with_at(index, |document| {
            document.set_style_sheet_disabled(node, disabled)
        })?;
        self.style.mark_dirty();
        Ok(())
    }

    fn shadow_inner_html(&mut self, root: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(root);
        self.read_at(index, |document| {
            document.shadow_options(slot)?;
            document.outer_html(slot)
        })
    }

    fn set_shadow_inner_html(&mut self, root: u64, html: &str) -> Result<(), DomHostError> {
        let index = unpack(root).0;
        let Some(host) = self.shadow_root_info(root)?.map(|info| info.host) else {
            return Err(DomHostError::NotSupported(
                "the node is not a shadow root".to_owned(),
            ));
        };
        let links = self.with_at(index, |document| {
            let root = slot_of(root);
            // Spec: WHATWG HTML §13.2.6, fragment parsing. The shadow root is
            // not an element, so parse into a context element named after the
            // host and move the parsed children into the root.
            let context_name = document.element_local_name(slot_of(host))?.to_owned();
            let context = document.create_element(&context_name)?;
            document.set_inner_html(context, html)?;
            while let Some(child) = document.first_child(root)? {
                document.remove_child(root, child)?;
            }
            while let Some(child) = document.first_child(context)? {
                document.append_child(root, child)?;
            }
            stylesheet_link_candidates(document, root)
        })?;
        self.style.mark_dirty();
        self.note_inserted_stylesheet_links(index, &links)?;
        Ok(())
    }

    fn selection_anchor(&mut self) -> Result<Option<SelectionPoint>, DomHostError> {
        let backwards = self.selection_backwards;
        let Some((index, id, _)) = self.selection_live else {
            return Ok(None);
        };
        self.read_at(index, |document| {
            let range = document.range(id)?;
            let point = if backwards {
                range.end()
            } else {
                range.start()
            };
            Ok(Some(SelectionPoint {
                node: pack_in(index, point.node),
                offset: point.offset,
            }))
        })
    }

    fn selection_focus(&mut self) -> Result<Option<SelectionPoint>, DomHostError> {
        let backwards = self.selection_backwards;
        let Some((index, id, _)) = self.selection_live else {
            return Ok(None);
        };
        self.read_at(index, |document| {
            let range = document.range(id)?;
            let point = if backwards {
                range.start()
            } else {
                range.end()
            };
            Ok(Some(SelectionPoint {
                node: pack_in(index, point.node),
                offset: point.offset,
            }))
        })
    }

    fn selection_range(
        &mut self,
    ) -> Result<Option<(SelectionPoint, SelectionPoint)>, DomHostError> {
        let Some((index, id, _)) = self.selection_live else {
            return Ok(None);
        };
        self.read_at(index, |document| {
            let range = document.range(id)?;
            Ok(Some((
                SelectionPoint {
                    node: pack_in(index, range.start().node),
                    offset: range.start().offset,
                },
                SelectionPoint {
                    node: pack_in(index, range.end().node),
                    offset: range.end().offset,
                },
            )))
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
        let (anchor_doc, anchor_node) = unpack(anchor.node);
        let (focus_doc, focus_node) = unpack(focus.node);
        // Each point is validated in the document that owns it: a selection may
        // span trees (`Selection.addRange` of another document's range).
        let anchor_point = self.read_at(anchor_doc, |document| {
            document.validate_boundary_point(anchor_node, anchor.offset)
        })?;
        let focus_point = self.read_at(focus_doc, |document| {
            document.validate_boundary_point(focus_node, focus.offset)
        })?;
        // Selection API §Definition: the anchor is the range's end when the focus
        // precedes it. Points in different documents have no relative position, so
        // document order decides; a collapsed selection reports forward.
        let focus_precedes = if anchor_doc == focus_doc {
            self.read_at(anchor_doc, |document| {
                document.compare_boundary_points(focus_point, anchor_point)
            })? == ae_dom::PointOrder::Before
        } else {
            focus_doc < anchor_doc
        };
        // The selection is stored as a live range in the document holding its
        // points, so mutation bookkeeping updates it and `getRangeAt()` can hand
        // back a live view (`Selection` is a live range in the spec).
        let owner = if anchor_doc == focus_doc {
            anchor_doc
        } else {
            0
        };
        let (start, end) = if focus_precedes {
            (focus_point, anchor_point)
        } else {
            (anchor_point, focus_point)
        };
        self.release_selection()?;
        let id = self.with_at_no_layout(owner, |document| {
            document.create_range(start.node, start.offset, end.node, end.offset)
        })?;
        let handle = self.register_range(owner, id);
        if let Some(entry) = self.ranges.get_mut(&handle) {
            entry.2 = if start.node == anchor_node {
                owner
            } else {
                anchor_doc
            };
            entry.3 = if end.node == anchor_node {
                owner
            } else {
                focus_doc
            };
        }
        self.selection_live = Some((owner, id, handle));
        self.selection_backwards = focus_precedes;
        // Keep the legacy `Document::selection()` value (read by the shell and
        // host tests) synchronized with the live range when both points are in
        // the primary document.
        if anchor_doc == focus_doc && owner == 0 {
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

    /// The opaque handle of the selection's live range, for `getRangeAt`.
    fn selection_range_handle(&mut self) -> Result<Option<u64>, DomHostError> {
        Ok(self.selection_live.map(|(_, _, handle)| handle))
    }

    /// Releases the selection's association with its live range, if any.
    ///
    /// The range itself stays registered: Selection API §5 only
    /// disassociates the selection, so a `Range` object returned by
    /// `getRangeAt()` (or passed to `addRange()`) remains valid after
    /// `removeAllRanges()` and a selection change.
    fn release_selection(&mut self) -> Result<(), DomHostError> {
        if let Some((index, _, _)) = self.selection_live.take() {
            self.with_at_no_layout(index, |document| {
                document.clear_selection();
                Ok(())
            })?;
            if index != 0 {
                self.with_at_no_layout(0, |document| {
                    document.clear_selection();
                    Ok(())
                })?;
            }
        }
        Ok(())
    }

    fn clear_selection(&mut self) -> Result<(), DomHostError> {
        self.release_selection()?;
        self.selection_backwards = false;
        Ok(())
    }

    fn collapse_selection(&mut self, to_start: bool) -> Result<(), DomHostError> {
        let to = if to_start {
            CollapseTo::Start
        } else {
            CollapseTo::End
        };
        let Some((index, id, _)) = self.selection_live else {
            return Err(dom_host_error(DomError::NotFound));
        };
        self.with_at_no_layout(index, |document| document.range_collapse(id, to))?;
        self.selection_backwards = false;
        self.mirror_primary_selection_from_live()?;
        Ok(())
    }

    fn select_all_children(&mut self, node: u64) -> Result<(), DomHostError> {
        let (index, _) = unpack(node);
        let slot = slot_of(node);
        let id = match self.selection_live {
            Some((owner, id, _)) if owner == index => id,
            _ => {
                self.release_selection()?;
                let id = self.with_at_no_layout(index, |document| {
                    let root = document.root();
                    document.create_range(root, 0, root, 0)
                })?;
                let handle = self.register_range(index, id);
                self.selection_live = Some((index, id, handle));
                id
            }
        };
        self.with_at_no_layout(index, |document| {
            document.range_select_node_contents(id, slot)
        })?;
        self.selection_backwards = false;
        self.mirror_primary_selection_from_live()?;
        Ok(())
    }

    fn delete_selection_contents(&mut self) -> Result<(), DomHostError> {
        let Some((index, id, _)) = self.selection_live else {
            return Ok(());
        };
        self.with_at_no_layout(index, |document| document.range_delete_contents(id))?;
        self.mirror_primary_selection_from_live()?;
        if index == 0 {
            self.style.mark_dirty();
        }
        Ok(())
    }

    fn selection_string(&mut self) -> Result<String, DomHostError> {
        let Some((index, id, _)) = self.selection_live else {
            return Ok(String::new());
        };
        self.read_at(index, |document| {
            let range = document.range(id)?;
            range.extract(document)
        })
    }

    fn canvas_fill_rect(
        &mut self,
        element: u64,
        fill: ae_js_vm::CanvasFill,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(element);
        let color_space = if fill.display_p3 {
            ae_dom::CanvasColorSpace::DisplayP3
        } else {
            ae_dom::CanvasColorSpace::Srgb
        };
        self.with_canvas_at(index, |document| {
            document.fill_canvas_rect(
                slot,
                ae_dom::CanvasFill {
                    bitmap_width: fill.bitmap_width,
                    bitmap_height: fill.bitmap_height,
                    color_space,
                    x: fill.x,
                    y: fill.y,
                    width: fill.width,
                    height: fill.height,
                    color: fill.color,
                },
            )
        })
    }

    fn canvas_clear(&mut self, element: u64) -> Result<(), DomHostError> {
        let (index, slot) = unpack(element);
        self.with_canvas_at(index, |document| document.clear_canvas(slot))
    }

    fn canvas_read_pixels(
        &mut self,
        element: u64,
        bitmap_width: u32,
        bitmap_height: u32,
        sx: i64,
        sy: i64,
        sw: u32,
        sh: u32,
    ) -> Result<(Option<bool>, Vec<u8>), DomHostError> {
        let (index, slot) = unpack(element);
        self.read_at(index, |document| {
            let (space, rgba) =
                document.read_canvas_pixels(slot, bitmap_width, bitmap_height, sx, sy, sw, sh)?;
            let is_p3 = space.map(|s| s == ae_dom::CanvasColorSpace::DisplayP3);
            Ok((is_p3, rgba))
        })
    }

    fn canvas_put_pixels(
        &mut self,
        element: u64,
        put: ae_js_vm::CanvasPut<'_>,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(element);
        let color_space = if put.display_p3 {
            ae_dom::CanvasColorSpace::DisplayP3
        } else {
            ae_dom::CanvasColorSpace::Srgb
        };
        self.with_canvas_at(index, |document| {
            document.put_canvas_pixels(
                slot,
                ae_dom::CanvasPutPixels {
                    bitmap_width: put.bitmap_width,
                    bitmap_height: put.bitmap_height,
                    color_space,
                    dx: put.dx,
                    dy: put.dy,
                    width: put.width,
                    height: put.height,
                    rgba: put.rgba,
                },
            )
        })
    }

    fn canvas_fill_path(
        &mut self,
        element: u64,
        paint: &ae_js_vm::CanvasPathPaint<'_>,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(element);
        let commands = convert_canvas_commands(paint.commands);
        let dom_paint = convert_canvas_paint(paint, &commands);
        self.with_canvas_at(index, |document| {
            document.fill_canvas_path(slot, &dom_paint)
        })
    }

    fn canvas_stroke_path(
        &mut self,
        element: u64,
        paint: &ae_js_vm::CanvasPathPaint<'_>,
        stroke: ae_js_vm::CanvasStroke,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(element);
        let commands = convert_canvas_commands(paint.commands);
        let dom_paint = convert_canvas_paint(paint, &commands);
        let dom_stroke = ae_dom::CanvasStrokeStyle {
            width: stroke.width,
            cap: match stroke.cap {
                ae_js_vm::CanvasLineCap::Butt => ae_dom::CanvasLineCap::Butt,
                ae_js_vm::CanvasLineCap::Round => ae_dom::CanvasLineCap::Round,
                ae_js_vm::CanvasLineCap::Square => ae_dom::CanvasLineCap::Square,
            },
            join: match stroke.join {
                ae_js_vm::CanvasLineJoin::Miter => ae_dom::CanvasLineJoin::Miter,
                ae_js_vm::CanvasLineJoin::Round => ae_dom::CanvasLineJoin::Round,
                ae_js_vm::CanvasLineJoin::Bevel => ae_dom::CanvasLineJoin::Bevel,
            },
            miter_limit: stroke.miter_limit,
        };
        self.with_canvas_at(index, |document| {
            document.stroke_canvas_path(slot, &dom_paint, dom_stroke)
        })
    }

    fn canvas_draw_image(
        &mut self,
        dst_element: u64,
        src_element: u64,
        draw: ae_js_vm::CanvasDrawImage,
    ) -> Result<(), DomHostError> {
        let (dst_index, dst_slot) = unpack(dst_element);
        let (src_index, src_slot) = unpack(src_element);
        let color_space = if draw.display_p3 {
            ae_dom::CanvasColorSpace::DisplayP3
        } else {
            ae_dom::CanvasColorSpace::Srgb
        };
        let blend = convert_canvas_blend(draw.blend);
        if dst_index == src_index {
            return self.with_canvas_at(dst_index, |document| {
                document.draw_canvas_from_canvas(
                    dst_slot,
                    src_slot,
                    ae_dom::CanvasDrawImage {
                        dst_width: draw.dst_width,
                        dst_height: draw.dst_height,
                        color_space,
                        src_width: draw.src_width,
                        src_height: draw.src_height,
                        sx: draw.sx,
                        sy: draw.sy,
                        sw: draw.sw,
                        sh: draw.sh,
                        dx: draw.dx,
                        dy: draw.dy,
                        dw: draw.dw,
                        dh: draw.dh,
                        transform: draw.transform,
                        alpha: draw.alpha,
                        blend,
                    },
                )
            });
        }
        // Cross-document canvas drawImage: read source pixels then composite into destination.
        let read_w = draw.src_width.min(4096);
        let read_h = draw.src_height.min(4096);
        let (_, rgba) = self.read_at(src_index, |document| {
            document.read_canvas_pixels(
                src_slot,
                draw.src_width,
                draw.src_height,
                0,
                0,
                read_w,
                read_h,
            )
        })?;
        #[allow(clippy::cast_possible_truncation)]
        let dest_x = draw.dx.round().clamp(-1e9, 1e9) as i64;
        #[allow(clippy::cast_possible_truncation)]
        let dest_y = draw.dy.round().clamp(-1e9, 1e9) as i64;
        self.with_canvas_at(dst_index, |document| {
            document.put_canvas_pixels(
                dst_slot,
                ae_dom::CanvasPutPixels {
                    bitmap_width: draw.dst_width,
                    bitmap_height: draw.dst_height,
                    color_space,
                    dx: dest_x,
                    dy: dest_y,
                    width: read_w,
                    height: read_h,
                    rgba: &rgba,
                },
            )
        })
    }

    fn range_string(
        &mut self,
        start: SelectionPoint,
        end: SelectionPoint,
    ) -> Result<String, DomHostError> {
        self.read(|document| {
            let range = Range::set(
                document,
                slot_of(start.node),
                start.offset,
                slot_of(end.node),
                end.offset,
            )?;
            range.extract(document)
        })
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
    fn create_observer(&mut self) -> Result<u64, DomHostError> {
        let observer = self.with_no_layout(Document::create_observer)?;
        self.observers.push(observer);
        let handle = u64::try_from(self.observers.len() - 1)
            .map_err(|_| DomHostError::Host("too many mutation observers".to_owned()))?;
        Ok(handle)
    }

    fn observe(
        &mut self,
        observer: u64,
        target: u64,
        options: MutationObserverInit,
    ) -> Result<(), DomHostError> {
        let observer = self.observer(observer)?;
        let (index, target) = unpack(target);
        self.with_at_no_layout(index, |document| {
            document.observe(
                observer,
                target,
                ae_dom::ObserveOptions {
                    subtree: options.subtree,
                    child_list: options.child_list,
                    attributes: options.attributes,
                    attribute_old_value: options.attribute_old_value,
                    attribute_filter: options.attribute_filter,
                    character_data: options.character_data,
                    character_data_old_value: options.character_data_old_value,
                },
            )
        })
    }

    fn take_records(&mut self, observer: u64) -> Result<Vec<MutationRecord>, DomHostError> {
        let observer = self.observer(observer)?;
        self.with_no_layout(|document| document.take_records(observer))
            .map(|records| {
                records
                    .into_iter()
                    .map(|record| MutationRecord {
                        kind: match record.kind {
                            ae_dom::MutationKind::ChildList => MutationRecordKind::ChildList,
                            ae_dom::MutationKind::Attributes => MutationRecordKind::Attributes,
                            ae_dom::MutationKind::CharacterData => {
                                MutationRecordKind::CharacterData
                            }
                        },
                        target: pack(record.target),
                        added: record.added.into_iter().map(pack).collect(),
                        removed: record.removed.into_iter().map(pack).collect(),
                        previous_sibling: record.previous_sibling.map(pack),
                        next_sibling: record.next_sibling.map(pack),
                        attribute_name: record.attribute_name,
                        attribute_namespace: record.attribute_namespace,
                        old_value: record.old_value,
                    })
                    .collect()
            })
    }

    fn disconnect_observer(&mut self, observer: u64) -> Result<(), DomHostError> {
        let observer = self.observer(observer)?;
        self.with_no_layout(|document| document.disconnect(observer))
    }

    fn element_from_point(
        &mut self,
        document: u64,
        x: f64,
        y: f64,
    ) -> Result<Option<u64>, DomHostError> {
        let (index, _) = unpack(document);
        // Only the window document has a viewport. A parsed document does not.
        if index != 0 {
            return Ok(None);
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        let viewport = self.view().viewport();
        self.read_host_at(index, |document| {
            let cached = self.cached_layout(document, &overrides, &adopted)?;
            let slot =
                hit_test::element_from_point_in(&cached.0, &cached.1, viewport, document, x, y)?;
            Ok(slot.map(|slot| pack_in(index, slot)))
        })
    }

    fn elements_from_point(
        &mut self,
        document: u64,
        x: f64,
        y: f64,
    ) -> Result<Vec<u64>, DomHostError> {
        let (index, _) = unpack(document);
        if index != 0 {
            return Ok(Vec::new());
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        let viewport = self.view().viewport();
        self.read_host_at(index, |document| {
            let cached = self.cached_layout(document, &overrides, &adopted)?;
            let slots =
                hit_test::elements_from_point_in(&cached.0, &cached.1, viewport, document, x, y)?;
            Ok(slots.into_iter().map(|slot| pack_in(index, slot)).collect())
        })
    }

    fn viewport_size(&mut self) -> (f64, f64) {
        self.view().viewport()
    }

    fn computed_list_image(&mut self, element: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(String::new());
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        self.read_host_at(index, |doc| {
            if !doc.is_connected(slot).map_err(dom_host_error)? {
                return Ok(String::new());
            }
            let styles = self.cached_styles(doc, false, &overrides, &adopted)?;
            Ok(styles
                .style(slot)
                .map_or_else(String::new, |style| style.list_image_css_text()))
        })
    }

    fn set_animated_list_image(
        &mut self,
        element: u64,
        value: Option<String>,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(element);
        self.with_at(index, |doc| doc.set_animated_list_image(slot, value))?;
        // The marker animation writes a sampled `list-style-image`, which is a
        // cascade input (`Element::animated_list_image`).
        self.style.mark_dirty();
        Ok(())
    }

    fn set_animated_display(
        &mut self,
        element: u64,
        value: Option<String>,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(element);
        self.with_at(index, |doc| doc.set_animated_display(slot, value))?;
        // A Web Animations `display` sample is a cascade input
        // (`Element::animated_display`).
        self.style.mark_dirty();
        Ok(())
    }

    fn computed_display(&mut self, element: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(String::new());
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        self.read_host_at(index, |doc| {
            let styles = self.cached_styles(doc, false, &overrides, &adopted)?;
            hit_test::display_in(&styles, doc, slot)
        })
    }

    fn element_offsets(&mut self, element: u64) -> Result<ae_js_vm::ElementOffsets, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(ae_js_vm::ElementOffsets::EMPTY);
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        self.read_host_at(index, |doc| {
            let cached = self.cached_layout(doc, &overrides, &adopted)?;
            hit_test::offsets_in(&cached.0, &cached.1, doc, slot)
        })
    }

    fn client_rects(&mut self, element: u64) -> Result<Vec<ClientRect>, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(Vec::new());
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        let viewport = self.view().viewport();
        self.read_host_at(index, |doc| {
            let cached = self.cached_layout(doc, &overrides, &adopted)?;
            let resample = self.resample_time_for_layout(doc);
            let boxes = hit_test::boxes_in(&cached.0, &cached.1, viewport, doc, slot, resample)?;
            Ok(boxes.into_iter().map(hit_test::client_rect).collect())
        })
    }

    fn bounding_client_rect(&mut self, element: u64) -> Result<ClientRect, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(ClientRect::EMPTY);
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        let viewport = self.view().viewport();
        self.read_host_at(index, |document| {
            let cached = self.cached_layout(document, &overrides, &adopted)?;
            let resample = self.resample_time_for_layout(document);
            let boxes =
                hit_test::boxes_in(&cached.0, &cached.1, viewport, document, slot, resample)?;
            let mut rect = hit_test::union_border_boxes(&boxes);
            let (scroll_x, scroll_y) = document.scroll_offset();
            rect.x -= f64::from(scroll_x);
            rect.y -= f64::from(scroll_y);
            Ok(rect)
        })
    }

    fn layout_box_metrics(
        &mut self,
        element: u64,
    ) -> Result<ae_js_vm::LayoutBoxMetrics, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(ae_js_vm::LayoutBoxMetrics::EMPTY);
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        let viewport = self.view().viewport();
        self.read_host_at(index, |document| {
            let cached = self.cached_layout(document, &overrides, &adopted)?;
            hit_test::box_metrics_in(&cached.0, &cached.1, viewport, document, slot)
        })
    }

    fn intersection_clip_rect(
        &mut self,
        root: Option<u64>,
        target: u64,
    ) -> Result<Option<ClientRect>, DomHostError> {
        let (t_index, t_slot) = unpack(target);
        if t_index != 0 {
            return Ok(None);
        }
        let root_slot = match root {
            None => None,
            Some(r) => {
                let (r_index, r_slot) = unpack(r);
                if r_index != 0 {
                    return Ok(None);
                }
                Some(r_slot)
            }
        };
        let (overrides, adopted) = self.cssom_state_for_doc(t_index)?;
        let viewport = self.view().viewport();
        self.read_host_at(t_index, |document| {
            let cached = self.cached_layout(document, &overrides, &adopted)?;
            let resample = self.resample_time_for_layout(document);
            hit_test::intersection_clip_rect_in(
                &cached.0, &cached.1, viewport, document, root_slot, t_slot, resample,
            )
        })
    }

    fn computed_property_value(
        &mut self,
        element: u64,
        pseudo: Option<&str>,
        property: &str,
    ) -> Result<String, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(String::new());
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        self.read_host_at(index, |doc| {
            if !doc.is_connected(slot).map_err(dom_host_error)? {
                return Ok(String::new());
            }
            let styles = self.cached_styles(doc, true, &overrides, &adopted)?;
            let Some(style) = styles.cssom_style(slot, pseudo) else {
                return Ok(String::new());
            };
            let viewport = self.view().viewport();
            let root_font_px = element_child(doc, doc.root())
                .ok()
                .flatten()
                .and_then(|root| styles.style(root))
                .map_or(16.0, |rs| rs.computed_font_size_px(16.0, viewport));
            Ok(style.cssom_property_value(property, root_font_px, viewport))
        })
    }

    fn computed_property_names(
        &mut self,
        element: u64,
        pseudo: Option<&str>,
    ) -> Result<Vec<String>, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(Vec::new());
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        self.read_host_at(index, |doc| {
            if !doc.is_connected(slot).map_err(dom_host_error)? {
                return Ok(Vec::new());
            }
            let styles = self.cached_styles(doc, true, &overrides, &adopted)?;
            let Some(style) = styles.cssom_style(slot, pseudo) else {
                return Ok(Vec::new());
            };
            Ok(style.cssom_property_names())
        })
    }

    fn dom_mutation_epoch(&self) -> u64 {
        let Ok(shared) = self.shared.try_borrow() else {
            return 0;
        };
        let scroll = shared
            .documents
            .first()
            .and_then(|doc| doc.try_borrow().ok())
            .map_or((0, 0), |doc| doc.scroll_offset());
        mix_revision(&[
            shared.doc_epoch,
            shared.paint_epoch,
            self.style.epoch(),
            self.mutation_serial.get(),
            (u64::from(scroll.0.cast_unsigned()) << 32) | u64::from(scroll.1.cast_unsigned()),
        ])
    }

    fn layout_revision(&self) -> Option<u64> {
        let shared = self.shared.try_borrow().ok()?;
        let doc = shared.documents.first()?.try_borrow().ok()?;
        let view = self.view();
        let (vw, vh) = view.viewport();
        let scroll = doc.scroll_offset();
        // Spec: CSS Animations 1 §3 / Intersection Observer §2.4 / Resize
        // Observer §3.4. Only advance the observer layout revision with the
        // document timeline when a geometry-affecting transition is running or
        // the view samples live `@keyframes` that can move or resize boxes.
        let has_geometry_anims = doc.has_geometry_affecting_transitions()
            || (view.samples_live_animation_clock()
                && doc.has_active_css_animations()
                && !matches!(
                    self.cached_anim_impact(&shared),
                    Some(AnimationLayoutImpact::None)
                ));
        let transition_clock = if has_geometry_anims {
            doc.transition_time_ms().to_bits()
        } else {
            0
        };
        let active_flag = u64::from(has_geometry_anims);
        Some(mix_revision(&[
            shared.doc_epoch,
            self.style.epoch(),
            vw.to_bits(),
            vh.to_bits(),
            (u64::from(scroll.0.cast_unsigned()) << 32) | u64::from(scroll.1.cast_unsigned()),
            active_flag,
            transition_clock,
        ]))
    }

    fn typed_om_property_value(
        &mut self,
        element: u64,
        property: &str,
    ) -> Result<Option<String>, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(None);
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        self.read_host_at(index, |doc| {
            if !doc.is_connected(slot).map_err(dom_host_error)? {
                return Ok(None);
            }
            let styles = self.cached_styles(doc, true, &overrides, &adopted)?;
            let Some(style) = styles.cssom_style(slot, None) else {
                return Ok(None);
            };
            let viewport = self.view().viewport();
            let root_font_px = element_child(doc, doc.root())
                .ok()
                .flatten()
                .and_then(|root| styles.style(root))
                .map_or(16.0, |rs| rs.computed_font_size_px(16.0, viewport));
            Ok(style.typed_om_property_value(property, root_font_px, viewport))
        })
    }

    fn assigned_slot_node(&mut self, node_handle: u64) -> Result<Option<u64>, DomHostError> {
        let (index, node) = unpack(node_handle);
        let assigned = self.read_at(index, |doc| doc.assigned_slot_node(node))?;
        Ok(assigned.map(|slot| pack_in(index, slot)))
    }

    fn assign_slot(&mut self, slot_handle: u64, nodes: &[u64]) -> Result<(), DomHostError> {
        let (index, slot) = unpack(slot_handle);
        let mut unpacked = Vec::with_capacity(nodes.len());
        for &h in nodes {
            let (node_doc, node_slot) = unpack(h);
            if node_doc == index {
                unpacked.push(node_slot);
            }
        }
        self.with_at(index, |doc| doc.assign_slot(slot, &unpacked))?;
        // Slot assignment changes the flattened tree that `::slotted` and
        // shadow-scoped selectors match.
        self.style.mark_dirty();
        Ok(())
    }

    fn slot_assigned_nodes(
        &mut self,
        slot_handle: u64,
        flatten: bool,
    ) -> Result<Vec<u64>, DomHostError> {
        let (index, slot) = unpack(slot_handle);
        let nodes = self.read_at(index, |doc| doc.slot_assigned_nodes(slot, flatten))?;
        Ok(nodes.into_iter().map(|s| pack_in(index, s)).collect())
    }

    fn slot_assigned_elements(
        &mut self,
        slot_handle: u64,
        flatten: bool,
    ) -> Result<Vec<u64>, DomHostError> {
        let (index, slot) = unpack(slot_handle);
        let nodes = self.read_at(index, |doc| doc.slot_assigned_elements(slot, flatten))?;
        Ok(nodes.into_iter().map(|s| pack_in(index, s)).collect())
    }

    fn active_css_animations(&mut self, element: u64) -> Result<Vec<String>, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(Vec::new());
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        self.read_host_at(index, |doc| {
            if !doc.is_connected(slot).map_err(dom_host_error)? {
                return Ok(Vec::new());
            }
            let styles = self.cached_styles(doc, true, &overrides, &adopted)?;
            Ok(styles
                .style(slot)
                .map(|s| s.active_animations.clone())
                .unwrap_or_default())
        })
    }

    fn svg_text_char_count(&mut self, element: u64) -> Result<u32, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(0);
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        self.read_host_at(index, |doc| {
            if !doc.is_connected(slot).map_err(dom_host_error)? {
                return Ok(0);
            }
            let styles = self.cached_styles(doc, false, &overrides, &adopted)?;
            let fonts = self.view().font_set_with_cssom(doc, &overrides, &adopted)?;
            let positions = svg::text_char_positions(doc, &styles, &fonts, slot)
                .map_err(|e| DomHostError::Host(e.to_string()))?;
            Ok(u32::try_from(positions.len()).unwrap_or(u32::MAX))
        })
    }

    fn svg_text_char_start_pos(
        &mut self,
        element: u64,
        char_index: u32,
    ) -> Result<(f64, f64), DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Err(DomHostError::IndexSize(
                "charnum is out of bounds".to_owned(),
            ));
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        self.read_host_at(index, |doc| {
            if !doc.is_connected(slot).map_err(dom_host_error)? {
                return Err(DomHostError::IndexSize(
                    "charnum is out of bounds".to_owned(),
                ));
            }
            let styles = self.cached_styles(doc, false, &overrides, &adopted)?;
            let fonts = self.view().font_set_with_cssom(doc, &overrides, &adopted)?;
            let positions = svg::text_char_positions(doc, &styles, &fonts, slot)
                .map_err(|e| DomHostError::Host(e.to_string()))?;
            let idx = usize::try_from(char_index).unwrap_or(usize::MAX);
            positions
                .get(idx)
                .copied()
                .ok_or_else(|| DomHostError::IndexSize("charnum is out of bounds".to_owned()))
        })
    }

    fn set_pointer_position(
        &mut self,
        x: f64,
        y: f64,
    ) -> Result<(Option<u64>, Option<u64>), DomHostError> {
        let (overrides, adopted) = self.cssom_state_for_doc(0)?;
        let viewport = self.view().viewport();
        let hit = self.read_host_at(0, |doc| {
            let cached = self.cached_layout(doc, &overrides, &adopted)?;
            Ok(hit_test::unretargeted_element_from_point_in(
                &cached.0, &cached.1, viewport, doc, x, y,
            ))
        })?;
        let moved = self.with_at_no_layout(0, |doc| {
            let previous = doc.hovered_element().map(|slot| pack_in(0, slot));
            let current = hit.map(|slot| pack_in(0, slot));
            doc.set_hovered_element(hit);
            Ok((previous, current))
        })?;
        // `:hover` is document state read by the cascade (Selectors 4 §9.2). A
        // pointer move inside the same element does not change it.
        if moved.0 != moved.1 {
            self.bump_primary_layout_epoch();
            self.style.mark_dirty();
        }
        Ok(moved)
    }

    fn css_supports_condition(&mut self, condition: &str) -> bool {
        ae_style::supports_condition_text(condition)
    }

    fn css_supports_declaration(&mut self, property: &str, value: &str) -> bool {
        ae_style::supports_declaration_text(property, value)
    }

    fn css_property_is_supported(&mut self, property: &str) -> bool {
        !property.starts_with("--") && ae_style::properties::is_known_property(property)
    }

    fn media_query_matches(&mut self, query: &str) -> (String, bool) {
        let tokens = ae_css::parser::parse_component_values_str(query);
        let list = ae_css::media::parse_media_query_list(&tokens);
        let env = hit_test::media_environment(self.view().viewport());
        let serialized = if list.queries.is_empty() {
            String::new()
        } else {
            list.queries
                .iter()
                .map(|q| match q {
                    ae_css::media::MediaQuery::NeverMatching => "not all".to_owned(),
                    _ => query.trim().to_owned(),
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        (serialized, list.matches(&env))
    }

    fn style_sheet_css_text(&mut self, owner: u64) -> Result<Option<String>, DomHostError> {
        let (index, slot) = unpack(owner);
        let (overrides, _) = self.cssom_state_for_doc(index)?;
        let view = self.view();
        self.read_host_at(index, |doc| view.sheet_css_text(doc, slot, &overrides))
    }

    fn set_style_sheet_css_text(&mut self, owner: u64, css_text: &str) -> Result<(), DomHostError> {
        let (index, slot) = unpack(owner);
        let is_owner = self.read_at(index, |doc| {
            Ok(doc.is_connected(slot)? && stylesheets::is_sheet_owner(doc, slot)?)
        })?;
        if !is_owner {
            return Ok(());
        }
        let mut shared = self
            .shared
            .try_borrow_mut()
            .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
        shared
            .cssom_sheet_overrides
            .insert((index, slot), css_text.to_owned());
        if index == 0 {
            shared.bump_layout_epoch();
        }
        drop(shared);
        // A CSSOM rule edit changes the cascade inputs.
        self.style.mark_dirty();
        Ok(())
    }

    fn set_adopted_style_sheets(
        &mut self,
        root: u64,
        sheets: Vec<String>,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(root);
        let scope = self.read_at(index, |doc| {
            if slot == doc.root() {
                Ok(None)
            } else if let Some(host_slot) = doc.shadow_host(slot)? {
                Ok(Some(host_slot))
            } else {
                Err(DomError::TypeMismatch)
            }
        })?;
        let parsed: Vec<std::sync::Arc<ae_css::stylesheet::Stylesheet>> = sheets
            .iter()
            .map(|css| ae_css::stylesheet::Stylesheet::parse(css))
            .collect();
        let mut shared = self
            .shared
            .try_borrow_mut()
            .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
        if parsed.is_empty() {
            shared.adopted_sheets.remove(&(index, scope));
        } else {
            shared.adopted_sheets.insert((index, scope), parsed);
        }
        if index == 0 {
            shared.bump_layout_epoch();
        }
        drop(shared);
        // `adoptedStyleSheets` participates in the cascade for that tree scope.
        self.style.mark_dirty();
        Ok(())
    }

    fn take_pending_stylesheet_links(&mut self) -> Vec<u64> {
        self.shared
            .try_borrow_mut()
            .map(|mut shared| shared.take_pending_stylesheet_links())
            .unwrap_or_default()
    }

    fn load_linked_stylesheet(
        &mut self,
        handle: u64,
    ) -> Result<ae_js_vm::LinkedStylesheetOutcome, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_host_at(index, |document| {
            let active = document.is_connected(slot).map_err(dom_host_error)?
                && stylesheets::is_active_stylesheet_link(document, slot)
                    .map_err(dom_host_error)?;
            if !active {
                return Ok(ae_js_vm::LinkedStylesheetOutcome::Skip);
            }
            match self.view().load_linked_stylesheet(document, slot)? {
                Some(false) => Ok(ae_js_vm::LinkedStylesheetOutcome::Failed),
                Some(true) | None => Ok(ae_js_vm::LinkedStylesheetOutcome::Loaded),
            }
        })
    }

    fn document_base_href(
        &mut self,
        document: u64,
    ) -> Result<Option<Option<String>>, DomHostError> {
        let (index, slot) = unpack(document);
        if index == 0 {
            let epoch = {
                let shared = self
                    .shared
                    .try_borrow()
                    .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
                if let Some((cached_epoch, ref raw)) = shared.cached_base_href
                    && cached_epoch == shared.doc_epoch
                {
                    return Ok(Some(raw.clone()));
                }
                shared.doc_epoch
            };
            let found = self.read_host_at(0, |doc| {
                first_html_base_href(doc, slot).map_err(dom_host_error)
            })?;
            if let Ok(mut shared) = self.shared.try_borrow_mut()
                && shared.doc_epoch == epoch
            {
                shared.cached_base_href = Some((epoch, found.clone()));
            }
            return Ok(Some(found));
        }
        let found = self.read_host_at(index, |doc| {
            first_html_base_href(doc, slot).map_err(dom_host_error)
        })?;
        Ok(Some(found))
    }
}

/// First HTML `<base href>` attribute in tree order under `scope` (WHATWG HTML §2.5.1.2).
fn first_html_base_href(document: &Document, scope: NodeSlot) -> Result<Option<String>, DomError> {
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
/// The spec's -1/0/1 comparison result (WHATWG DOM §5.6).
fn ordering_code(ordering: std::cmp::Ordering) -> i8 {
    match ordering {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// The first `body` element child of the document element, skipping other nodes.
fn body_of(document: &Document) -> Result<Option<NodeSlot>, DomError> {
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
    fn observer(&self, handle: u64) -> Result<ObserverId, DomHostError> {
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

#[cfg(test)]
mod tests {
    use crate::WindowProxy;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    fn window() -> TestResult<WindowProxy> {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        Ok(window)
    }

    /// Spec: WHATWG HTML §4.12.3, template contents and cloning steps.
    #[test]
    fn template_content_is_inert_and_clones_into_closed_roots() -> TestResult {
        let mut window = window()?;
        window.eval(
            "var tpl = document.createElement('template');
             tpl.innerHTML = '<span>first</span>';
             var inert = tpl.content;
             var copy = tpl.cloneNode(true);
             var tree = document.body.attachShadow({ mode: 'closed' });
             tree.appendChild(inert.cloneNode(true));
             tpl.innerHTML = '<b>next</b>';
             var desc = Object.getOwnPropertyDescriptor(HTMLTemplateElement.prototype, 'content');",
        )?;
        for (source, expected) in [
            ("tpl.content === inert", "true"),
            ("inert instanceof DocumentFragment", "true"),
            ("tpl.firstChild", "null"),
            ("inert.firstChild.textContent", "next"),
            ("copy.content !== inert", "true"),
            ("copy.content.firstChild.textContent", "first"),
            ("tree.querySelector('span').textContent", "first"),
            ("tree.firstChild !== copy.content.firstChild", "true"),
            ("desc.set === undefined", "true"),
            (
                "try { desc.get.call(document.body); false } catch(e) { e instanceof TypeError }",
                "true",
            ),
        ] {
            assert_eq!(window.eval(source)?.value, expected, "{source}");
        }
        Ok(())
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

    /// Spec: WHATWG DOM §4.2.5 (`ParentNode.moveBefore`), §4.4
    /// (`lookupPrefix`) — real tree moves and namespace-prefix lookup.
    #[test]
    fn parent_node_mixins_and_lookup_prefix_behave() -> TestResult {
        let mut window = window()?;
        window.eval(
            "var parent = document.createElement('div');
             for (var name of ['a', 'b', 'c']) {
               var child = document.createElement('span');
               child.id = name;
               parent.appendChild(child);
             }
             var moved = parent.moveBefore(parent.lastChild, parent.firstChild);
             var firstOrder = Array.from(parent.children).map(function (e) { return e.id; }).join(',');
             parent.moveBefore(parent.firstChild, null);
             var secondOrder = Array.from(parent.children).map(function (e) { return e.id; }).join(',');
             var prefixed = document.createElementNS('urn:test', 't:root');
             prefixed.setAttributeNS('http://www.w3.org/2000/xmlns/', 'xmlns:q', 'urn:q');
             var descendant = document.createElementNS('urn:child', 'c:child');
             prefixed.appendChild(descendant);
             var xmlns = prefixed.lookupPrefix('urn:q');
             var own = descendant.lookupPrefix('urn:test');
             var none = prefixed.lookupPrefix(null);",
        )?;
        for (source, expected) in [
            ("moved", "undefined"),
            ("firstOrder", "c,a,b"),
            ("secondOrder", "a,b,c"),
            ("xmlns", "q"),
            ("own", "t"),
            ("none", "null"),
            ("typeof parent.append", "function"),
            ("typeof parent.remove", "function"),
            ("typeof parent.previousElementSibling", "object"),
        ] {
            assert_eq!(window.eval(source)?.value, expected, "{source}");
        }
        Ok(())
    }

    /// Spec: WHATWG DOM §4.2.2 (`assignedSlot`), §4.6 (`customElementRegistry`),
    /// §4.8 (`ShadowRoot` init flags) — slot assignment and shadow options are
    /// live and real.
    #[test]
    fn assigned_slot_and_shadow_root_options_are_live() -> TestResult {
        let mut window = window()?;
        window.eval(
            "var host = document.createElement('div');
             document.body.appendChild(host);
             var root = host.attachShadow({
               mode: 'open',
               delegatesFocus: true,
               serializable: true,
               clonable: true,
             });
             var slot = document.createElement('slot');
             slot.setAttribute('name', 'x');
             root.appendChild(slot);
             var light = document.createElement('span');
             light.setAttribute('slot', 'x');
             host.appendChild(light);
             var plain = document.createElement('span');
             var assigned = light.assignedSlot;
             var plainAssigned = plain.assignedSlot;
             slot.setAttribute('name', 'other');
             var afterRename = light.assignedSlot;",
        )?;
        for (source, expected) in [
            ("root.delegatesFocus", "true"),
            ("root.serializable", "true"),
            ("root.clonable", "true"),
            ("root.slotAssignment", "named"),
            ("assigned === slot", "true"),
            ("plainAssigned", "null"),
            ("afterRename", "null"),
            ("document.customElementRegistry === customElements", "true"),
            ("root.customElementRegistry === customElements", "true"),
            ("host.customElementRegistry", "null"),
        ] {
            assert_eq!(window.eval(source)?.value, expected, "{source}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod forms_tests {
    use crate::WindowProxy;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    fn window() -> TestResult<WindowProxy> {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        Ok(window)
    }

    fn check(window: &mut WindowProxy, source: &str) -> TestResult<String> {
        let outcome = window.eval(source)?;
        Ok(outcome.value)
    }

    #[test]
    fn html_form_interfaces_are_installed() -> TestResult {
        let mut window = window()?;
        for (tag, interface) in [
            ("form", "HTMLFormElement"),
            ("input", "HTMLInputElement"),
            ("textarea", "HTMLTextAreaElement"),
            ("select", "HTMLSelectElement"),
            ("option", "HTMLOptionElement"),
            ("button", "HTMLButtonElement"),
            ("fieldset", "HTMLFieldSetElement"),
        ] {
            let source = format!(
                "Object.getPrototypeOf(document.createElement('{tag}')) === {interface}.prototype"
            );
            assert_eq!(check(&mut window, &source)?, "true", "{tag}");
            let ctor = format!(
                "Object.getPrototypeOf(document.createElement('{tag}')).constructor === {interface}"
            );
            assert_eq!(check(&mut window, &ctor)?, "true", "{tag}");
        }
        assert_eq!(
            check(
                &mut window,
                "Object.getPrototypeOf(HTMLFormElement.prototype) === HTMLElement.prototype"
            )?,
            "true"
        );
        assert_eq!(
            check(
                &mut window,
                "Object.getPrototypeOf(HTMLFormControlsCollection.prototype) === \
                 HTMLCollection.prototype"
            )?,
            "true"
        );
        assert_eq!(check(&mut window, "typeof FormData")?, "function");
        assert_eq!(
            check(&mut window, "document.forms instanceof HTMLCollection")?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn document_forms_and_named_control_access() -> TestResult {
        let mut window = window()?;
        check(
            &mut window,
            "var form = document.createElement('form');
             form.id = 'f';
             var user = document.createElement('input');
             user.name = 'user';
             var pick = document.createElement('select');
             pick.name = 'pick';
             form.appendChild(user);
             form.appendChild(pick);
             document.body.appendChild(form);
             var beforeRead = form.user;",
        )?;
        // The named getter is live: the control was appended after the form
        // wrapper was created.
        assert_eq!(
            check(&mut window, "beforeRead === user")?,
            "true",
            "form named getter reads the current control set"
        );
        for source in [
            "document.forms.length === 1",
            "document.forms.item(0) === form",
            "document.forms[0] === form",
            "form.elements.length === 2",
            "form.elements[0] === user",
            "form.elements[1] === pick",
            "form[elementsKey = 'pick'] === pick",
            "form.elements['user'] === user",
            "form.elements.namedItem('pick') === pick",
            "form.length === 2",
            "user.form === form",
            "pick.form === form",
        ] {
            assert_eq!(
                check(&mut window, source).unwrap_or_default(),
                "true",
                "{source}"
            );
        }
        check(&mut window, "user.id = 'u2';")?;
        assert_eq!(
            check(&mut window, "form.elements.namedItem('u2') === user")?,
            "true"
        );
        assert_eq!(
            check(
                &mut window,
                "var other = document.createElement('form');
                 other.id = 'other';
                 var extra = document.createElement('input');
                 extra.name = 'extra';
                 other.appendChild(extra);
                 form.elements.namedItem('extra') === null"
            )?,
            "true",
            "an input owned by another form is not in this form's elements"
        );
        // `elements` is a fresh snapshot per read, and `document.forms` reads
        // the live tree, so both observe a later insertion and removal.
        check(
            &mut window,
            "var later = document.createElement('input');
             later.name = 'later';
             form.appendChild(later);",
        )?;
        for source in [
            "form.elements.length === 3",
            "form.elements.namedItem('later') === later",
            "form.later === later",
            "document.forms.length === 1",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        check(&mut window, "form.remove();")?;
        for source in ["document.forms.length === 0", "form.elements.length === 3"] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        Ok(())
    }

    #[test]
    fn control_state_is_live_and_distinct_from_attributes() -> TestResult {
        let mut window = window()?;
        check(
            &mut window,
            "var form = document.createElement('form');
             var input = document.createElement('input');
             input.name = 'q';
             input.setAttribute('value', 'default');
             var box = document.createElement('input');
             box.type = 'checkbox';
             box.name = 'agree';
             box.setAttribute('checked', '');
             var notes = document.createElement('textarea');
             notes.name = 'notes';
             notes.textContent = 'hello';
             var select = document.createElement('select');
             select.name = 'size';
             var small = document.createElement('option');
             small.value = 's';
             small.textContent = 'Small';
             var large = document.createElement('option');
             large.value = 'l';
             large.textContent = 'Large';
             select.appendChild(small);
             select.appendChild(large);
             form.appendChild(input);
             form.appendChild(box);
             form.appendChild(notes);
             form.appendChild(select);
             document.body.appendChild(form);",
        )?;
        for source in [
            "input.value === 'default'",
            "box.checked === true",
            "box.type === 'checkbox'",
            "notes.value === 'hello'",
            "notes.type === 'textarea'",
            "select.type === 'select-one'",
            "select.options.length === 2",
            "select.length === 2",
            "small.index === 0 && large.index === 1",
            "small.value === 's' && small.text === 'Small'",
            "small.selected === true && large.selected === false",
            "select.selectedIndex === 0",
            "select.value === 's'",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        check(
            &mut window,
            "input.value = 'typed';
             box.checked = false;
             select.selectedIndex = 1;",
        )?;
        for source in [
            "input.value === 'typed'",
            "input.getAttribute('value') === 'default'",
            "box.checked === false",
            "box.getAttribute('checked') !== null",
            "select.selectedIndex === 1",
            "select.value === 'l'",
            "large.selected === true",
            "small.selected === false",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        check(
            &mut window,
            "small.selected = true;
             select.selectedIndex = -1;",
        )?;
        for source in [
            "select.selectedIndex === -1",
            "select.value === ''",
            "small.selected === false && large.selected === false",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        Ok(())
    }

    #[test]
    fn form_data_reflects_the_entry_list() -> TestResult {
        let mut window = window()?;
        check(
            &mut window,
            "var form = document.createElement('form');
             function control(tag, name, value) {
               var control = document.createElement(tag);
               if (name !== null) { control.name = name; }
               if (value !== null) { control.setAttribute('value', value); }
               form.appendChild(control);
               return control;
             }
             control('input', 'a', '1');
             control('input', 'b', null).setAttribute('type', 'checkbox');
             var agree = control('input', 'b2', null);
             agree.setAttribute('type', 'checkbox');
             agree.setAttribute('checked', '');
             control('input', 'c', null).setAttribute('type', 'checkbox');
             control('input', 'd', 'off').setAttribute('disabled', '');
             var select = control('select', 'e', null);
             var first = document.createElement('option');
             first.value = 'x';
             var second = document.createElement('option');
             second.value = 'y';
             select.appendChild(first);
             select.appendChild(second);
             select.selectedIndex = 1;
             var notes = control('textarea', 't', null);
             notes.textContent = 'hello';
             control('button', 'btn', 'go');
             document.body.appendChild(form);
             var data = new FormData(form);",
        )?;
        for source in [
            "data.get('a') === '1'",
            "data.get('b2') === 'on'",
            "data.has('c') === false",
            "data.has('d') === false",
            "data.get('e') === 'y'",
            "data.get('t') === 'hello'",
            "data.has('btn') === false",
            "JSON.stringify([...data.keys()]) === JSON.stringify(['a', 'b2', 'e', 't'])",
            "JSON.stringify([...data.values()]) === JSON.stringify(['1', 'on', 'y', 'hello'])",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        assert!(check(&mut window, "new FormData(document.createElement('div'))").is_err());
        Ok(())
    }

    #[test]
    fn form_data_methods_follow_from_the_entry_state() -> TestResult {
        let mut window = window()?;
        check(
            &mut window,
            "var data = new FormData();
             data.append('k', '1');
             data.append('k', '2');
             data.append('other', 'x');
             var seen = [];
             data.forEach(function (value, name) { seen.push(name + '=' + value); });",
        )?;
        for source in [
            "data.getAll('k').join(',') === '1,2'",
            "data.get('missing') === null",
            "data.has('other') === true",
            "seen.join('|') === 'k=1|k=2|other=x'",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        check(&mut window, "data.set('k', '3');")?;
        assert_eq!(
            check(
                &mut window,
                "JSON.stringify([...data.entries()]) === JSON.stringify([['k', '3'], ['other', 'x']])"
            )?,
            "true"
        );
        check(&mut window, "data.delete('k');")?;
        assert_eq!(
            check(
                &mut window,
                "data.has('k') === false && data.get('other') === 'x'"
            )?,
            "true"
        );
        assert_eq!(
            check(
                &mut window,
                "typeof data[Symbol.iterator] === 'function' && \
                 [...new FormData()].length === 0"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn reset_restores_defaults_and_can_be_canceled() -> TestResult {
        let mut window = window()?;
        check(
            &mut window,
            "var form = document.createElement('form');
             var input = document.createElement('input');
             input.name = 'q';
             input.setAttribute('value', 'default');
             var box = document.createElement('input');
             box.type = 'checkbox';
             box.setAttribute('checked', '');
             var select = document.createElement('select');
             var first = document.createElement('option');
             first.value = 'a';
             var second = document.createElement('option');
             second.value = 'b';
             select.appendChild(first);
             select.appendChild(second);
             form.appendChild(input);
             form.appendChild(box);
             form.appendChild(select);
             document.body.appendChild(form);
             input.value = 'changed';
             box.checked = false;
             select.selectedIndex = 1;
             var resets = 0;
             form.addEventListener('reset', function () { resets += 1; });
             form.reset();",
        )?;
        for source in [
            "resets === 1",
            "input.value === 'default'",
            "box.checked === true",
            "select.selectedIndex === 0",
            "select.value === 'a'",
            "form.getAttribute('novalidate') === null",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        check(
            &mut window,
            "input.value = 'kept';
             form.addEventListener('reset', function (event) { event.preventDefault(); });
             form.reset();",
        )?;
        for source in ["resets === 2", "input.value === 'kept'"] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        Ok(())
    }

    #[test]
    fn constraint_validation_is_reported_for_the_form() -> TestResult {
        let mut window = window()?;
        check(
            &mut window,
            "var form = document.createElement('form');
             var input = document.createElement('input');
             input.name = 'required-field';
             input.setAttribute('required', '');
             form.appendChild(input);
             document.body.appendChild(form);
             var emptyValid = form.checkValidity();
             var emptyReported = form.reportValidity();
             input.value = 'filled';
             var filledValid = form.checkValidity();",
        )?;
        for source in [
            "emptyValid === false",
            "emptyReported === false",
            "filledValid === true",
            "form.reportValidity() === true",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        Ok(())
    }

    #[test]
    fn form_data_includes_every_selected_multiple_option() -> TestResult {
        let mut window = window()?;
        check(
            &mut window,
            "var form = document.createElement('form');
             var select = document.createElement('select');
             select.name = 'tags';
             select.setAttribute('multiple', '');
             ['a', 'b', 'c'].forEach(function (value, index) {
               var option = document.createElement('option');
               option.value = value;
               if (index !== 1) { option.setAttribute('selected', ''); }
               select.appendChild(option);
             });
             form.appendChild(select);
             document.body.appendChild(form);
             var data = new FormData(form);",
        )?;
        for source in [
            "select.type === 'select-multiple'",
            "data.getAll('tags').join(',') === 'a,c'",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        Ok(())
    }

    #[test]
    fn request_submit_dispatches_a_cancelable_submit_event() -> TestResult {
        let mut window = window()?;
        check(
            &mut window,
            "var form = document.createElement('form');
             var input = document.createElement('input');
             input.name = 'a';
             input.value = '1';
             form.appendChild(input);
             document.body.appendChild(form);
             var fired = 0;
             var wasCancelable = false;
             var prevented = false;
             form.addEventListener('submit', function (event) {
               fired += 1;
               wasCancelable = event.cancelable;
               event.preventDefault();
               prevented = event.defaultPrevented;
             });
             form.requestSubmit();
             var afterRequest = fired;
             form.submit();
             var afterSubmit = fired;
             var badSubmitter = false;
             try { form.requestSubmit(document.createElement('div')); }
             catch (error) { badSubmitter = error instanceof TypeError; }",
        )?;
        for source in [
            "afterRequest === 1",
            "fired === afterRequest",
            "wasCancelable === true",
            "prevented === true",
            "badSubmitter === true",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        Ok(())
    }

    struct CountingLayoutView {
        layouts: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl super::DocumentView for CountingLayoutView {
        fn viewport(&self) -> (f64, f64) {
            (800.0, 600.0)
        }
        fn styles(
            &self,
            document: &super::Document,
        ) -> Result<ae_render_tree::StyleMap, super::DomHostError> {
            self.styles_with_cssom(
                document,
                &std::collections::HashMap::new(),
                &std::collections::HashMap::new(),
            )
        }
        fn styles_with_cssom(
            &self,
            document: &super::Document,
            _sheet_overrides: &std::collections::HashMap<super::NodeSlot, String>,
            _adopted_sheets: &super::AdoptedSheetMap,
        ) -> Result<ae_render_tree::StyleMap, super::DomHostError> {
            let media = ae_css::media::MediaEnvironment::default();
            ae_render_tree::RenderTree::build_scoped(
                document,
                &[],
                &std::collections::HashMap::new(),
                &media,
            )
            .map_err(|e| super::DomHostError::Host(e.to_string()))
        }
        fn layout(
            &self,
            document: &super::Document,
        ) -> Result<(ae_render_tree::StyleMap, ae_layout::Fragment), super::DomHostError> {
            self.layout_with_cssom(
                document,
                &std::collections::HashMap::new(),
                &std::collections::HashMap::new(),
            )
        }
        fn layout_with_cssom(
            &self,
            document: &super::Document,
            sheet_overrides: &std::collections::HashMap<super::NodeSlot, String>,
            adopted_sheets: &super::AdoptedSheetMap,
        ) -> Result<(ae_render_tree::StyleMap, ae_layout::Fragment), super::DomHostError> {
            self.layouts.set(self.layouts.get() + 1);
            let styles = self.styles_with_cssom(document, sheet_overrides, adopted_sheets)?;
            let fonts = std::sync::Arc::new(
                ae_text::FontSet::builtin()
                    .map_err(|e| super::DomHostError::Host(e.to_string()))?,
            );
            let arena = super::layout_tree::LayoutArena::build(document, &styles, fonts)
                .map_err(|e| super::DomHostError::Host(e.to_string()))?;
            let laid = arena
                .layout(&ae_layout::ConstraintSpace::horizontal(800.0))
                .map_err(|e| super::DomHostError::Host(e.to_string()))?;
            Ok((styles, laid.fragment_tree.root))
        }
    }

    #[test]
    fn readonly_and_detached_dom_ops_do_not_invalidate_cached_layout() -> TestResult {
        use std::cell::Cell;
        use std::rc::Rc;

        let layouts = Rc::new(Cell::new(0));
        let mut window = crate::WindowProxy::new()?;
        window.install_dom_with_view(Rc::new(CountingLayoutView {
            layouts: Rc::clone(&layouts),
        }))?;
        window.set_document_html(
            "<!doctype html><body><div id='box' data-x='1' style='width:50px;height:20px'>hi</div></body>",
        )?;
        let _ = check(
            &mut window,
            "var b = document.getElementById('box');
             b.getBoundingClientRect();
             // Read-only queries, detached nodes, no-op setAttribute, Range, and observer ops:
             document.getElementById('box');
             b.getAttribute('data-x');
             b.setAttribute('data-x', '1');
             var detached = document.createElement('div');
             detached.setAttribute('class', 'off');
             detached.appendChild(document.createTextNode('temp'));
             var r = document.createRange();
             r.selectNodeContents(b);
             var mo = new MutationObserver(function(){});
             mo.observe(b, { attributes: true });
             mo.takeRecords();
             mo.disconnect();
             b.getBoundingClientRect();",
        )?;
        assert_eq!(
            layouts.get(),
            1,
            "read-only and detached DOM operations must not bust cached_layout"
        );
        // Real connected mutation must still invalidate cached_layout.
        let _ = check(
            &mut window,
            "var b = document.getElementById('box');
             b.setAttribute('style', 'width:120px;height:20px');
             b.getBoundingClientRect().width;",
        )?;
        assert_eq!(layouts.get(), 2);
        Ok(())
    }

    /// A view that keeps its last cascade for the layout that follows it.
    struct SharingView {
        inner: CountingLayoutView,
        cascades: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl super::DocumentView for SharingView {
        fn viewport(&self) -> (f64, f64) {
            self.inner.viewport()
        }
        fn layout_styles_answer_cssom(&self) -> bool {
            true
        }
        fn styles(
            &self,
            document: &super::Document,
        ) -> Result<ae_render_tree::StyleMap, super::DomHostError> {
            self.cascades.set(self.cascades.get() + 1);
            self.inner.styles(document)
        }
        fn layout(
            &self,
            document: &super::Document,
        ) -> Result<(ae_render_tree::StyleMap, ae_layout::Fragment), super::DomHostError> {
            self.cascades.set(self.cascades.get() + 1);
            self.inner.layout(document)
        }
        fn layout_after_styles(
            &self,
            document: &super::Document,
            _sheet_overrides: &std::collections::HashMap<super::NodeSlot, String>,
            _adopted_sheets: &super::AdoptedSheetMap,
        ) -> Result<
            (
                ae_render_tree::StyleMap,
                ae_layout::Fragment,
                super::AnimationLayoutImpact,
            ),
            super::DomHostError,
        > {
            let (styles, fragment) = self.inner.layout(document)?;
            Ok((styles, fragment, super::AnimationLayoutImpact::None))
        }
    }

    /// Spec: CSSOM View 1 §7 and CSSOM 1 §9. Geometry and resolved values read
    /// one up-to-date style, so one document state needs one cascade.
    #[test]
    fn one_document_state_needs_one_cascade() -> TestResult {
        use std::cell::Cell;
        use std::rc::Rc;

        let (layouts, cascades) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let mut window = crate::WindowProxy::new()?;
        window.install_dom_with_view(Rc::new(SharingView {
            inner: CountingLayoutView {
                layouts: Rc::clone(&layouts),
            },
            cascades: Rc::clone(&cascades),
        }))?;
        window.set_document_html(
            "<!doctype html><body><div id='box' style='width:50px;height:20px'>hi</div></body>",
        )?;
        let measured = check(
            &mut window,
            "var b = document.getElementById('box');
             b.offsetWidth + ' ' + getComputedStyle(b).height;",
        )?;
        assert_eq!(measured, "50 20px");
        assert_eq!(
            (layouts.get(), cascades.get()),
            (1, 1),
            "layout, then style"
        );

        let measured = check(
            &mut window,
            "b.setAttribute('style', 'width:70px;height:30px');
             getComputedStyle(b).color + ' ' + b.offsetWidth + ' ' + b.offsetHeight;",
        )?;
        assert_eq!(measured, "rgb(0, 0, 0) 70 30");
        assert_eq!(
            (layouts.get(), cascades.get()),
            (2, 2),
            "style, then layout"
        );

        let measured = check(
            &mut window,
            "getComputedStyle(b).color; b.setAttribute('style', 'width:90px');
             b.offsetWidth;",
        )?;
        assert_eq!(
            measured, "90",
            "a change after the style read is not missed"
        );
        assert_eq!((layouts.get(), cascades.get()), (3, 3));
        Ok(())
    }

    struct CountingLiveClockView {
        layouts: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl super::DocumentView for CountingLiveClockView {
        fn viewport(&self) -> (f64, f64) {
            (800.0, 600.0)
        }
        fn samples_live_animation_clock(&self) -> bool {
            true
        }
        fn styles(
            &self,
            document: &super::Document,
        ) -> Result<ae_render_tree::StyleMap, super::DomHostError> {
            self.styles_with_cssom(
                document,
                &std::collections::HashMap::new(),
                &std::collections::HashMap::new(),
            )
        }
        fn styles_with_cssom(
            &self,
            document: &super::Document,
            sheet_overrides: &std::collections::HashMap<super::NodeSlot, String>,
            adopted_sheets: &super::AdoptedSheetMap,
        ) -> Result<ae_render_tree::StyleMap, super::DomHostError> {
            let mut loader = super::stylesheets::NoLoader;
            let collected = super::stylesheets::collect_stylesheets_with_overrides(
                document,
                &mut loader,
                sheet_overrides,
            )
            .map_err(super::dom_host_error)?;
            let media = ae_css::media::MediaEnvironment::default();
            let mut sheets = collected.sheets_matching(&media);
            if let Some(adopted) = adopted_sheets.get(&None) {
                sheets.extend(adopted.iter().cloned());
            }
            let shadow_sheets = collected.shadow_sheets_matching(&media);
            ae_render_tree::RenderTree::build_scoped_with_options(
                document,
                &sheets,
                &shadow_sheets,
                &media,
                ae_render_tree::ScopedBuildOptions {
                    animation_time_ms: document.transition_time_ms(),
                    ..ae_render_tree::ScopedBuildOptions::default()
                },
            )
            .map_err(super::dom_host_error)
        }
        fn layout(
            &self,
            document: &super::Document,
        ) -> Result<(ae_render_tree::StyleMap, ae_layout::Fragment), super::DomHostError> {
            self.layout_with_cssom(
                document,
                &std::collections::HashMap::new(),
                &std::collections::HashMap::new(),
            )
        }
        fn layout_with_cssom(
            &self,
            document: &super::Document,
            sheet_overrides: &std::collections::HashMap<super::NodeSlot, String>,
            adopted_sheets: &super::AdoptedSheetMap,
        ) -> Result<(ae_render_tree::StyleMap, ae_layout::Fragment), super::DomHostError> {
            self.layout_with_cssom_classified(document, sheet_overrides, adopted_sheets)
                .map(|(styles, fragment, _)| (styles, fragment))
        }
        fn layout_with_cssom_classified(
            &self,
            document: &super::Document,
            sheet_overrides: &std::collections::HashMap<super::NodeSlot, String>,
            adopted_sheets: &super::AdoptedSheetMap,
        ) -> Result<
            (
                ae_render_tree::StyleMap,
                ae_layout::Fragment,
                super::AnimationLayoutImpact,
            ),
            super::DomHostError,
        > {
            self.layouts.set(self.layouts.get() + 1);
            let mut loader = super::stylesheets::NoLoader;
            let collected = super::stylesheets::collect_stylesheets_with_overrides(
                document,
                &mut loader,
                sheet_overrides,
            )
            .map_err(super::dom_host_error)?;
            let media = ae_css::media::MediaEnvironment::default();
            let mut sheets = collected.sheets_matching(&media);
            if let Some(adopted) = adopted_sheets.get(&None) {
                sheets.extend(adopted.iter().cloned());
            }
            let shadow_sheets = collected.shadow_sheets_matching(&media);
            let styles = ae_render_tree::RenderTree::build_scoped_with_options(
                document,
                &sheets,
                &shadow_sheets,
                &media,
                ae_render_tree::ScopedBuildOptions {
                    animation_time_ms: document.transition_time_ms(),
                    ..ae_render_tree::ScopedBuildOptions::default()
                },
            )
            .map_err(super::dom_host_error)?;
            let impact = super::classify_animation_layout_impact(&styles, &sheets, &shadow_sheets);
            let fonts = std::sync::Arc::new(
                ae_text::FontSet::builtin()
                    .map_err(|e| super::DomHostError::Host(e.to_string()))?,
            );
            let arena = super::layout_tree::LayoutArena::build(document, &styles, fonts)
                .map_err(|e| super::DomHostError::Host(e.to_string()))?;
            let laid = arena
                .layout(&ae_layout::ConstraintSpace::horizontal(800.0))
                .map_err(|e| super::DomHostError::Host(e.to_string()))?;
            Ok((styles, laid.fragment_tree.root, impact))
        }
    }

    /// Spec: CSS Animations 1 §3 / Intersection Observer §2.4 / Resize Observer
    /// §3.4. An opacity-only infinite `@keyframes` animation must not bust
    /// `cached_layout` or `layout_revision()` across animation frames, while
    /// `getComputedStyle` still reflects the live animated opacity.
    #[test]
    fn opacity_only_css_animation_reuses_cached_layout_across_observer_ticks() -> TestResult {
        use std::cell::Cell;
        use std::rc::Rc;

        let layouts = Rc::new(Cell::new(0));
        let mut window = crate::WindowProxy::new()?;
        window.install_dom_with_view(Rc::new(CountingLiveClockView {
            layouts: Rc::clone(&layouts),
        }))?;
        window.set_document_html(
            "<!doctype html><head><style>
             @keyframes pulse { from { opacity: 0.2; } to { opacity: 1; } }
             #box { width: 80px; height: 40px; animation: pulse 100ms linear infinite; }
             </style></head><body><div id='box'></div></body>",
        )?;
        let _ = check(
            &mut window,
            "var b = document.getElementById('box');
             new IntersectionObserver(function(){}).observe(b);
             new ResizeObserver(function(){}).observe(b);",
        )?;
        for step in 0..8 {
            if let Some(doc) = window.document() {
                doc.set_transition_time_ms(f64::from(step) * 20.0);
            }
            window.pump_animation_frames()?;
        }
        assert_eq!(
            layouts.get(),
            1,
            "opacity-only infinite @keyframes must not rebuild layout across observer ticks"
        );
        // `getComputedStyle` still samples live opacity at the document clock.
        if let Some(doc) = window.document() {
            doc.set_transition_time_ms(0.0);
        }
        let initial_opacity: f64 = check(
            &mut window,
            "getComputedStyle(document.getElementById('box')).opacity",
        )?
        .parse()
        .map_err(|e: std::num::ParseFloatError| {
            crate::RuntimeError::Realm(ae_js_vm::VmError::Host(e.to_string()))
        })?;
        if let Some(doc) = window.document() {
            doc.set_transition_time_ms(50.0);
        }
        let midpoint_opacity: f64 = check(
            &mut window,
            "getComputedStyle(document.getElementById('box')).opacity",
        )?
        .parse()
        .map_err(|e: std::num::ParseFloatError| {
            crate::RuntimeError::Realm(ae_js_vm::VmError::Host(e.to_string()))
        })?;
        assert!(
            (midpoint_opacity - initial_opacity).abs() > 0.2,
            "getComputedStyle must reflect live animated opacity ({initial_opacity} -> {midpoint_opacity})"
        );
        Ok(())
    }

    /// Spec: CSS Animations 1 §3 / CSSOM View §6. A compositor-only `transform`
    /// `@keyframes` animation reuses the cached fragment tree and resamples the
    /// live transform in O(1) identically to a cold cascade.
    #[test]
    fn compositor_transform_css_animation_reuses_fragment_and_resamples_live() -> TestResult {
        use std::cell::Cell;
        use std::rc::Rc;

        let html = "<!doctype html><head><style>
             body { margin: 0; }
             @keyframes slide { from { transform: translateX(0px); } to { transform: translateX(100px); } }
             #mover { width: 40px; height: 40px; animation: slide 100ms linear infinite; }
             </style></head><body><div id='mover'></div></body>";
        let tf_layouts = Rc::new(Cell::new(0));
        let mut tf_window = crate::WindowProxy::new()?;
        tf_window.install_dom_with_view(Rc::new(CountingLiveClockView {
            layouts: Rc::clone(&tf_layouts),
        }))?;
        tf_window.set_document_html(html)?;
        if let Some(doc) = tf_window.document() {
            doc.set_transition_time_ms(0.0);
        }
        let initial_left: f64 = check(
            &mut tf_window,
            "String(document.getElementById('mover').getBoundingClientRect().left)",
        )?
        .parse()
        .map_err(|e: std::num::ParseFloatError| {
            crate::RuntimeError::Realm(ae_js_vm::VmError::Host(e.to_string()))
        })?;
        if let Some(doc) = tf_window.document() {
            doc.set_transition_time_ms(50.0);
        }
        let midpoint_left: f64 = check(
            &mut tf_window,
            "String(document.getElementById('mover').getBoundingClientRect().left)",
        )?
        .parse()
        .map_err(|e: std::num::ParseFloatError| {
            crate::RuntimeError::Realm(ae_js_vm::VmError::Host(e.to_string()))
        })?;
        assert_eq!(
            tf_layouts.get(),
            1,
            "compositor-only transform animation must reuse cached Fragment without full layout"
        );
        let mut cold_window = crate::WindowProxy::new()?;
        cold_window.install_dom_with_view(Rc::new(CountingLiveClockView {
            layouts: Rc::new(Cell::new(0)),
        }))?;
        cold_window.set_document_html(html)?;
        if let Some(doc) = cold_window.document() {
            doc.set_transition_time_ms(50.0);
        }
        let cold_left: f64 = check(
            &mut cold_window,
            "String(document.getElementById('mover').getBoundingClientRect().left)",
        )?
        .parse()
        .map_err(|e: std::num::ParseFloatError| {
            crate::RuntimeError::Realm(ae_js_vm::VmError::Host(e.to_string()))
        })?;
        assert!(
            midpoint_left > initial_left && (midpoint_left - cold_left).abs() < 1e-6,
            "getBoundingClientRect must resample live transform identically to cold layout ({initial_left} -> {midpoint_left}, cold={cold_left})"
        );
        Ok(())
    }
}
