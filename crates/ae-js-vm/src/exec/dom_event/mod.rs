//! DOM events inside the interpreter.
//!
//! Spec: WHATWG DOM §2.9 (events), UI Events (`Event`, `CustomEvent`), and
//! WHATWG DOM §2.7 (`addEventListener`/`removeEventListener`). The host owns
//! the tree, so the VM reads only `parent(handle)` to build the ancestor path;
//! every callback, listener record, and event slot lives on the JavaScript
//! heap so it survives the per-evaluation interpreter epoch.
//!
//! Listener storage is one hidden rooted array of record arrays
//! `[target, type, callback, flags, signal]`, where `target` is a decimal host
//! handle for a node, [`WINDOW_TARGET_KEY`](super::window_event::WINDOW_TARGET_KEY)
//! for the realm global, or an opaque `t<id>` key for an author-created
//! `EventTarget` (`exec/dom_events_target.rs`). The flags pack `capture`,
//! `once`, `removed`, and `passive`; `signal` is the `AbortSignal` whose abort
//! steps remove the record. Records are strong references for the
//! life of the realm, as the document requires. A removal sets the record's
//! `removed` bit instead of compacting the array, so a dispatch snapshot taken
//! before the removal observes exactly the WHATWG rule that a removed listener
//! does not run while later listeners keep their place.
//!
//! Dispatch order is WHATWG DOM: capture from the root down to the target's
//! parent, the target's capture listeners, the target's bubble listeners, then
//! bubbling up to the root when `bubbles` is set. A node's path also reaches
//! the realm global once it reaches the realm document (unless the type is
//! `load`, WHATWG DOM §4.5). A listener exception is
//! recorded as data in the hidden `web.dom.lastError` root and dispatch
//! continues — the realm has no global error handler in this tier, so this
//! mirrors `ae_dom::DispatchOutcome`'s trace-as-data convention rather than
//! aborting the dispatch with the throw. `#![forbid(unsafe_code)]` still holds:
//! every value is an ordinary traced `Val`/`Slot`.

use super::exec_run::{fail_gc, write_slot};
use super::window_event::WINDOW_TARGET_KEY;
use super::{CallMode, Fail, Interp, NativeRoot, PKey, Val, dom, dom_events_target, host};
use crate::cell::{JsCell, KIND_DOM_EVENT};
use crate::native::{
    DOM_ANIMATION_EVENT_PROTO_ROOT, DOM_CUSTOM_EVENT_PROTO_ROOT, DOM_DOCUMENT_ROOT,
    DOM_ERROR_EVENT_PROTO_ROOT, DOM_EVENT_HANDLER_ROOT, DOM_EVENT_PROTO_ROOT, DOM_LAST_ERROR_ROOT,
    DOM_LISTENERS_ROOT, DOM_TRANSITION_EVENT_PROTO_ROOT, apply_new_target,
};
use crate::value;
use ae_gc::Gc;

mod dispatch;
mod host_events;
mod host_input;
mod interfaces;

pub use host_input::{
    HostCompositionData, HostFocusData, HostInputEventData, HostInputModifiers, HostKeyData,
    HostMouseData, HostPointerData, HostPointerSample, HostTouchData, HostTouchPoint,
    HostWheelData,
};
pub(crate) use host_input::{N_POINTER_GET_COALESCED, N_POINTER_GET_PREDICTED};

pub(crate) use self::dispatch::*;

/// `Node.nodeType` of an element (WHATWG DOM §4.4). Only an element owns
/// content attributes, so only an element can carry an `on<type>` source.
const NODE_TYPE_ELEMENT: u16 = 1;

/// `EventInit.bubbles`: bubble past the target when the path allows it.
pub(super) const FLAG_BUBBLES: u32 = 1 << 0;

/// `EventInit.cancelable`: `preventDefault` may set `defaultPrevented`.
pub(super) const FLAG_CANCELABLE: u32 = 1 << 1;

/// `defaultPrevented` was set by a listener.
const FLAG_DEFAULT_PREVENTED: u32 = 1 << 2;

/// `stopPropagation` was called.
const FLAG_STOP: u32 = 1 << 3;

/// `stopImmediatePropagation` was called.
const FLAG_STOP_IMMEDIATE: u32 = 1 << 4;

/// `Event.isTrusted`. Script-created events never set this bit.
pub(super) const FLAG_TRUSTED: u32 = 1 << 5;

/// The event is currently inside `dispatchEvent`.
pub(super) const FLAG_DISPATCHING: u32 = 1 << 6;

/// `EventInit.composed`. Retained even though this tier has no shadow trees.
pub(super) const FLAG_COMPOSED: u32 = 1 << 7;

/// `eventPhase` occupies bits 8-9: 0 `NONE`, 1 `CAPTURING_PHASE`,
/// 2 `AT_TARGET`, 3 `BUBBLING_PHASE`.
const PHASE_SHIFT: u32 = 8;

const PHASE_MASK: u32 = 3 << PHASE_SHIFT;

/// The event's initialized flag (`new Event` and `initEvent` set it).
pub(super) const FLAG_INITIALIZED: u32 = 1 << 10;

/// The in-passive-listener flag: the running listener is passive, so
/// `preventDefault`/`returnValue` cannot set the canceled flag.
const FLAG_IN_PASSIVE: u32 = 1 << 11;

const FLAG_MOUSE_EVENT: u32 = 1 << 12;

enum ActivationTarget {
    Checkable {
        handle: u64,
        checked: bool,
        previous_radio: Option<u64>,
    },
    FormSubmit {
        submitter: u64,
    },
    FormReset {
        control: u64,
    },
    ButtonNoop,
    Hyperlink {
        handle: u64,
    },
    Summary {
        details: u64,
    },
    Label {
        label: u64,
        click_target: u64,
    },
}

/// Listener record flag: the callback runs during capture.
const LISTENER_CAPTURE: u32 = 1 << 0;

/// Listener record flag: remove the listener before invoking it.
const LISTENER_ONCE: u32 = 1 << 1;

/// Listener record flag: removed by `removeEventListener` or `once`.
pub(crate) const LISTENER_REMOVED: u32 = 1 << 2;

/// Listener record flag: the listener is passive (WHATWG DOM §2.7).
const LISTENER_PASSIVE: u32 = 1 << 3;

/// Listener record flag: active IDL `on<type>` event handler (WHATWG HTML §8.1.7.1).
pub(crate) const LISTENER_IDL_HANDLER: u32 = 1 << 4;

/// The `flags` slot of one listener record.
pub(crate) const RECORD_FLAGS_SLOT: &str = "3";

/// The `signal` slot of one listener record (`undefined` when absent).
pub(crate) const RECORD_SIGNAL_SLOT: &str = "4";

/// `eventPhase` at the target.
const PHASE_AT_TARGET: u32 = 2;

/// Which listener list one path step consults.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ListenerPhase {
    Capturing,
    Bubbling,
}

/// Hidden own-property keys for UI-event members (UI Events §5.2–§5.8, HTML
/// §7.5.2). A leading NUL keeps them out of every web-visible enumeration
/// while staying a valid property key; prototype accessors stay authoritative
/// and `property in event` holds through the prototype chain.
const H_VIEW: &str = "\0view";

const H_DETAIL: &str = "\0detail";

const H_RELATED: &str = "\0relatedTarget";

const H_SCREEN_X: &str = "\0screenX";

const H_SCREEN_Y: &str = "\0screenY";

const H_CLIENT_X: &str = "\0clientX";

const H_CLIENT_Y: &str = "\0clientY";

const H_BUTTON: &str = "\0button";

const H_BUTTONS: &str = "\0buttons";

const H_CTRL: &str = "\0ctrlKey";

const H_SHIFT: &str = "\0shiftKey";

const H_ALT: &str = "\0altKey";

const H_META: &str = "\0metaKey";

const H_KEY: &str = "\0key";

const H_CODE: &str = "\0code";

const H_LOCATION: &str = "\0location";

const H_REPEAT: &str = "\0repeat";

const H_COMPOSING: &str = "\0isComposing";

const H_KEYCODE: &str = "\0keyCode";

const H_CHARCODE: &str = "\0charCode";

const H_WHICH: &str = "\0which";

const H_DELTAX: &str = "\0deltaX";

const H_DELTAY: &str = "\0deltaY";

const H_DELTAZ: &str = "\0deltaZ";

const H_DELTAMODE: &str = "\0deltaMode";

const H_DATA: &str = "\0data";

const H_INPUT_TYPE: &str = "\0inputType";

const H_MESSAGE: &str = "\0message";

const H_FILENAME: &str = "\0filename";

const H_LINENO: &str = "\0lineno";

const H_COLNO: &str = "\0colno";

const H_ERROR: &str = "\0error";

const H_TRANS_PROPERTY: &str = "\0propertyName";

const H_TRANS_ELAPSED: &str = "\0elapsedTime";

const H_TRANS_PSEUDO: &str = "\0pseudoElement";

/// One host-generated mouse event kind fired into a realm.
///
/// Spec: WHATWG HTML §6.5 (activation behavior is the embedder's to run) and
/// UI Events §3.2/§5.3 (`mousedown`, `mouseup`, `click`; `MouseEvent`).
/// The bits a `MouseEvent` needs beyond the type — coordinates, button,
/// buttons — are call arguments, so this stays a plain discriminator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostMouseEvent {
    /// `mousedown`: the primary button went down.
    Down,
    /// `mouseup`: the primary button went up.
    Up,
    /// `click`: the activation click, fired after the matching mouse-up.
    Click,
}
