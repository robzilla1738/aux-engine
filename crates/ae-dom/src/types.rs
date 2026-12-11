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

/// Computed `closedby` state of a dialog.
///
/// Spec: WHATWG HTML, dialog closed-by. The attribute's auto state is resolved
/// before this value is returned: a modal dialog is [`ClosedBy::CloseRequest`]
/// and any other dialog is [`ClosedBy::None`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosedBy {
    /// Clicks outside the dialog and close requests both close it.
    Any,
    /// Escape and other close requests close it. Outside clicks do not.
    CloseRequest,
    /// No user action closes it. `requestClose()` still can.
    None,
}

/// A dialog `beforetoggle`, `toggle`, `cancel`, or `close` event.
///
/// `beforetoggle` and `cancel` are dispatched immediately. `toggle` and `close`
/// wait for [`crate::Document::flush_dialog_tasks`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DialogEvent {
    /// The dialog element.
    pub element: NodeSlot,
    /// `"beforetoggle"`, `"toggle"`, `"cancel"`, or `"close"`.
    pub name: &'static str,
    /// Toggle old state. `None` for `cancel` and `close`.
    pub old_state: Option<&'static str>,
    /// Toggle new state. `None` for `cancel` and `close`.
    pub new_state: Option<&'static str>,
    /// `ToggleEvent.source`, when the command or request named one.
    pub source: Option<NodeSlot>,
    /// Whether `preventDefault` can cancel the event.
    pub cancelable: bool,
    /// `defaultPrevented` after dispatch.
    pub default_prevented: bool,
}

/// One `toggle` event fired for a `details` element.
///
/// Spec: WHATWG HTML, queue a details toggle event task. The event does not
/// bubble and is not cancelable. It waits for [`crate::Document::flush_details_toggles`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetailsToggle {
    /// The details element.
    pub element: NodeSlot,
    /// `"open"` or `"closed"`.
    pub old_state: &'static str,
    /// `"open"` or `"closed"`.
    pub new_state: &'static str,
    /// `defaultPrevented`. Details toggle events are not cancelable, so this stays false.
    pub default_prevented: bool,
}

/// Which trusted pointer event is running dialog light dismiss.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogPointer {
    /// `pointerdown`. Stores the nearest clicked dialog.
    Down,
    /// `pointerup`. Closes the top dialog when both events hit the same outside target.
    Up,
}

/// Popover kind from the `popover` attribute.
///
/// Spec: WHATWG HTML, the popover attribute. A missing attribute is not a
/// popover. The empty string and `auto` are [`PopoverKind::Auto`]. An unknown
/// token uses the invalid-value default, [`PopoverKind::Manual`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopoverKind {
    /// `auto`, or the empty string.
    Auto,
    /// `manual`, or any invalid token.
    Manual,
    /// `hint`.
    Hint,
}

/// One `beforetoggle` or `toggle` event fired for a popover.
///
/// `beforetoggle` is dispatched before the visibility state changes. `toggle`
/// waits until [`crate::Document::flush_popover_toggles`], the rendering step
/// this document can run without a browser frame loop. Neither event bubbles.
/// `beforetoggle` is cancelable only when `new_state` is `"open"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PopoverToggle {
    /// The popover element.
    pub element: NodeSlot,
    /// `"beforetoggle"` or `"toggle"`.
    pub name: &'static str,
    /// `"open"` or `"closed"`.
    pub old_state: &'static str,
    /// `"open"` or `"closed"`.
    pub new_state: &'static str,
    /// Whether `preventDefault` can cancel the transition.
    pub cancelable: bool,
    /// Popover toggle events do not bubble.
    pub bubbles: bool,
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

/// Initialization fields for a `StorageEvent`.
///
/// Spec: WHATWG HTML §12.2.4 (`StorageEventInit`). `storage_area` is generic so
/// this DOM data type does not depend on the runtime object that represents a
/// `Storage` instance; the runtime supplies its real object handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageEventInit<T> {
    /// Standard event initialization fields.
    pub event: EventInit,
    /// Exact UTF-16 key, or null for `clear()`.
    pub key: Option<Vec<u16>>,
    /// Exact UTF-16 old value, or null when none existed.
    pub old_value: Option<Vec<u16>>,
    /// Exact UTF-16 new value, or null after removal/clearing.
    pub new_value: Option<Vec<u16>>,
    /// Serialization of the document URL whose storage operation caused the event.
    pub url: String,
    /// The receiving context's `Storage` object, or null in initialization.
    pub storage_area: Option<T>,
}

impl<T> Default for StorageEventInit<T> {
    fn default() -> Self {
        Self {
            event: EventInit {
                bubbles: false,
                cancelable: false,
                composed: false,
            },
            key: None,
            old_value: None,
            new_value: None,
            url: String::new(),
            storage_area: None,
        }
    }
}

/// A standards-shaped `StorageEvent` value.
///
/// Spec: WHATWG HTML §12.2.4. The event is represented as data because this
/// engine tier has deterministic data-only listener effects. Embedding runtimes
/// retain ownership of delivery and JavaScript callback invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageEvent<T> {
    /// Event type, normally `"storage"`.
    pub type_name: String,
    /// Standard event initialization fields.
    pub event: EventInit,
    /// Exact UTF-16 key, or null for `clear()`.
    pub key: Option<Vec<u16>>,
    /// Exact UTF-16 old value, or null when none existed.
    pub old_value: Option<Vec<u16>>,
    /// Exact UTF-16 new value, or null after removal/clearing.
    pub new_value: Option<Vec<u16>>,
    /// Serialization of the document URL whose storage operation caused the event.
    pub url: String,
    /// The receiving context's equivalent `Storage` object.
    pub storage_area: Option<T>,
}

impl<T> StorageEvent<T> {
    /// Constructs a `StorageEvent` as the `WebIDL` constructor initializes one.
    ///
    /// Spec: WHATWG HTML §12.2.4 (`new StorageEvent(type, eventInitDict)`).
    #[must_use]
    pub fn new(type_name: impl Into<String>, init: StorageEventInit<T>) -> Self {
        Self {
            type_name: type_name.into(),
            event: init.event,
            key: init.key,
            old_value: init.old_value,
            new_value: init.new_value,
            url: init.url,
            storage_area: init.storage_area,
        }
    }

    /// Reinitializes this event using the legacy `initStorageEvent` fields.
    ///
    /// Spec: WHATWG HTML §12.2.4 (`initStorageEvent`). The legacy bubbles and
    /// cancelable arguments map onto the standard `EventInit` fields.
    pub fn init_storage_event(&mut self, type_name: impl Into<String>, init: StorageEventInit<T>) {
        *self = Self::new(type_name, init);
    }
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
/// An observation that asks for none of `childList`, `attributes`, or
/// `characterData` fails.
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
    /// Record character data mutations.
    pub character_data: bool,
    /// Include the previous character data.
    pub character_data_old_value: bool,
}

/// `MutationRecord` fields this DOM stores.
///
/// Spec: WHATWG DOM §4.3.3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationRecord {
    /// `childList`, `attributes`, or `characterData`.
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
    /// Attribute namespace for `attributes` records, `None` for the null
    /// namespace (WHATWG DOM §4.3.3 `attributeNamespace`).
    pub attribute_namespace: Option<String>,
    /// Previous attribute or character data when the matching old-value flag applied.
    pub old_value: Option<String>,
}

/// Mutation record type string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MutationKind {
    /// `childList`.
    ChildList,
    /// `attributes`.
    Attributes,
    /// `characterData`.
    CharacterData,
}
