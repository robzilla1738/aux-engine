//! Public DOM values shared by the tree, events, custom elements, and observers.

use ae_base::NodeSlot;
use ae_html::{ShadowRootMode, SlotAssignmentMode};

/// Custom element state.
///
/// Spec: WHATWG HTML, custom element state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustomElementState {
    /// Not a custom element name.
    Uncustomized,
    /// Valid custom name, not yet upgraded.
    Undefined,
    /// Upgrade has chosen a definition and has not finished constructing.
    Precustomized,
    /// Upgrade finished without a constructor failure.
    Custom,
    /// The constructor failed before the element became custom.
    Failed,
}

/// Host description of one custom element definition.
///
/// `constructor_throws` is the host-visible failure mode. This VM cannot bind the
/// element as JavaScript `this` inside a constructor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomElementDefinition {
    /// Valid custom element name.
    pub name: String,
    /// `observedAttributes`, compared to the stored attribute local name.
    pub observed_attributes: Vec<String>,
    /// `disabledFeatures` includes `"shadow"`.
    pub disable_shadow: bool,
    /// The constructor throws before it finishes, so the element becomes failed.
    pub constructor_throws: bool,
}

/// A custom element reaction that has already run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reaction {
    /// Upgrade succeeded.
    Upgraded {
        /// The element.
        element: NodeSlot,
    },
    /// Upgrade failed in the constructor.
    Failed {
        /// The element.
        element: NodeSlot,
    },
    /// `connectedCallback`.
    Connected {
        /// The element.
        element: NodeSlot,
    },
    /// `disconnectedCallback`.
    Disconnected {
        /// The element.
        element: NodeSlot,
    },
    /// `attributeChangedCallback`.
    AttributeChanged {
        /// The element.
        element: NodeSlot,
        /// Attribute local name.
        name: String,
        /// Previous value. `None` when the attribute was added.
        old_value: Option<String>,
        /// New value. `None` when the attribute was removed.
        new_value: Option<String>,
    },
}

/// Queued reaction. Running it appends a [`Reaction`] when it has a script-visible effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReactionJob {
    Upgrade {
        element: NodeSlot,
    },
    Connected {
        element: NodeSlot,
    },
    Disconnected {
        element: NodeSlot,
    },
    AttributeChanged {
        element: NodeSlot,
        name: String,
        old_value: Option<String>,
        new_value: Option<String>,
    },
}

/// What a listener does when it is invoked.
///
/// Listeners are data. The DOM does not store `FnMut` callbacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListenerEffect {
    /// Append the current target, target, and phase to the dispatch trace.
    Record,
    /// Set the stop-propagation flag.
    StopPropagation,
    /// Set the stop-propagation and stop-immediate-propagation flags.
    StopImmediatePropagation,
    /// `preventDefault`, ignored when the listener is passive or the event is not cancelable.
    PreventDefault,
}

/// `addEventListener` options used by this DOM.
///
/// Spec: WHATWG DOM §2.7. `AbortSignal` is not part of this milestone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListenerOptions {
    /// Invoke during the capturing phase.
    pub capture: bool,
    /// Remove the listener before invoking it.
    pub once: bool,
    /// Ignore `preventDefault`.
    pub passive: bool,
    /// Behavior when the listener runs.
    pub effect: ListenerEffect,
}

/// `EventInit` fields this dispatcher honors.
///
/// Spec: WHATWG DOM §2.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventInit {
    /// Bubble past the target when the path item is not a shadow-adjusted target.
    pub bubbles: bool,
    /// `preventDefault` can cancel the event.
    pub cancelable: bool,
    /// Cross a shadow root when walking the parent chain.
    pub composed: bool,
}

/// `eventPhase` recorded for one invoked listener.
///
/// Spec: WHATWG DOM §2.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventPhase {
    /// `CAPTURING_PHASE`.
    Capture,
    /// `AT_TARGET`.
    AtTarget,
    /// `BUBBLING_PHASE`.
    Bubble,
}

/// One listener invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DispatchRecord {
    /// `currentTarget`.
    pub current_target: NodeSlot,
    /// `target` after retargeting.
    pub target: NodeSlot,
    /// `eventPhase`.
    pub phase: EventPhase,
}

/// Result of dispatching one event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchOutcome {
    /// Listeners whose effect was [`ListenerEffect::Record`], in invocation order.
    pub trace: Vec<DispatchRecord>,
    /// `defaultPrevented`.
    pub default_prevented: bool,
}

/// Options stored by [`crate::Document::attach_shadow`].
///
/// Spec: WHATWG DOM §4.8, attach a shadow root. Slot distribution is not performed.
/// The assignment mode is stored and returned unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShadowOptions {
    /// Open or closed.
    pub mode: ShadowRootMode,
    /// `delegatesFocus`.
    pub delegates_focus: bool,
    /// `slotAssignment`.
    pub slot_assignment: SlotAssignmentMode,
    /// `clonable`.
    pub clonable: bool,
    /// `serializable`.
    pub serializable: bool,
}

/// `MutationObserver` handle. Records stay queued until [`crate::Document::take_records`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObserverId(pub(crate) u32);

/// `MutationObserverInit` fields implemented here.
///
/// `characterData` is not a field. An observation that asks for neither `childList`
/// nor `attributes` fails.
///
/// Spec: WHATWG DOM §4.3.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct ObserveOptions {
    /// Observe inclusive descendants of the target.
    pub subtree: bool,
    /// Record child list mutations.
    pub child_list: bool,
    /// Record attribute mutations.
    pub attributes: bool,
    /// Include the previous attribute value.
    pub attribute_old_value: bool,
    /// When set, `attributes` is treated as true and other names are ignored.
    pub attribute_filter: Option<Vec<String>>,
}

/// `MutationRecord` fields this DOM stores.
///
/// Spec: WHATWG DOM §4.3.3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationRecord {
    /// `childList` or `attributes`.
    pub kind: MutationKind,
    /// Node the record was queued on.
    pub target: NodeSlot,
    /// Added children. Empty for attribute records.
    pub added: Vec<NodeSlot>,
    /// Removed children. Empty for attribute records.
    pub removed: Vec<NodeSlot>,
    /// Previous sibling for a child list record.
    pub previous_sibling: Option<NodeSlot>,
    /// Next sibling for a child list record.
    pub next_sibling: Option<NodeSlot>,
    /// Attribute local name.
    pub attribute_name: Option<String>,
    /// Previous attribute value when `attributeOldValue` applied.
    pub old_value: Option<String>,
}

/// Mutation record type string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MutationKind {
    /// `childList`.
    ChildList,
    /// `attributes`.
    Attributes,
}
