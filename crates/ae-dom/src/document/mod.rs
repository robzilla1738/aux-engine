//! Structure-of-arrays document keyed by [`ae_base::NodeSlot`].
//!
//! Spec: WHATWG DOM §4.2 (pre-insert, insert, remove), §4.8 (attach a shadow root),
//! SPEC §9 (one `GC` cell per node, slot returned when the cell is swept).

use crate::attrs::{AttrList, AttrStore};
use crate::error::DomError;
use crate::name::{
    ascii_lowercase, valid_attribute_local_name, valid_custom_element_name,
    valid_element_local_name, valid_namespace_prefix, valid_shadow_host_name,
};
use crate::storage::{AtomInterner, DomIndexes, InternedStr};
use crate::types::{CustomElementState, ReactionJob, ShadowOptions};
use ae_base::{NodeSlot, SlotAllocator};
use ae_gc::{DomNodeCell, GcConfig, GcHeap, Root};
use ae_html::{Namespace, ShadowRootMode, SlotAssignmentMode};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

mod mutations;
mod tree;

use self::mutations::{embedder_cage, normalize_namespace, validate_qualified_name};
use self::tree::is_geometry_invariant_transition_property;

/// The XML namespace, XML Names §3 and WHATWG DOM §1.4.
const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";

/// The XMLNS namespace, XML Names §3 and WHATWG DOM §1.4.
const XMLNS_NAMESPACE: &str = "http://www.w3.org/2000/xmlns/";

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
    /// A processing instruction. Target stored in [`Columns::local_name`], data in [`Columns::comment`].
    ProcessingInstruction,
    /// A comment. Character data stored in [`Columns::comment`].
    Comment,
    /// A document type. Name, public ID, and system ID stored in [`Columns::doctype`].
    DocumentType,
    /// A document fragment.
    DocumentFragment,
    /// A shadow root. Its parent link stays null; [`Columns::host`] points at the host.
    ShadowRoot,
}

/// Immutable [`NodeKind::DocumentType`] payload.
///
/// Spec: WHATWG DOM §4.6. `name`, `public_id`, and `system_id` keep the ae-html
/// `DoctypeData` field names. The DOM model has no absent values here: a doctype
/// created without a public or system identifier reports the empty string, which
/// is also what HTML serialization reads as "no identifier".
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DocumentTypeData {
    pub(crate) name: String,
    pub(crate) public_id: String,
    pub(crate) system_id: String,
}

/// A validated namespaced attribute value that is not attached to an element.
///
/// Spec: WHATWG DOM §4.9 (`createAttributeNS`, `getAttributeNames`, and the
/// `Attr` interface's reflection members). [`Document::create_attribute_ns`]
/// builds one from script input; [`Document::attribute_pairs_ns`] returns the
/// attached attributes in this shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeValue {
    /// Qualified name: `prefix:local` when a prefix is present.
    pub name: String,
    /// Local name after the first colon, or the whole qualified name.
    pub local_name: String,
    /// Namespace URI, or `None` for the null namespace.
    pub namespace: Option<String>,
    /// Namespace prefix, or `None` when the attribute has no prefix.
    pub prefix: Option<String>,
    /// Attribute value.
    pub value: String,
}

impl AttributeValue {
    /// Builds a detached validated attribute value from parts.
    pub(crate) fn from_parts(
        namespace: Option<String>,
        prefix: Option<String>,
        local_name: String,
        value: String,
    ) -> Self {
        let name = match &prefix {
            Some(prefix) => format!("{prefix}:{local_name}"),
            None => local_name.clone(),
        };
        Self {
            name,
            local_name,
            namespace,
            prefix,
            value,
        }
    }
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
    /// Namespace URI for elements outside the [`Namespace`] fast path, or for
    /// elements in the null namespace. `None` together with a `None`
    /// [`Self::namespace`] row is the null namespace.
    pub(crate) namespace_uri: Vec<Option<String>>,
    /// Element namespace prefix, if the qualified name carried one.
    pub(crate) prefix: Vec<Option<String>>,
    pub(crate) local_name: Vec<Option<String>>,
    /// Interned local-name atom matching [`Self::local_name`].
    pub(crate) local_name_atom: Vec<Option<InternedStr>>,
    /// Interned ASCII-lowercased local-name atom for `by_tag` indexing.
    pub(crate) local_name_lower_atom: Vec<Option<InternedStr>>,
    pub(crate) text: Vec<Option<String>>,
    /// Whether a `Text` row is really a `CDATASection` (WHATWG DOM §4.11). The
    /// node kind stays `Text` because every character-data rule applies unchanged;
    /// only `nodeType`, `nodeName`, equality, cloning, and XML serialization differ.
    pub(crate) cdata: Vec<bool>,
    pub(crate) comment: Vec<Option<String>>,
    pub(crate) doctype: Vec<Option<DocumentTypeData>>,
    /// Shared immutable attribute list (`None` when the element has no attributes).
    pub(crate) attrs: Vec<Option<Arc<AttrList>>>,
    /// Inert `DocumentFragment` holding an HTML `<template>` element's contents.
    pub(crate) template: Vec<Option<NodeSlot>>,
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
            namespace_uri: Vec::new(),
            prefix: Vec::new(),
            local_name: Vec::new(),
            local_name_atom: Vec::new(),
            local_name_lower_atom: Vec::new(),
            text: Vec::new(),
            cdata: Vec::new(),
            comment: Vec::new(),
            doctype: Vec::new(),
            attrs: Vec::new(),
            template: Vec::new(),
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
        self.namespace_uri.extend(std::iter::repeat_n(None, extra));
        self.prefix.extend(std::iter::repeat_n(None, extra));
        self.local_name.extend(std::iter::repeat_n(None, extra));
        self.local_name_atom
            .extend(std::iter::repeat_n(None, extra));
        self.local_name_lower_atom
            .extend(std::iter::repeat_n(None, extra));
        self.text.extend(std::iter::repeat_n(None, extra));
        self.cdata.extend(std::iter::repeat_n(false, extra));
        self.comment.extend(std::iter::repeat_n(None, extra));
        self.doctype.extend(std::iter::repeat_n(None, extra));
        self.attrs.extend(std::iter::repeat_n(None, extra));
        self.template.extend(std::iter::repeat_n(None, extra));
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

/// `(begin, end)` instance times per animation element, in timeline ms.
type SmilInstanceTimes = std::collections::HashMap<NodeSlot, (Vec<f64>, Vec<f64>)>;

/// One HTML document.
///
/// The tree is pinned `SoA` columns. Each live node has one [`DomNodeCell`] rooted for
/// the document's lifetime, so a get clones that root instead of allocating another cell.
///
/// Shadow trees are separate from the light DOM, including declarative roots.
/// Popover showing does not move focus. Dialog focusing writes [`Self::focused_element`].
/// Form control state, live ranges, and the document selection live beside the tree.
#[derive(Debug)]
pub struct Document {
    slots: Arc<Mutex<SlotAllocator>>,
    heap: GcHeap,
    pub(crate) quirks_mode: ae_html::QuirksMode,
    /// The document's content type. Only the two HTML types (`text/html` and
    /// `application/xhtml+xml`) allow `createCDATASection` to succeed.
    ///
    /// Spec: WHATWG DOM §4.5 (`contentType`), §4.11 (`createCDATASection`).
    content_type: String,
    /// The document's URL. Embedder state: this crate has no browsing context.
    url: Option<ae_url::Url>,
    pub(crate) columns: Columns,
    pub(crate) atoms: AtomInterner,
    pub(crate) attr_store: AttrStore,
    pub(crate) indexes: DomIndexes,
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
    /// Whether the current focus was established by a keyboard-style
    /// interaction, so `:focus-visible` may match (Selectors 4 §8.2).
    pub(crate) focus_visible: bool,
    pub(crate) user_activation: bool,
    pub(crate) page_clipboard: String,
    pub(crate) drag: Option<crate::editing::DragState>,
    pub(crate) find_matches: Vec<crate::editing::Range>,
    pub(crate) find_active: Option<u32>,
    pub(crate) find_tasks: Vec<NodeSlot>,
    /// CSSOM disabled flags are independent of author-visible attributes.
    disabled_sheets: HashSet<NodeSlot>,
    /// Current Web Animations marker-image sample, independent of attributes and cloning.
    animated_list_images: std::collections::HashMap<NodeSlot, String>,
    /// Current Web Animations display sample, independent of attributes and cloning.
    animated_displays: std::collections::HashMap<NodeSlot, String>,
    /// Persistent CSS Transitions state per element; see [`ElementTransitions`].
    transition_states: std::cell::RefCell<std::collections::HashMap<NodeSlot, ElementTransitions>>,
    /// Host-driven transition clock in milliseconds; `None` until a host sets it,
    /// in which case [`Document::transition_time_ms`] reports milliseconds since
    /// document creation. Interior mutability because style resolution borrows
    /// the document immutably while hosts drive the clock from the event loop.
    ///
    /// Spec: CSS Transitions 2 §2.3 (transitions are timed by the document timeline).
    transition_clock_ms: std::cell::Cell<Option<f64>>,
    /// Document creation instant backing the default transition clock.
    transition_epoch: std::time::Instant,
    /// Last rendered viewport size `(width, height)` in CSS pixels, used for
    /// offscreen infinite CSS animation event throttling (Web Animations 1 §4.8).
    animation_viewport: std::cell::Cell<Option<(f64, f64)>>,
    /// Offset added to the shared document (transition) clock to obtain the
    /// running SMIL timeline, in milliseconds. A seek sets it to
    /// `target - transition_time_ms()`, so later samples continue advancing
    /// with the document clock (SVG 2 / SMIL Animation: one timeline).
    smil_offset_ms: std::cell::Cell<f64>,
    /// Time frozen while `pauseAnimations` is active; `None` while running.
    /// Resuming converts the frozen instant into a new [`Self::smil_offset_ms`]
    /// so paused time never jumps the SMIL clock forward.
    smil_paused_clock_ms: std::cell::Cell<Option<f64>>,
    /// `beginElementAt`/`endElementAt` instance times per animation element,
    /// in document-timeline milliseconds (SMIL Animation §3.7.1).
    smil_instances: std::cell::RefCell<SmilInstanceTimes>,
    /// `pauseAnimations` state (SVG 2 `SVGSVGElement` interface).
    smil_paused: std::cell::Cell<bool>,
    /// Whether a `setCurrentTime` seek or `pauseAnimations` call has changed
    /// the SMIL timeline's mapping onto the document clock.
    smil_overridden: std::cell::Cell<bool>,
    /// Monotonic revision bumped whenever a script changes SMIL timeline state
    /// (seek, pause/resume, or `beginElementAt`/`endElementAt`) so interactive
    /// hosts can invalidate cached frames even when the document clock stands
    /// still.
    smil_revision: std::cell::Cell<u64>,
    /// When `true`, [`Document::with_transitions_mut`] evaluates against a
    /// scratch record instead of mutating [`Self::transition_states`] (used
    /// when a partial stylesheet-less cascade queries layout without external
    /// `<link>` sheets so it cannot corrupt real transitions/animations).
    suppress_transition_mutations: std::cell::Cell<bool>,
    /// Canvas 2D bitmaps keyed by the element that owns them.
    pub(crate) canvas_bitmaps: std::collections::HashMap<NodeSlot, crate::canvas::CanvasBitmap>,
    /// Monotonic revision bumped on every `<canvas>` bitmap mutation.
    pub(crate) canvas_revision: u64,
    /// Per-slot monotonic revision bumped when that `<canvas>` bitmap changes.
    pub(crate) canvas_slot_revisions: std::collections::HashMap<NodeSlot, u64>,
    /// Explicit `HTMLSlotElement.assign(...nodes)` lists keyed by slot element.
    pub(crate) manual_slot_assignments: std::collections::HashMap<NodeSlot, Vec<NodeSlot>>,
    /// Deepest element under the pointer for CSS `:hover` matching.
    hovered_element: Option<NodeSlot>,
    /// Document cookie store (`document.cookie`, HTML §3.1.3 / RFC 6265).
    cookies: Vec<(String, String)>,
    /// `Some(log)` while recording typed [`crate::DomDelta`] entries for
    /// incremental style, layout, and accessibility consumers; `None` when disabled.
    deltas: Option<Vec<crate::DomDelta>>,
    /// Bounded, non-draining copy of recorded deltas for live consumers that
    /// need independent cursors (render style reuse, scroll/layout caches).
    /// `delta_history_base` is the sequence number of `delta_history[0]`;
    /// entries always form a contiguous tail of the document's delta sequence.
    delta_history: Vec<crate::DomDelta>,
    delta_history_base: u64,
    root_node: NodeSlot,
    wrappers: Vec<Option<Root<DomNodeCell<()>>>>,
}

impl Document {
    /// Enables or disables recording of typed [`crate::DomDelta`] entries.
    ///
    /// Disabling discards the bounded render history and advances its sequence
    /// base so listeners holding an older [`Self::delta_cursor`] fall back to a
    /// full rebuild instead of observing a gap.
    pub fn set_delta_recording(&mut self, enabled: bool) {
        if enabled {
            if self.deltas.is_none() {
                self.deltas = Some(Vec::new());
            }
        } else if self.deltas.take().is_some() {
            let end = self
                .delta_history_base
                .saturating_add(u64::try_from(self.delta_history.len()).unwrap_or(u64::MAX));
            self.delta_history.clear();
            self.delta_history_base = end.saturating_add(1);
        }
    }

    /// Cursor marking the end of the currently recorded delta history.
    ///
    /// Returns the next sequence number a listener should pass to
    /// [`Self::deltas_since`], or `None` while delta recording is disabled.
    #[must_use]
    pub fn delta_cursor(&self) -> Option<u64> {
        self.deltas.is_some().then(|| {
            self.delta_history_base
                .saturating_add(u64::try_from(self.delta_history.len()).unwrap_or(u64::MAX))
        })
    }

    /// Returns the contiguous deltas recorded since `cursor`, or `None` when
    /// recording is disabled or `cursor` is older than the retained history
    /// window (the caller must rebuild from the live tree).
    #[must_use]
    pub fn deltas_since(&self, cursor: u64) -> Option<&[crate::DomDelta]> {
        self.deltas.as_ref()?;
        let end = self
            .delta_history_base
            .saturating_add(u64::try_from(self.delta_history.len()).unwrap_or(u64::MAX));
        if cursor < self.delta_history_base || cursor > end {
            return None;
        }
        let offset = usize::try_from(cursor - self.delta_history_base).ok()?;
        self.delta_history.get(offset..)
    }

    /// Whether typed mutation delta recording is currently enabled.
    #[must_use]
    pub const fn delta_recording(&self) -> bool {
        self.deltas.is_some()
    }

    /// Whether one or more recorded deltas await draining.
    #[must_use]
    pub fn has_pending_deltas(&self) -> bool {
        self.deltas.as_ref().is_some_and(|log| !log.is_empty())
    }

    /// Drains all recorded [`crate::DomDelta`] entries in emission order.
    pub fn take_deltas(&mut self) -> Vec<crate::DomDelta> {
        let Some(log) = &mut self.deltas else {
            return Vec::new();
        };
        if log.is_empty() {
            return Vec::new();
        }
        std::mem::take(log)
    }

    /// Appends `delta` when delta recording is active.
    pub(crate) fn record_delta(&mut self, delta: crate::DomDelta) {
        const MAX_RETAINED_DELTAS: usize = 4096;
        const DROP_BATCH: usize = MAX_RETAINED_DELTAS / 2;
        let Some(log) = &mut self.deltas else {
            return;
        };
        if self.delta_history.len() >= MAX_RETAINED_DELTAS {
            self.delta_history.drain(..DROP_BATCH);
            self.delta_history_base = self.delta_history_base.saturating_add(DROP_BATCH as u64);
        }
        self.delta_history.push(delta.clone());
        log.push(delta);
    }

    /// Reconstructs the live [`NodeSlot`] for `index` from the generation column.
    pub(crate) fn delta_slot_at(&self, index: usize) -> Option<NodeSlot> {
        let generation = *self.columns.generation.get(index)?;
        let raw = u32::try_from(index).ok()?;
        Some(NodeSlot::new(raw, generation))
    }
}

/// Per-element CSS Transitions state for the `display` and `opacity` longhands.
///
/// Spec: CSS Transitions 2 §§2–3. Transitions are inherently stateful: the
/// before-change value, endpoints, and start time must survive across style
/// computations. The state lives on the document because elements do — the
/// spec models transitions as element-associated animation state. Evaluation
/// (diffing, easing, interpolation) is the style engine's job; this is only
/// the persistent record. Stored behind [`RefCell`](std::cell::RefCell) because
/// style resolution borrows the document immutably while the transition diff
/// updates state.
#[derive(Debug, Clone, Default)]
pub struct ElementTransitions {
    /// Last computed natural (non-transitioned) display, the before-change baseline.
    pub natural_display: Option<String>,
    /// The running display transition, if any.
    pub active: Option<ActiveDisplayTransition>,
    /// Last computed natural (non-transitioned) opacity, the before-change baseline.
    pub natural_opacity: Option<f64>,
    /// The running opacity transition, if any.
    pub active_opacity: Option<ActiveOpacityTransition>,
    /// Last computed natural values for non-opacity/non-display properties.
    pub natural_properties: std::sync::Arc<std::collections::HashMap<String, String>>,
    /// Running non-opacity/non-display property transitions keyed by canonical longhand.
    pub active_properties: std::collections::HashMap<String, ActivePropertyTransition>,
    /// Completed transitions awaiting `transitionend` dispatch, in completion order.
    pub pending_events: Vec<PendingTransitionEnd>,
    /// Queued `transitionrun`, `transitionstart`, and `transitioncancel` events.
    pub pending_transition_lifecycle: Vec<PendingTransitionLifecycle>,
    /// Running CSS `@keyframes` animations keyed by animation name.
    pub active_animations: std::collections::HashMap<String, ActiveCssAnimation>,
    /// Queued CSS `@keyframes` animation events awaiting host dispatch.
    pub pending_animation_events: Vec<PendingAnimationEvent>,
    /// Last laid-out document-space bounding box `(x0, y0, x1, y1)` in CSS
    /// pixels for non-fixed, non-sticky elements, used to throttle offscreen
    /// infinite CSS `@keyframes` iteration events (Web Animations 1 §4.8).
    /// `None` when not yet laid out or positioned `fixed`/`sticky`.
    pub layout_bounds: Option<(f64, f64, f64, f64)>,
}

/// Document-space axis-aligned bounding box `(x0, y0, x1, y1)` in CSS pixels
/// used for offscreen infinite CSS animation throttling (Web Animations 1 §4.8).
pub type AnimationBounds = (f64, f64, f64, f64);

/// RAII guard returned by [`Document::suppress_transition_state_updates`] that
/// restores transition-state writes on drop.
#[derive(Debug)]
pub struct TransitionMutationGuard<'a> {
    doc: &'a Document,
    previous: bool,
}

impl Drop for TransitionMutationGuard<'_> {
    fn drop(&mut self) {
        self.doc.suppress_transition_mutations.set(self.previous);
    }
}

/// One running generic CSS property transition record (CSS Transitions 2 §2.4).
#[derive(Debug, Clone)]
pub struct ActivePropertyTransition {
    /// Serialized before-change value.
    pub from: String,
    /// Serialized after-change value.
    pub to: String,
    /// Transition start time in milliseconds on the document transition clock.
    pub start_ms: f64,
    /// `transition-duration` in milliseconds (positive).
    pub duration_ms: f64,
    /// `transition-delay` in milliseconds.
    pub delay_ms: f64,
}

impl ActivePropertyTransition {
    /// Whether this transition is still within its active phase at `now`.
    ///
    /// Spec: CSS Transitions 2 §2.3–§2.4.
    #[must_use]
    pub fn is_running_at(&self, now: f64) -> bool {
        (now - self.start_ms) - self.delay_ms < self.duration_ms
    }
}

/// One running CSS `@keyframes` animation lifecycle record (CSS Animations 1 §4.2).
#[derive(Debug, Clone)]
pub struct ActiveCssAnimation {
    /// Transition-clock timestamp when the animation became attached.
    pub start_ms: f64,
    /// Document time when playback was paused, if any.
    pub paused_at_ms: Option<f64>,
    /// `animation-duration` in milliseconds.
    pub duration_ms: f64,
    /// `animation-delay` in milliseconds.
    pub delay_ms: f64,
    /// Iteration count (`f64::INFINITY` for `infinite`).
    pub iterations: f64,
    /// Whether `animationstart` has already been queued.
    pub started: bool,
    /// Highest 0-based iteration index already reported.
    pub last_iteration: u64,
    /// Whether `animationend` has already been queued.
    pub finished: bool,
}

impl ActiveCssAnimation {
    /// Spec: CSS Animations 1 §4.2 / Web Animations 1 §3.8.2. Active duration
    /// in milliseconds (`f64::INFINITY` for infinite iterations, `0.0` for
    /// non-positive duration or iteration count).
    #[must_use]
    pub fn active_duration_ms(&self) -> f64 {
        if self.duration_ms <= 0.0 || self.iterations <= 0.0 {
            0.0
        } else if self.iterations.is_infinite() {
            f64::INFINITY
        } else {
            self.duration_ms * self.iterations
        }
    }

    /// Whether this animation is still actively running at `now` on the
    /// document timeline (neither finished, nor paused, nor past the end of
    /// its finite active phase).
    ///
    /// Spec: CSS Animations 1 §4.2 / Web Animations 1 §3.5.3 (after phase).
    #[must_use]
    pub fn is_running_at(&self, now: f64) -> bool {
        if self.finished || self.paused_at_ms.is_some() {
            return false;
        }
        let active_duration = self.active_duration_ms();
        if active_duration.is_infinite() {
            return true;
        }
        let elapsed = (now - self.start_ms) - self.delay_ms;
        elapsed < active_duration
    }

    /// Earliest document-timeline timestamp (in milliseconds) at which this
    /// animation next produces an `animationstart`, `animationiteration`, or
    /// `animationend` lifecycle event, or `None` when finished or paused.
    ///
    /// Spec: CSS Animations 1 §4.2.
    #[must_use]
    pub fn next_event_deadline_ms(&self) -> Option<f64> {
        if self.finished || self.paused_at_ms.is_some() {
            return None;
        }
        let active_duration = self.active_duration_ms();
        let start_boundary = self.start_ms + self.delay_ms;
        if !self.started {
            return start_boundary.is_finite().then_some(start_boundary);
        }
        if active_duration.is_infinite() {
            if self.duration_ms > 0.0 {
                #[allow(clippy::cast_precision_loss)]
                let next_iter = start_boundary
                    + (self.last_iteration.saturating_add(1) as f64) * self.duration_ms;
                return next_iter.is_finite().then_some(next_iter);
            }
            return None;
        }
        let end_boundary = start_boundary + active_duration;
        if self.duration_ms > 0.0 {
            #[allow(clippy::cast_precision_loss)]
            let next_iter =
                start_boundary + (self.last_iteration.saturating_add(1) as f64) * self.duration_ms;
            if next_iter < end_boundary && next_iter.is_finite() {
                return Some(next_iter);
            }
        }
        end_boundary.is_finite().then_some(end_boundary)
    }

    /// Spec: CSS Animations 1 §4.2. Sample the timeline independently of style changes.
    fn sample(&mut self, now: f64, name: &str, events: &mut Vec<PendingAnimationEvent>) {
        if self.finished || self.paused_at_ms.is_some() {
            return;
        }
        let elapsed = (now - self.start_ms) - self.delay_ms;
        let active_duration = self.active_duration_ms();
        if elapsed >= 0.0 {
            if !self.started {
                self.started = true;
                let start_elapsed_ms = (-self.delay_ms).max(0.0).min(active_duration);
                events.push(PendingAnimationEvent {
                    kind: AnimationEventKind::Start,
                    animation_name: name.to_owned(),
                    elapsed_seconds: if start_elapsed_ms.is_finite() {
                        start_elapsed_ms / 1000.0
                    } else {
                        0.0
                    },
                    pseudo_element: String::new(),
                });
                if self.duration_ms > 0.0 && elapsed < active_duration {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    {
                        self.last_iteration = (elapsed / self.duration_ms).floor() as u64;
                    }
                }
            } else if self.duration_ms > 0.0 && elapsed < active_duration {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let current_iter = (elapsed / self.duration_ms).floor() as u64;
                if current_iter > self.last_iteration {
                    self.last_iteration = current_iter;
                    #[allow(clippy::cast_precision_loss)]
                    let iter_elapsed = (current_iter as f64 * self.duration_ms) / 1000.0;
                    events.push(PendingAnimationEvent {
                        kind: AnimationEventKind::Iteration,
                        animation_name: name.to_owned(),
                        elapsed_seconds: iter_elapsed,
                        pseudo_element: String::new(),
                    });
                }
            }
            if elapsed >= active_duration {
                self.finished = true;
                events.push(PendingAnimationEvent {
                    kind: AnimationEventKind::End,
                    animation_name: name.to_owned(),
                    elapsed_seconds: if active_duration.is_finite() {
                        active_duration / 1000.0
                    } else {
                        0.0
                    },
                    pseudo_element: String::new(),
                });
            }
        }
    }
}

/// CSS `@keyframes` animation event kind (CSS Animations 1 §4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationEventKind {
    /// `animationstart`.
    Start,
    /// `animationiteration`.
    Iteration,
    /// `animationend`.
    End,
    /// `animationcancel`.
    Cancel,
}

impl AnimationEventKind {
    /// Standard DOM event type string.
    #[must_use]
    pub const fn type_name(self) -> &'static str {
        match self {
            Self::Start => "animationstart",
            Self::Iteration => "animationiteration",
            Self::End => "animationend",
            Self::Cancel => "animationcancel",
        }
    }
}

/// One queued CSS `@keyframes` animation event (CSS Animations 1 §4.2).
#[derive(Debug, Clone, PartialEq)]
pub struct PendingAnimationEvent {
    /// Event kind.
    pub kind: AnimationEventKind,
    /// Resolved `@keyframes` name.
    pub animation_name: String,
    /// Elapsed active time in seconds.
    pub elapsed_seconds: f64,
    /// Pseudo-element selector, empty for element animations.
    pub pseudo_element: String,
}

/// One running `opacity` transition record.
///
/// Spec: CSS Transitions 2 §2.4. Parameters are captured when the transition
/// starts on the document timeline; only a change of the after-change end
/// value interrupts it. `easing` stores the serialized
/// `transition-timing-function`, re-parsed at evaluation.
#[derive(Debug, Clone)]
pub struct ActiveOpacityTransition {
    /// Before-change opacity in `[0, 1]`.
    pub from: f64,
    /// After-change opacity in `[0, 1]`.
    pub to: f64,
    /// Transition start time in milliseconds on the document transition clock.
    pub start_ms: f64,
    /// `transition-duration` in milliseconds (positive).
    pub duration_ms: f64,
    /// `transition-delay` in milliseconds (negative shifts the active phase earlier).
    pub delay_ms: f64,
    /// Serialized `transition-timing-function`, re-parsed at evaluation.
    pub easing: String,
}

impl ActiveOpacityTransition {
    /// Whether this opacity transition is still within its active phase at `now`.
    ///
    /// Spec: CSS Transitions 2 §2.3–§2.4.
    #[must_use]
    pub fn is_running_at(&self, now: f64) -> bool {
        (now - self.start_ms) - self.delay_ms < self.duration_ms
    }
}

/// One completed transition queued for a `transitionend` event.
///
/// Spec: CSS Transitions 2 §4 — `transitionend` fires at the end of the active
/// phase; `elapsed_seconds` is the active duration (delay excluded), and
/// `pseudo_element` is empty for element transitions.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingTransitionEnd {
    /// Transitioned property name (canonical longhand name).
    pub property: String,
    /// Active-phase duration in seconds, excluding delay.
    pub elapsed_seconds: f64,
    /// Pseudo-element name, empty for element transitions.
    pub pseudo_element: String,
}

/// Lifecycle phase for non-`transitionend` CSS Transition events (CSS Transitions 2 §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionLifecycleKind {
    /// `transitionrun`
    Run,
    /// `transitionstart`
    Start,
    /// `transitioncancel`
    Cancel,
}

impl TransitionLifecycleKind {
    /// Canonical DOM event type string.
    #[must_use]
    pub const fn type_name(self) -> &'static str {
        match self {
            Self::Run => "transitionrun",
            Self::Start => "transitionstart",
            Self::Cancel => "transitioncancel",
        }
    }
}

/// One queued `transitionrun`, `transitionstart`, or `transitioncancel` event.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingTransitionLifecycle {
    /// Lifecycle event kind.
    pub kind: TransitionLifecycleKind,
    /// Transitioned property name.
    pub property: String,
    /// Elapsed active time in seconds.
    pub elapsed_seconds: f64,
    /// Pseudo-element name, empty for element transitions.
    pub pseudo_element: String,
}

/// One running `display` transition record.
///
/// Spec: CSS Transitions 2 §2.4. Parameters are captured when the transition
/// starts; only a change of the after-change end value interrupts it.
#[derive(Debug, Clone)]
pub struct ActiveDisplayTransition {
    /// Before-change display value (canonical keyword string).
    pub from: String,
    /// After-change display value (canonical keyword string).
    pub to: String,
    /// Transition start time on the document's monotonic clock.
    pub start: std::time::Instant,
    /// `transition-duration` in milliseconds.
    pub duration_ms: f64,
    /// `transition-delay` in milliseconds (negative shifts the active phase earlier).
    pub delay_ms: f64,
    /// Serialized `transition-timing-function`, re-parsed at evaluation.
    pub easing: String,
}

impl ActiveDisplayTransition {
    /// Whether this `display` transition is still within its active phase.
    ///
    /// Spec: CSS Transitions 2 §2.4.
    #[must_use]
    pub fn is_running(&self) -> bool {
        (self.start.elapsed().as_secs_f64() * 1000.0) - self.delay_ms < self.duration_ms
    }
}

impl Drop for Document {
    fn drop(&mut self) {
        // Unroot before the heap drops so sweep can return each slot once.
        self.wrappers.clear();
    }
}

/// The DOM name production a qualified name's local part must satisfy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QualifiedNameContext {
    /// `createElementNS`: valid element local name (WHATWG DOM §1.4).
    Element,
    /// `setAttributeNS`/`createAttributeNS`: valid attribute local name.
    Attribute,
}
