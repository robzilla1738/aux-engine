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

pub mod font_faces;
mod hit_test;
pub mod layout_tree;
pub mod paint_scene;
pub mod replaced;
mod selectors;
pub mod style_element;
pub mod stylesheets;
pub mod svg;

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
pub use hit_test::{
    AdoptedSheetMap, AnimationLayoutImpact, DocumentView, FileDocumentView, OfflineView,
    classify_animation_layout_impact,
};
use std::cell::{Cell, Ref, RefCell};
use std::rc::Rc;
use std::sync::Arc;
pub use style_element::{HostElementState, StyleElement};

mod host;
mod host_events;
mod host_nodes;

pub use self::host::*;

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

/// Hit-test boxes built from one layout and the scroll state they were read at.
#[derive(Debug)]
struct HitScene {
    /// Weak, so a replaced layout is not kept alive and its address not reused.
    layout: std::sync::Weak<StyledLayout>,
    scroll: (i32, i32),
    element_scrolls: std::collections::HashMap<NodeSlot, (f32, f32)>,
    scene: Arc<ae_paint::HitTestScene>,
}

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
    /// Monotonic sequence advanced only when a typed [`ae_dom::DomDelta`] affecting
    /// layout/style state is recorded for the primary document.
    delta_seq: u64,
    /// Pending typed mutation deltas awaiting style/layout/accessibility consumers.
    pending_deltas: Vec<ae_dom::DomDelta>,
    /// Monotonic revision bumped on paint-only mutations (e.g. `<canvas>` 2D
    /// draws) that require repaint without invalidating DOM layout caches.
    paint_epoch: u64,
    cached_layout: Option<(LayoutCacheKey, Arc<StyledLayout>)>,
    cached_hit_scene: Option<HitScene>,
    /// Layouts of nested documents, by document index.
    nested_layouts: std::collections::HashMap<usize, (LayoutCacheKey, Arc<StyledLayout>)>,
    /// Classified layout/geometry impact of active `@keyframes` animations for
    /// `(delta_seq, style_epoch)`.
    layout_anim_impact: Option<(u64, u64, AnimationLayoutImpact)>,
    cached_styles: Option<(LayoutCacheKey, Arc<ae_render_tree::StyleMap>)>,
    cached_cssom_styles: Option<(LayoutCacheKey, Arc<ae_render_tree::StyleMap>)>,
    /// Cached first HTML `<base href>` attribute in primary document (`(delta_seq, raw_href)`).
    cached_base_href: Option<(u64, Option<String>)>,
}

pub(crate) type SharedDocumentsRef = Rc<RefCell<SharedDocuments>>;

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

impl SharedDocuments {
    /// Records one typed mutation delta and invalidates only the caches it affects.
    pub(crate) fn record_delta(&mut self, delta: ae_dom::DomDelta) {
        let invalidates_layout = delta.invalidates_layout();
        let invalidates_base_href = delta.invalidates_base_href();
        self.pending_deltas.push(delta);
        if invalidates_layout {
            self.delta_seq = self.delta_seq.wrapping_add(1);
            self.cached_layout = None;
            self.nested_layouts.clear();
            self.cached_styles = None;
            self.cached_cssom_styles = None;
        }
        if invalidates_base_href {
            self.cached_base_href = None;
        }
    }

    /// Advances the paint-only mutation revision for changes (element scroll
    /// offsets, `<canvas>` draws) that require repaint without invalidating
    /// cached DOM layout or style maps.
    pub(crate) fn bump_paint_epoch(&mut self) {
        self.paint_epoch = self.paint_epoch.wrapping_add(1);
    }

    /// Drains any deltas queued directly on the primary [`Document`] into [`Self::pending_deltas`].
    pub(crate) fn sync_deltas(&mut self) {
        let Some(doc_ref) = self.documents.first() else {
            return;
        };
        let Ok(mut doc) = doc_ref.try_borrow_mut() else {
            return;
        };
        let drained = doc.take_deltas();
        drop(doc);
        for delta in drained {
            self.record_delta(delta);
        }
    }

    /// Syncs and drains all pending primary-document deltas in emission order.
    pub(crate) fn take_deltas(&mut self) -> Vec<ae_dom::DomDelta> {
        self.sync_deltas();
        if self.pending_deltas.is_empty() {
            return Vec::new();
        }
        std::mem::take(&mut self.pending_deltas)
    }

    pub(crate) const fn pending_deltas_len(&self) -> usize {
        self.pending_deltas.len()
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
        self.sync_deltas();
        self.pending_deltas.clear();
        self.record_delta(ae_dom::DomDelta::DocumentReplaced);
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
        let old_source = self
            .nested
            .insert((0, host_slot), (source.to_owned(), child_idx))
            .map(|(prev, _)| prev);
        self.sync_deltas();
        self.record_delta(ae_dom::DomDelta::NestedDocumentChanged {
            host: Some(host_slot),
            old_source,
            new_source: Some(source.to_owned()),
        });
        Ok((child_ref, true))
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
        fn layout_in_viewport(
            &self,
            document: &super::Document,
            _viewport: (f64, f64),
            _sheet_overrides: &std::collections::HashMap<super::NodeSlot, String>,
            _adopted_sheets: &super::AdoptedSheetMap,
        ) -> Result<(ae_render_tree::StyleMap, ae_layout::Fragment), super::DomHostError> {
            self.layout(document)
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

    /// The offline view, counting the layouts the bindings ask it for.
    struct CountingFrameView {
        layouts: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl super::DocumentView for CountingFrameView {
        fn viewport(&self) -> (f64, f64) {
            super::OfflineView.viewport()
        }
        fn styles(
            &self,
            document: &super::Document,
        ) -> Result<ae_render_tree::StyleMap, super::DomHostError> {
            super::OfflineView.styles(document)
        }
        fn layout(
            &self,
            document: &super::Document,
        ) -> Result<(ae_render_tree::StyleMap, ae_layout::Fragment), super::DomHostError> {
            self.layouts.set(self.layouts.get() + 1);
            super::OfflineView.layout(document)
        }
        fn layout_in_viewport(
            &self,
            document: &super::Document,
            viewport: (f64, f64),
            sheet_overrides: &std::collections::HashMap<super::NodeSlot, String>,
            adopted_sheets: &super::AdoptedSheetMap,
        ) -> Result<(ae_render_tree::StyleMap, ae_layout::Fragment), super::DomHostError> {
            self.layouts.set(self.layouts.get() + 1);
            super::OfflineView.layout_in_viewport(
                document,
                viewport,
                sheet_overrides,
                adopted_sheets,
            )
        }
    }

    /// Reading box metrics of a nested document lays it out once, and again
    /// only after it or its frame changes.
    #[test]
    fn nested_document_metrics_reuse_the_layout_until_something_changes() -> TestResult {
        let layouts = std::rc::Rc::new(std::cell::Cell::new(0));
        let mut window = crate::WindowProxy::new()?;
        window.install_dom_with_view(std::rc::Rc::new(CountingFrameView {
            layouts: std::rc::Rc::clone(&layouts),
        }))?;
        window.set_document_html("<!doctype html><body></body>")?;
        let _ = check(
            &mut window,
            "var f = document.createElement('iframe');
             f.setAttribute('style', 'border:0;width:100px;height:80px');
             document.body.appendChild(f);
             var d = f.contentDocument;
             for (var i = 0; i < 20; i++) {
                 var p = d.createElement('div');
                 p.style.height = '10px';
                 d.body.appendChild(p);
             }
             var boxes = d.querySelectorAll('div');
             var read = function () {
                 return Array.from(boxes, function (b) { return b.clientWidth; }).join();
             };",
        )?;
        let mut after = |script: &str| -> Result<(String, usize), Box<dyn std::error::Error>> {
            let before = layouts.get();
            let value = check(&mut window, script)?;
            Ok((value, layouts.get() - before))
        };
        // One layout of the page around the frame and one of its document.
        assert_eq!(after("read()")?.1, 2);
        assert_eq!(after("read()")?.1, 0);
        assert_eq!(
            after("boxes[0].style.width = '7px'; boxes[0].clientWidth")?,
            ("7".to_owned(), 1)
        );
        // The nested body keeps its 8px margins inside the 60px frame.
        assert_eq!(
            after("f.style.width = '60px'; boxes[1].clientWidth")?,
            ("44".to_owned(), 2)
        );
        Ok(())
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
        fn layout_in_viewport(
            &self,
            document: &super::Document,
            _viewport: (f64, f64),
            _sheet_overrides: &std::collections::HashMap<super::NodeSlot, String>,
            _adopted_sheets: &super::AdoptedSheetMap,
        ) -> Result<(ae_render_tree::StyleMap, ae_layout::Fragment), super::DomHostError> {
            self.layout(document)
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
        fn layout_in_viewport(
            &self,
            document: &super::Document,
            _viewport: (f64, f64),
            _sheet_overrides: &std::collections::HashMap<super::NodeSlot, String>,
            _adopted_sheets: &super::AdoptedSheetMap,
        ) -> Result<(ae_render_tree::StyleMap, ae_layout::Fragment), super::DomHostError> {
            self.layout(document)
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
