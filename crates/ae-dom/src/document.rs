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
    valid_element_local_name, valid_namespace_prefix, valid_shadow_host_name,
};
use crate::types::{CustomElementState, ReactionJob, ShadowOptions};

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

/// One attribute in an element's attribute list.
///
/// Spec: WHATWG DOM §4.9. Identity is `(namespace, local_name)`, so the same
/// local name can appear twice when the namespaces differ. `name` is the
/// qualified name (`prefix:local`) that `getAttribute`, `hasAttribute`,
/// `removeAttribute`, and serialization compare against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Attr {
    name: String,
    local_name: String,
    namespace: Option<String>,
    prefix: Option<String>,
    value: String,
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

impl Attr {
    /// Builds an attribute from already-validated parts.
    fn new(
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

    fn snapshot(&self) -> AttributeValue {
        AttributeValue {
            name: self.name.clone(),
            local_name: self.local_name.clone(),
            namespace: self.namespace.clone(),
            prefix: self.prefix.clone(),
            value: self.value.clone(),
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
    pub(crate) text: Vec<Option<String>>,
    /// Whether a `Text` row is really a `CDATASection` (WHATWG DOM §4.11). The
    /// node kind stays `Text` because every character-data rule applies unchanged;
    /// only `nodeType`, `nodeName`, equality, cloning, and XML serialization differ.
    pub(crate) cdata: Vec<bool>,
    pub(crate) comment: Vec<Option<String>>,
    pub(crate) doctype: Vec<Option<DocumentTypeData>>,
    pub(crate) attr_start: Vec<u32>,
    pub(crate) attr_count: Vec<u32>,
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
            text: Vec::new(),
            cdata: Vec::new(),
            comment: Vec::new(),
            doctype: Vec::new(),
            attr_start: Vec::new(),
            attr_count: Vec::new(),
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
        self.text.extend(std::iter::repeat_n(None, extra));
        self.cdata.extend(std::iter::repeat_n(false, extra));
        self.comment.extend(std::iter::repeat_n(None, extra));
        self.doctype.extend(std::iter::repeat_n(None, extra));
        self.attr_start.extend(std::iter::repeat_n(0, extra));
        self.attr_count.extend(std::iter::repeat_n(0, extra));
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
    root_node: NodeSlot,
    wrappers: Vec<Option<Root<DomNodeCell<()>>>>,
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

/// Whether a canonical CSS transition property name is strictly
/// geometry-invariant (cannot affect layout boxes, `getBoundingClientRect`,
/// `ResizeObserver`, or `IntersectionObserver`).
fn is_geometry_invariant_transition_property(name: &str) -> bool {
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
            focus_visible: false,
            user_activation: false,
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
            suppress_transition_mutations: std::cell::Cell::new(false),
            canvas_bitmaps: std::collections::HashMap::new(),
            canvas_revision: 0,
            canvas_slot_revisions: std::collections::HashMap::new(),
            manual_slot_assignments: std::collections::HashMap::new(),
            hovered_element: None,
            cookies: Vec::new(),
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
        self.hovered_element = slot;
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
        self.columns.namespace_uri[index] = namespace_uri;
        self.columns.prefix[index] = prefix;
        self.columns.local_name[index] = Some(local.to_owned());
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
        let slot = self.create_node(NodeKind::Text)?;
        let index = self.must(slot)?;
        self.columns.text[index] = Some(data.to_owned());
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
    fn create_cdata_section_raw(&mut self, data: &str) -> Result<NodeSlot, DomError> {
        let slot = self.create_text(data)?;
        let index = self.must(slot)?;
        self.columns.cdata[index] = true;
        Ok(slot)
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
        self.create_node(NodeKind::DocumentFragment)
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
        match self.columns.kind[index] {
            NodeKind::Text => self.columns.text[index] = Some(data),
            NodeKind::Comment | NodeKind::ProcessingInstruction => {
                self.columns.comment[index] = Some(data);
            }
            _ => return Err(DomError::TypeMismatch),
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
        let located = self.locate_attribute_by_qualified_name(index, &stored)?;
        let (old, local_name) = match &located {
            Some((position, local_name)) => (
                Some(self.attrs[*position].value.clone()),
                local_name.clone(),
            ),
            None => (None, stored),
        };
        match located {
            Some((position, _)) => value.clone_into(&mut self.attrs[position].value),
            None => self.write_attribute(index, &local_name, value)?,
        }
        // Spec: WHATWG DOM §4.9 "set an attribute value" always changes the
        // attribute, even when the value is identical, so a record is queued
        // unconditionally (a same-value `classList.replace` still mutates).
        self.queue_attribute(element, &local_name, None, old.clone());
        self.note_attribute(element, &local_name, old.clone(), Some(value.to_owned()));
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
            namespace.clone(),
            attribute.prefix,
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
        Ok(Attr::new(namespace, prefix, local_name, value.to_owned()).snapshot())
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
        Ok(Attr::new(None, None, name.to_owned(), value.to_owned()).snapshot())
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
        let (start, end) = self.attribute_span(index)?;
        Ok(self
            .attrs
            .get(start..end)
            .ok_or(DomError::InvalidNode)?
            .iter()
            .map(Attr::snapshot)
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
        let (start, end) = self.attribute_span(index)?;
        Ok(self
            .attrs
            .get(start..end)
            .ok_or(DomError::InvalidNode)?
            .iter()
            .map(|attr| (attr.name.clone(), attr.value.clone()))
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
            normalize_namespace(namespace).map(str::to_owned),
            prefix.map(str::to_owned),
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

    /// Spec: Web Animations 1 §5.4. Replace or clear the sampled display effect.
    ///
    /// # Errors
    /// Returns a DOM error for a stale or non-element target.
    pub fn set_animated_display(
        &mut self,
        node: NodeSlot,
        display: Option<String>,
    ) -> Result<(), DomError> {
        self.require_element(node)?;
        if let Some(display) = display {
            self.animated_displays.insert(node, display);
        } else {
            self.animated_displays.remove(&node);
        }
        Ok(())
    }

    /// Spec: CSS Transitions 2 §2. Shared access to the element's transition state.
    ///
    /// # Errors
    /// Returns a DOM error for a stale or non-element target.
    pub fn with_transitions<T>(
        &self,
        node: NodeSlot,
        read: impl FnOnce(&ElementTransitions) -> T,
    ) -> Result<T, DomError> {
        self.require_element(node)?;
        let states = self.transition_states.borrow();
        let fallback = ElementTransitions::default();
        let state = states.get(&node).unwrap_or(&fallback);
        Ok(read(state))
    }

    /// Suppresses writes to [`Self::transition_states`] until the returned
    /// guard drops, so partial stylesheet-less style passes (e.g. `OfflineView`
    /// when external `<link rel="stylesheet">` sheets are inert) cannot start
    /// spurious transitions or cancel real external-CSS animations.
    #[must_use]
    pub fn suppress_transition_state_updates(&self) -> TransitionMutationGuard<'_> {
        let previous = self.suppress_transition_mutations.replace(true);
        TransitionMutationGuard {
            doc: self,
            previous,
        }
    }

    /// Spec: CSS Transitions 2 §2. Mutable access to the element's transition state.
    ///
    /// # Errors
    /// Returns a DOM error for a stale or non-element target.
    pub fn with_transitions_mut<T>(
        &self,
        node: NodeSlot,
        write: impl FnOnce(&mut ElementTransitions) -> T,
    ) -> Result<T, DomError> {
        self.require_element(node)?;
        if self.suppress_transition_mutations.get() {
            let mut scratch = self
                .transition_states
                .borrow()
                .get(&node)
                .cloned()
                .unwrap_or_default();
            return Ok(write(&mut scratch));
        }
        let mut states = self.transition_states.borrow_mut();
        let state = states.entry(node).or_default();
        Ok(write(state))
    }

    /// Whether any element currently has tracked CSS `@keyframes` animations.
    #[must_use]
    pub fn has_any_tracked_animations(&self) -> bool {
        self.transition_states
            .borrow()
            .values()
            .any(|state| !state.active_animations.is_empty())
    }

    /// Updates the rendered viewport dimensions and document-space layout
    /// bounding boxes `(x0, y0, x1, y1)` for tracked CSS `@keyframes`
    /// animations so offscreen infinite animations do not wake the event loop.
    ///
    /// Spec: Web Animations 1 §4.8 (offscreen animation throttling). Elements
    /// mapped to `None` (e.g. `position: fixed`/`sticky`) are never throttled.
    pub fn sync_animation_layout_bounds<S: std::hash::BuildHasher>(
        &self,
        viewport_width: f64,
        viewport_height: f64,
        bounds: &std::collections::HashMap<NodeSlot, Option<AnimationBounds>, S>,
    ) {
        if viewport_width.is_finite()
            && viewport_height.is_finite()
            && viewport_width > 0.0
            && viewport_height > 0.0
        {
            self.animation_viewport
                .set(Some((viewport_width, viewport_height)));
        }
        let mut states = self.transition_states.borrow_mut();
        for (slot, state) in states.iter_mut() {
            if state.active_animations.is_empty() {
                continue;
            }
            if let Some(&rect) = bounds.get(slot) {
                state.layout_bounds = rect;
            } else if self.element_namespace(*slot).ok() == Some(Namespace::Svg) {
                // SVG descendants inherit the `<svg>` container's layout box.
                let mut cur = self.parent(*slot).ok().flatten();
                let mut found = Some((
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                ));
                while let Some(ancestor) = cur {
                    if let Some(&rect) = bounds.get(&ancestor) {
                        found = rect;
                        break;
                    }
                    cur = self.parent(ancestor).ok().flatten();
                }
                state.layout_bounds = found;
            } else {
                // Tracked HTML element with no rendered fragment box (e.g. collapsed/hidden).
                state.layout_bounds = Some((
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                ));
            }
        }
    }

    /// Whether an infinite CSS `@keyframes` animation on `state` is strictly
    /// outside the current scrolled viewport (Web Animations 1 §4.8).
    ///
    /// Finite animations are never throttled so `animationend` always fires on
    /// time. Fixed/sticky elements and documents without recorded layout bounds
    /// (`layout_bounds == None`) are never throttled.
    fn is_offscreen_infinite_animation(
        &self,
        state: &ElementTransitions,
        anim: &ActiveCssAnimation,
    ) -> bool {
        anim.iterations.is_infinite() && self.is_bounds_offscreen(state.layout_bounds)
    }

    /// Spec: CSS Transitions 2 §2. Drop transition state for nodes no longer present,
    /// and report every slot currently tracked.
    #[must_use]
    pub fn transition_tracked_nodes(&self) -> Vec<NodeSlot> {
        self.transition_states.borrow().keys().copied().collect()
    }

    /// Sets the host-driven transition clock in milliseconds.
    ///
    /// Spec: CSS Transitions 2 §2.3 — transitions run on the document timeline,
    /// which the host advances at each rendering opportunity. Non-finite values
    /// are ignored; negative values clamp to the timeline origin. Hosts that
    /// never set the clock get milliseconds since document creation.
    pub fn set_transition_time_ms(&self, ms: f64) {
        if ms.is_finite() {
            self.transition_clock_ms.set(Some(ms.max(0.0)));
        }
    }

    /// Advances the host-driven transition clock forward to `ms` when unset or
    /// currently behind `ms`, without ever rewinding an explicitly advanced clock.
    pub fn advance_transition_time_ms(&self, ms: f64) {
        if !ms.is_finite() {
            return;
        }
        let target = ms.max(0.0);
        match self.transition_clock_ms.get() {
            Some(current) if current >= target => {}
            _ => self.transition_clock_ms.set(Some(target)),
        }
    }

    /// The current transition-clock time in milliseconds.
    ///
    /// Returns the host-set value when a host drives the clock, otherwise
    /// milliseconds elapsed since document creation.
    #[must_use]
    pub fn transition_time_ms(&self) -> f64 {
        match self.transition_clock_ms.get() {
            Some(ms) => ms,
            None => self.transition_epoch.elapsed().as_secs_f64() * 1000.0,
        }
    }

    /// Drains every queued `transitionend` completion, oldest slot first.
    ///
    /// Spec: CSS Transitions 2 §4. Completions are queued as tasks by the style
    /// engine and dispatched by the host after style computation finishes, so
    /// each completion is returned exactly once.
    #[must_use]
    pub fn drain_pending_transition_events(&self) -> Vec<(NodeSlot, PendingTransitionEnd)> {
        let mut states = self.transition_states.borrow_mut();
        let mut drained: Vec<(NodeSlot, PendingTransitionEnd)> = Vec::new();
        for (node, state) in states.iter_mut() {
            for event in state.pending_events.drain(..) {
                drained.push((*node, event));
            }
        }
        drained.sort_by_key(|(node, _)| (node.raw_index(), node.generation()));
        drained
    }

    /// Drains every queued `transitionrun` / `transitionstart` / `transitioncancel` event.
    #[must_use]
    pub fn drain_pending_transition_lifecycle_events(
        &self,
    ) -> Vec<(NodeSlot, PendingTransitionLifecycle)> {
        let mut states = self.transition_states.borrow_mut();
        let mut drained: Vec<(NodeSlot, PendingTransitionLifecycle)> = Vec::new();
        for (node, state) in states.iter_mut() {
            for event in state.pending_transition_lifecycle.drain(..) {
                drained.push((*node, event));
            }
        }
        drained.sort_by_key(|(node, _)| (node.raw_index(), node.generation()));
        drained
    }

    /// Whether any transition or CSS animation events are queued awaiting host dispatch.
    #[must_use]
    pub fn has_pending_transition_or_animation_events(&self) -> bool {
        let states = self.transition_states.borrow();
        states.values().any(|s| {
            !s.pending_events.is_empty()
                || !s.pending_transition_lifecycle.is_empty()
                || !s.pending_animation_events.is_empty()
        })
    }

    /// Drains every queued CSS `@keyframes` animation event, oldest slot first.
    #[must_use]
    pub fn drain_pending_animation_events(&self) -> Vec<(NodeSlot, PendingAnimationEvent)> {
        let now = self.transition_time_ms();
        let mut states = self.transition_states.borrow_mut();
        let mut drained: Vec<(NodeSlot, PendingAnimationEvent)> = Vec::new();
        for (node, state) in states.iter_mut() {
            let layout_bounds = state.layout_bounds;
            for (name, animation) in &mut state.active_animations {
                if animation.iterations.is_infinite() && self.is_bounds_offscreen(layout_bounds) {
                    continue;
                }
                animation.sample(now, name, &mut state.pending_animation_events);
            }
            for event in state.pending_animation_events.drain(..) {
                drained.push((*node, event));
            }
        }
        drained.sort_by_key(|(node, _)| (node.raw_index(), node.generation()));
        drained
    }

    fn is_bounds_offscreen(&self, layout_bounds: Option<(f64, f64, f64, f64)>) -> bool {
        let (Some((vw, vh)), Some((x0, y0, x1, y1))) =
            (self.animation_viewport.get(), layout_bounds)
        else {
            return false;
        };
        if x0.is_nan() || y0.is_nan() || x1.is_nan() || y1.is_nan() {
            return false;
        }
        if !x0.is_finite() && x0.is_sign_negative() {
            return true;
        }
        let (scroll_x, scroll_y) = self.scroll_offset();
        let sx = f64::from(scroll_x);
        let sy = f64::from(scroll_y);
        if x1 > x0 && y1 > y0 {
            x1 <= sx || x0 >= sx + vw || y1 <= sy || y0 >= sy + vh
        } else {
            x1 < sx || x0 > sx + vw || y1 < sy || y0 > sy + vh
        }
    }

    /// Whether any connected element has a running CSS transition whose active
    /// phase has not yet elapsed at [`Self::transition_time_ms`].
    ///
    /// Spec: CSS Transitions 2 §2.3–§2.4.
    #[must_use]
    pub fn has_active_transitions(&self) -> bool {
        let now = self.transition_time_ms();
        let states = self.transition_states.borrow();
        states.iter().any(|(slot, state)| {
            (state
                .active
                .as_ref()
                .is_some_and(ActiveDisplayTransition::is_running)
                || state
                    .active_opacity
                    .as_ref()
                    .is_some_and(|t| t.is_running_at(now))
                || state
                    .active_properties
                    .values()
                    .any(|t| t.is_running_at(now)))
                && self.is_connected(*slot).unwrap_or(false)
        })
    }

    /// Whether any connected element has a running CSS transition on a property
    /// that can affect layout or visual bounding geometry (excluding strictly
    /// geometry-invariant paint properties such as `opacity`, colors, shadows,
    /// filters, `clip-path`, and `mask-*`) at [`Self::transition_time_ms`].
    ///
    /// Spec: CSS Transitions 1 §3 / CSSOM View §5 / Intersection Observer §2.4.
    #[must_use]
    pub fn has_geometry_affecting_transitions(&self) -> bool {
        let now = self.transition_time_ms();
        let states = self.transition_states.borrow();
        states.iter().any(|(slot, state)| {
            (state
                .active
                .as_ref()
                .is_some_and(ActiveDisplayTransition::is_running)
                || state.active_properties.iter().any(|(prop, t)| {
                    !is_geometry_invariant_transition_property(prop) && t.is_running_at(now)
                }))
                && self.is_connected(*slot).unwrap_or(false)
        })
    }

    /// Earliest host timestamp (in milliseconds) at which any connected
    /// element's CSS `@keyframes` animation next produces a lifecycle event
    /// (`animationstart`, `animationiteration`, `animationend`), or `None` when
    /// no unfinished, unpaused animations remain.
    ///
    /// Spec: CSS Animations 1 §4.2.
    #[must_use]
    pub fn next_animation_event_deadline_ms(&self) -> Option<i64> {
        let states = self.transition_states.borrow();
        let mut earliest: Option<f64> = None;
        for (slot, state) in states.iter() {
            if state.active_animations.is_empty() || !self.is_connected(*slot).unwrap_or(false) {
                continue;
            }
            for anim in state.active_animations.values() {
                if self.is_offscreen_infinite_animation(state, anim) {
                    continue;
                }
                if let Some(deadline) = anim.next_event_deadline_ms() {
                    earliest = Some(match earliest {
                        Some(cur) => cur.min(deadline),
                        None => deadline,
                    });
                }
            }
        }
        earliest.map(|ms| {
            let clamped = ms.ceil().clamp(0.0, 9_007_199_254_740_992.0);
            #[allow(clippy::cast_possible_truncation)]
            {
                clamped as i64
            }
        })
    }

    /// Whether any connected element with an unfinished CSS `@keyframes`
    /// animation (or one of its DOM ancestors) carries an inline `onanimation*`
    /// content-attribute event handler.
    ///
    /// Spec: WHATWG HTML §8.1.7.1 / CSS Animations 1 §4.2.
    #[must_use]
    pub fn has_inline_animation_event_handlers(&self) -> bool {
        const ATTRS: &[&str] = &[
            "onanimationstart",
            "onanimationiteration",
            "onanimationend",
            "onanimationcancel",
            "onwebkitanimationstart",
            "onwebkitanimationiteration",
            "onwebkitanimationend",
        ];
        let states = self.transition_states.borrow();
        for (slot, state) in states.iter() {
            let has_unfinished = state
                .active_animations
                .values()
                .any(|anim| !anim.finished && anim.paused_at_ms.is_none());
            if !has_unfinished || !self.is_connected(*slot).unwrap_or(false) {
                continue;
            }
            let mut cur = Some(*slot);
            while let Some(node) = cur {
                if ATTRS
                    .iter()
                    .any(|attr| self.attribute(node, attr).ok().flatten().is_some())
                {
                    return true;
                }
                cur = self.parent(node).ok().flatten();
            }
        }
        false
    }

    /// Whether any connected element has an active CSS `@keyframes` animation
    /// lifecycle at [`Self::transition_time_ms`] (not finished, not paused, and
    /// not yet past its finite active duration).
    ///
    /// Spec: CSS Animations 1 §4.2 / Web Animations 1 §3.5.3.
    #[must_use]
    pub fn has_active_css_animations(&self) -> bool {
        let now = self.transition_time_ms();
        let states = self.transition_states.borrow();
        states.iter().any(|(slot, state)| {
            state
                .active_animations
                .values()
                .any(|anim| anim.is_running_at(now))
                && self.is_connected(*slot).unwrap_or(false)
        })
    }

    /// CSSOM §6.2.1. Reads the style sheet's disabled flag.
    ///
    /// # Errors
    /// Returns a DOM error for a stale or non-element owner.
    pub fn style_sheet_disabled(&self, owner: NodeSlot) -> Result<bool, DomError> {
        self.require_element(owner)?;
        Ok(self.disabled_sheets.contains(&owner))
    }

    /// CSSOM §6.2.1. Set the flag without changing the element's attributes.
    ///
    /// # Errors
    /// Returns a DOM error for a stale or non-element owner.
    pub fn set_style_sheet_disabled(
        &mut self,
        owner: NodeSlot,
        disabled: bool,
    ) -> Result<(), DomError> {
        self.require_element(owner)?;
        if disabled {
            self.disabled_sheets.insert(owner);
        } else {
            self.disabled_sheets.remove(&owner);
        }
        Ok(())
    }

    /// Whether `node` is closed-shadow-hidden from `against`, WHATWG DOM §4.8.
    /// An open root nested inside a closed one still inherits its boundary.
    ///
    /// # Errors
    /// A node or one of its shadow hosts is invalid.
    pub fn closed_shadow_hidden(
        &self,
        node: NodeSlot,
        against: NodeSlot,
    ) -> Result<bool, DomError> {
        self.must(against)?;
        let mut root = self.tree_root(node)?;
        while let Some(host) = self.shadow_host(root)? {
            if self.shadow_chain_contains(root, against)? {
                break;
            }
            if self.shadow_options(root)?.mode == ShadowRootMode::Closed {
                return Ok(true);
            }
            root = self.tree_root(host)?;
        }
        Ok(false)
    }

    /// Returns the attached root for engine traversal, including closed roots.
    /// Script-facing code must use [`Self::shadow_root`] instead.
    ///
    /// Spec: WHATWG DOM §4.8 (shadow tree).
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] for a non-element.
    pub fn shadow_root_for_rendering(&self, host: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        let index = self.require_element(host)?;
        Ok(self.attached_shadow(index))
    }

    /// Host of a shadow root, or `None` for every other node.
    ///
    /// Spec: WHATWG DOM §4.8 (shadow tree).
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale node.
    pub fn shadow_host(&self, node: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        Ok(self.columns.host[self.must(node)?])
    }

    /// Visits elements in shadow-including tree order. The second argument is
    /// the host of the current tree, or `None` in the document tree. Closed
    /// trees are included for engine use. Template contents remain inert.
    ///
    /// Spec: WHATWG DOM §4.8, shadow-including tree order.
    ///
    /// # Errors
    /// Propagates stale tree links and visitor errors.
    pub fn visit_shadow_including_elements(
        &self,
        visit: impl FnMut(NodeSlot, Option<NodeSlot>) -> Result<(), DomError>,
    ) -> Result<(), DomError> {
        self.visit_shadow_tree(self.root(), visit)
    }

    pub(crate) fn visit_shadow_tree(
        &self,
        root: NodeSlot,
        mut visit: impl FnMut(NodeSlot, Option<NodeSlot>) -> Result<(), DomError>,
    ) -> Result<(), DomError> {
        let mut pending = vec![(root, None)];
        while let Some((node, host)) = pending.pop() {
            if let Some(next) = self.next_sibling(node)? {
                pending.push((next, host));
            }
            if let Some(child) = self.first_child(node)? {
                pending.push((child, host));
            }
            let index = self.must(node)?;
            if self.columns.kind[index] == NodeKind::Element {
                visit(node, host)?;
                if let Some(shadow) = &self.columns.shadow[index] {
                    pending.push((shadow.root, Some(node)));
                }
            }
        }
        Ok(())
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

    /// Spec: WHATWG DOM §4.2. A node is connected when its shadow-including
    /// root is a document.
    ///
    /// # Errors
    /// Returns a DOM error on an invalid node or ancestor.
    pub fn is_connected(&self, node: NodeSlot) -> Result<bool, DomError> {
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

    /// Spec: WHATWG DOM §4.2.3, ensure pre-insert validity, with an empty
    /// `childrenToExclude` list because pre-insert passes « ».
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
            NodeKind::DocumentFragment
                | NodeKind::DocumentType
                | NodeKind::Element
                | NodeKind::Text
                | NodeKind::ProcessingInstruction
                | NodeKind::Comment
        ) {
            return Err(DomError::HierarchyRequest);
        }
        if parent_kind != NodeKind::Document {
            if node_kind == NodeKind::DocumentType {
                return Err(DomError::HierarchyRequest);
            }
            return Ok(());
        }
        match node_kind {
            NodeKind::Text => Err(DomError::HierarchyRequest),
            // "If node is a CharacterData node, then return." A comment or PI is allowed
            // anywhere under the document, including before the doctype, between the
            // doctype and the root, and after the root.
            NodeKind::ProcessingInstruction | NodeKind::Comment => Ok(()),
            NodeKind::DocumentType => self.ensure_doctype_document(parent, child),
            NodeKind::DocumentFragment => self.ensure_fragment_document(parent, node, child),
            NodeKind::Element => {
                if self.has_element_child(parent) {
                    return Err(DomError::HierarchyRequest);
                }
                self.reference_precedes_doctype(child)
            }
            NodeKind::Document | NodeKind::ShadowRoot | NodeKind::Vacant => {
                Err(DomError::HierarchyRequest)
            }
        }
    }

    /// The doctype branch of ensure pre-insert validity: one doctype, before the root.
    ///
    /// Spec: WHATWG DOM §4.2.3. A second doctype child, an insertion point after the
    /// root element, or an append when a root element exists is a hierarchy failure.
    fn ensure_doctype_document(
        &self,
        parent: NodeSlot,
        child: Option<NodeSlot>,
    ) -> Result<(), DomError> {
        if self.has_doctype_child(parent) {
            return Err(DomError::HierarchyRequest);
        }
        match child {
            Some(child) => {
                if self.has_preceding_element(child)? {
                    return Err(DomError::HierarchyRequest);
                }
            }
            None => {
                if self.has_element_child(parent) {
                    return Err(DomError::HierarchyRequest);
                }
            }
        }
        Ok(())
    }

    /// The document-fragment branch of ensure pre-insert validity.
    ///
    /// Spec: WHATWG DOM §4.2.3. A fragment may acquire a doctype child only through
    /// this API, and this branch rejects that, so the fragment child counts here are
    /// elements and text.
    fn ensure_fragment_document(
        &self,
        parent: NodeSlot,
        fragment: NodeSlot,
        child: Option<NodeSlot>,
    ) -> Result<(), DomError> {
        let children = self.children(fragment);
        let mut elements = 0;
        for child_node in &children {
            match self.columns.kind[child_node.index()] {
                NodeKind::Element => elements += 1,
                NodeKind::Text => return Err(DomError::HierarchyRequest),
                NodeKind::ProcessingInstruction
                | NodeKind::Comment
                | NodeKind::Document
                | NodeKind::DocumentType
                | NodeKind::DocumentFragment
                | NodeKind::ShadowRoot
                | NodeKind::Vacant => {}
            }
        }
        if elements > 1 {
            return Err(DomError::HierarchyRequest);
        }
        if elements == 0 {
            return Ok(());
        }
        if self.has_element_child(parent) {
            return Err(DomError::HierarchyRequest);
        }
        self.reference_precedes_doctype(child)
    }

    /// Whether inserting before `child` would place an element before a doctype.
    ///
    /// Spec: WHATWG DOM §4.2.3: "child is non-null and a doctype is following child"
    /// or "child is a doctype".
    fn reference_precedes_doctype(&self, child: Option<NodeSlot>) -> Result<(), DomError> {
        let Some(child) = child else {
            return Ok(());
        };
        let child_index = self.must(child)?;
        if self.columns.kind[child_index] == NodeKind::DocumentType {
            return Err(DomError::HierarchyRequest);
        }
        if self.has_following_doctype(child)? {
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

    fn has_doctype_child(&self, parent: NodeSlot) -> bool {
        self.children(parent).into_iter().any(|child| {
            self.must(child)
                .is_ok_and(|index| self.columns.kind[index] == NodeKind::DocumentType)
        })
    }

    /// Whether any element sibling precedes `child`.
    fn has_preceding_element(&self, child: NodeSlot) -> Result<bool, DomError> {
        let mut cursor = self.previous_sibling(child)?;
        while let Some(node) = cursor {
            let index = self.must(node)?;
            if self.columns.kind[index] == NodeKind::Element {
                return Ok(true);
            }
            cursor = self.columns.previous[index];
        }
        Ok(false)
    }

    /// Whether any doctype sibling follows `child`.
    fn has_following_doctype(&self, child: NodeSlot) -> Result<bool, DomError> {
        let mut cursor = self.next_sibling(child)?;
        while let Some(node) = cursor {
            let index = self.must(node)?;
            if self.columns.kind[index] == NodeKind::DocumentType {
                return Ok(true);
            }
            cursor = self.columns.next[index];
        }
        Ok(false)
    }

    /// Spec: WHATWG DOM §4.2.3, insert. Slot assignment is absent.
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
                // Spec: WHATWG DOM §4.2.4 (adopt) — moving a node runs `remove`
                // *without* the suppress flag, so the old parent still queues its
                // removal record. Only a fragment's own children are suppressed
                // (step 4 of `insert`).
                self.remove_node(inserted, false)?;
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

    pub(crate) fn shadow_including_root(&self, mut node: NodeSlot) -> Result<NodeSlot, DomError> {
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

    /// Local name of an HTML element, or `None` for any other node.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] when `node` is not a live node.
    pub fn html_local_name(&self, node: NodeSlot) -> Result<Option<&str>, DomError> {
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

    /// Attribute value by `(namespace, local name)` identity.
    pub(crate) fn attribute_ns_at(
        &self,
        index: usize,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Option<&str> {
        let (start, end) = self.attribute_span(index).ok()?;
        self.attrs
            .get(start..end)?
            .iter()
            .find(|attr| attr.namespace.as_deref() == namespace && attr.local_name == local_name)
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
        self.write_attribute_ns(index, None, None, name, value)
    }

    /// Absolute attribute-list position and local name of the first attribute
    /// whose qualified name is `name`.
    fn locate_attribute_by_qualified_name(
        &self,
        index: usize,
        name: &str,
    ) -> Result<Option<(usize, String)>, DomError> {
        let (start, end) = self.attribute_span(index)?;
        Ok(self
            .attrs
            .get(start..end)
            .ok_or(DomError::InvalidNode)?
            .iter()
            .position(|attr| attr.name == name)
            .map(|offset| {
                (
                    start + offset,
                    self.attrs[start + offset].local_name.clone(),
                )
            }))
    }

    /// Writes one attribute by `(namespace, local name)` identity.
    ///
    /// Spec: WHATWG DOM §4.9, set an attribute value: an existing attribute
    /// keeps its position and prefix; otherwise a new one is appended.
    fn write_attribute_ns(
        &mut self,
        index: usize,
        namespace: Option<String>,
        prefix: Option<String>,
        local_name: &str,
        value: &str,
    ) -> Result<(), DomError> {
        let (start, end) = self.attribute_span(index)?;
        if let Some(existing) = self.attrs.get_mut(start..end).and_then(|span| {
            span.iter_mut()
                .find(|attr| attr.namespace == namespace && attr.local_name == local_name)
        }) {
            value.clone_into(&mut existing.value);
            return Ok(());
        }
        let attribute = Attr::new(namespace, prefix, local_name.to_owned(), value.to_owned());
        let count = end - start;
        if count == 0 || end == self.attrs.len() {
            if count == 0 {
                self.columns.attr_start[index] =
                    u32::try_from(self.attrs.len()).map_err(|_| DomError::Capacity)?;
            }
            self.attrs.push(attribute);
            self.columns.attr_count[index] = self.columns.attr_count[index]
                .checked_add(1)
                .ok_or(DomError::Capacity)?;
            return Ok(());
        }
        let mut relocated = self.attrs[start..end].to_vec();
        relocated.push(attribute);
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
            self.write_attribute_ns(
                to,
                attr.namespace,
                attr.prefix,
                &attr.local_name,
                &attr.value,
            )?;
        }
        Ok(())
    }

    fn take_attribute(&mut self, index: usize, name: &str) -> Result<Option<String>, DomError> {
        self.take_attribute_where(index, |attr| attr.name == name)
    }

    fn take_attribute_ns(
        &mut self,
        index: usize,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Result<Option<String>, DomError> {
        self.take_attribute_where(index, |attr| {
            attr.namespace.as_deref() == namespace && attr.local_name == local_name
        })
    }

    fn take_attribute_where(
        &mut self,
        index: usize,
        matches: impl Fn(&Attr) -> bool,
    ) -> Result<Option<String>, DomError> {
        let (start, end) = self.attribute_span(index)?;
        let span = self.attrs[start..end].to_vec();
        let Some(position) = span.iter().position(matches) else {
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

/// The DOM name production a qualified name's local part must satisfy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QualifiedNameContext {
    /// `createElementNS`: valid element local name (WHATWG DOM §1.4).
    Element,
    /// `setAttributeNS`/`createAttributeNS`: valid attribute local name.
    Attribute,
}

/// Maps an empty namespace URI to the null namespace.
///
/// Spec: WHATWG DOM §1.4 (`getAttributeNS`, `setAttributeNS`, and the namespace
/// equality rules).
fn normalize_namespace(uri: Option<&str>) -> Option<&str> {
    uri.filter(|value| !value.is_empty())
}

/// Splits and validates a namespace and qualified name.
///
/// Spec: WHATWG DOM §1.4, validate and extract: an empty namespace is null, the
/// prefix is everything before the first U+003A COLON, the prefix must be a
/// valid namespace prefix, and the local name must satisfy the context
/// production. The namespace constraint checks then reject a prefix without a
/// namespace, the reserved `xml` prefix outside the XML namespace, and `xmlns`
/// outside (or alone inside) the XMLNS namespace.
fn validate_qualified_name(
    uri: Option<&str>,
    qualified_name: &str,
    context: QualifiedNameContext,
) -> Result<(Option<String>, Option<String>, String), DomError> {
    let namespace = normalize_namespace(uri).map(str::to_owned);
    let (prefix, local_name) = match qualified_name.find(':') {
        Some(position) => {
            let prefix = &qualified_name[..position];
            if !valid_namespace_prefix(prefix) {
                return Err(DomError::InvalidCharacter);
            }
            (Some(prefix.to_owned()), &qualified_name[position + 1..])
        }
        None => (None, qualified_name),
    };
    let valid_local = match context {
        QualifiedNameContext::Element => valid_element_local_name(local_name),
        QualifiedNameContext::Attribute => valid_attribute_local_name(local_name),
    };
    if !valid_local {
        return Err(DomError::InvalidCharacter);
    }
    if prefix.is_some() && namespace.is_none() {
        return Err(DomError::Namespace);
    }
    if prefix.as_deref() == Some("xml") && namespace.as_deref() != Some(XML_NAMESPACE) {
        return Err(DomError::Namespace);
    }
    if (qualified_name == "xmlns" || prefix.as_deref() == Some("xmlns"))
        && namespace.as_deref() != Some(XMLNS_NAMESPACE)
    {
        return Err(DomError::Namespace);
    }
    if namespace.as_deref() == Some(XMLNS_NAMESPACE)
        && qualified_name != "xmlns"
        && prefix.as_deref() != Some("xmlns")
    {
        return Err(DomError::Namespace);
    }
    Ok((namespace, prefix, local_name.to_owned()))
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
