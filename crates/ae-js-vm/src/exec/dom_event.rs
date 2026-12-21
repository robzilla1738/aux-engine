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

use ae_gc::Gc;

use super::exec_run::{fail_gc, write_slot};
use super::window_event::WINDOW_TARGET_KEY;
use super::{CallMode, Fail, Interp, NativeRoot, PKey, Val, host};
use crate::cell::{JsCell, KIND_DOM_EVENT};
use crate::native::{
    DOM_ANIMATION_EVENT_PROTO_ROOT, DOM_CUSTOM_EVENT_PROTO_ROOT, DOM_DOCUMENT_ROOT,
    DOM_ERROR_EVENT_PROTO_ROOT, DOM_EVENT_HANDLER_ROOT, DOM_EVENT_PROTO_ROOT, DOM_LAST_ERROR_ROOT,
    DOM_LISTENERS_ROOT, DOM_TRANSITION_EVENT_PROTO_ROOT, apply_new_target,
};
use crate::value;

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

/// Whether `type_name` is a CSS Animations Level 1 §4.2 lifecycle event
/// (including legacy `webkitAnimation*` aliases).
pub(crate) fn is_animation_event_type(type_name: &str) -> bool {
    matches!(
        type_name,
        "animationstart"
            | "animationiteration"
            | "animationend"
            | "animationcancel"
            | "webkitAnimationStart"
            | "webkitAnimationIteration"
            | "webkitAnimationEnd"
    )
}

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

impl<'gc> Interp<'gc> {
    /// The receiver as a DOM event cell, with the Web IDL brand check.
    pub(super) fn dom_event_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_EVENT {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    /// The `Event` argument, with the Web IDL typed-argument message.
    fn dom_event_argument(&mut self, value: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Err(self.type_error("parameter is not of type 'Event'"));
        };
        if self.kind(cell)? != KIND_DOM_EVENT {
            return Err(self.type_error("parameter is not of type 'Event'"));
        }
        Ok(cell)
    }

    fn dom_event_flags(&mut self, cell: Gc<'gc, JsCell>) -> Result<u32, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.primitive_id)
    }

    fn dom_event_set_flags(&mut self, cell: Gc<'gc, JsCell>, flags: u32) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell_payload(cell, |object| object.primitive_id = flags)
            .map_err(fail_gc)
    }

    pub(super) fn dom_event_flag(
        &mut self,
        cell: Gc<'gc, JsCell>,
        flag: u32,
    ) -> Result<bool, Fail<'gc>> {
        Ok(self.dom_event_flags(cell)? & flag != 0)
    }

    fn dom_event_set_flag(
        &mut self,
        cell: Gc<'gc, JsCell>,
        flag: u32,
        on: bool,
    ) -> Result<(), Fail<'gc>> {
        let mut flags = self.dom_event_flags(cell)?;
        if on {
            flags |= flag;
        } else {
            flags &= !flag;
        }
        self.dom_event_set_flags(cell, flags)
    }

    /// `eventPhase` currently stored on the event.
    fn dom_event_phase(&mut self, cell: Gc<'gc, JsCell>) -> Result<u32, Fail<'gc>> {
        Ok((self.dom_event_flags(cell)? & PHASE_MASK) >> PHASE_SHIFT)
    }

    fn dom_event_set_phase(&mut self, cell: Gc<'gc, JsCell>, phase: u32) -> Result<(), Fail<'gc>> {
        let mut flags = self.dom_event_flags(cell)?;
        flags &= !PHASE_MASK;
        flags |= (phase & 3) << PHASE_SHIFT;
        self.dom_event_set_flags(cell, flags)
    }

    /// `target` (slot 0) or `currentTarget` (slot 1) as a dispatch key.
    ///
    /// A key is the empty string while the slot is unset, a decimal host handle
    /// for a node, or [`WINDOW_TARGET_KEY`] for the realm global.
    fn dom_event_target_key(
        &mut self,
        cell: Gc<'gc, JsCell>,
        slot: usize,
    ) -> Result<String, Fail<'gc>> {
        Ok(self
            .scope
            .get(cell)
            .map_err(fail_gc)?
            .keys_slice()
            .get(slot)
            .cloned()
            .unwrap_or_default())
    }

    fn dom_event_set_target_key(
        &mut self,
        cell: Gc<'gc, JsCell>,
        slot: usize,
        key: Option<&str>,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(cell, |object, _| {
                let keys = &mut object.extra_mut().keys;
                while keys.len() <= slot {
                    keys.push(String::new());
                }
                if let Some(text) = keys.get_mut(slot) {
                    text.clear();
                    if let Some(key) = key {
                        text.push_str(key);
                    }
                }
            })
            .map_err(fail_gc)
    }

    /// Resolves a stored dispatch key to the object it denotes.
    fn dom_event_target_value(&mut self, key: &str) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        self.dom_event_key_value(key)
    }

    /// `CustomEvent.detail`; `undefined` for a plain `Event`.
    pub(super) fn dom_event_detail(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let imm = self.scope.get(cell).map_err(fail_gc)?.promise_result_imm();
        match self
            .scope
            .read_field(cell, JsCell::promise_result_field)
            .map_err(fail_gc)?
        {
            Some(detail) => Ok(Val::from_cell(detail)),
            None => Ok(Val::bits(imm)),
        }
    }

    pub(crate) fn dom_event_set_detail(
        &mut self,
        cell: Gc<'gc, JsCell>,
        detail: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(cell, |object, token| {
                write_slot(token, &mut object.extra_mut().promise_result, detail);
            })
            .map_err(fail_gc)
    }

    /// `Event(type, eventInitDict)` / `CustomEvent(type, customEventInitDict)`.
    ///
    /// Spec: WHATWG DOM §2.2 (`Event` constructor) and §2.4 (`CustomEvent`
    /// constructor). Calling either constructor without `new` is a `TypeError`;
    /// an empty type is a valid `DOMString`.
    pub(crate) fn dom_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        custom: bool,
        message: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let name = if custom {
            "CustomEvent"
        } else if message {
            "MessageEvent"
        } else {
            "Event"
        };
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error(&format!("Constructor {name} requires 'new'")));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = match dictionary {
            Some(dictionary) => (
                self.dom_dictionary_bool(dictionary, "bubbles")?,
                self.dom_dictionary_bool(dictionary, "cancelable")?,
                self.dom_dictionary_bool(dictionary, "composed")?,
            ),
            None => (false, false, false),
        };
        // Spec: WHATWG DOM §2.4 (`CustomEvent.detail`) and WHATWG HTML §7.3.2
        // (`MessageEvent.data`) share the hidden value slot.
        let detail = if custom || message {
            let member = if message { "data" } else { "detail" };
            match dictionary {
                Some(dictionary) => {
                    let value = self.get_str(dictionary, member)?;
                    if self.is_undefined(value) {
                        Val::null()
                    } else {
                        value
                    }
                }
                None => Val::null(),
            }
        } else {
            Val::undef()
        };
        let mut flags = 0;
        if bubbles {
            flags |= FLAG_BUBBLES;
        }
        if cancelable {
            flags |= FLAG_CANCELABLE;
        }
        if composed {
            flags |= FLAG_COMPOSED;
        }
        flags |= FLAG_INITIALIZED;
        let proto_root = if custom {
            DOM_CUSTOM_EVENT_PROTO_ROOT
        } else {
            DOM_EVENT_PROTO_ROOT
        };
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(proto_root)
            .map_err(fail_gc)?;
        let time_stamp = self.dom_event_next_time_stamp()?;
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.proto = token.field(proto);
            object.primitive_id = flags;
            object.text = type_name;
            object.number = time_stamp;
            object
        })?;
        let event = Val::from_cell(cell);
        self.dom_event_attach_own_is_trusted(event)?;
        if custom || message {
            self.dom_event_set_detail(cell, detail)?;
        }
        apply_new_target(self, event, new_target)
    }

    /// The next deterministic event timestamp.
    ///
    /// This tier has no wall clock, so the realm exposes a monotonic virtual
    /// millisecond counter: every constructed event gets a strictly larger
    /// `timeStamp`, which is what `Event-constructors` requires while staying
    /// reproducible across runs.
    pub(super) fn dom_event_next_time_stamp(&mut self) -> Result<f64, Fail<'gc>> {
        Ok((self.performance.now_ms() * 200.0).floor() / 200.0)
    }

    /// Gives one event its own `isTrusted` accessor.
    ///
    /// Spec: WHATWG DOM §2.2 `[LegacyUnforgeable] readonly attribute boolean
    /// isTrusted`. The getter is the same function object as the one on
    /// `Event.prototype`, so two events report identical descriptors.
    pub(crate) fn dom_event_attach_own_is_trusted(
        &mut self,
        event: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let cache = self.dom_cache_value()?;
        let getter = self.get_str(cache, "event.isTrusted.getter")?;
        if getter.cell.is_none() {
            return Err(host("Event prototype lost the isTrusted getter"));
        }
        self.def_accessor_with_configurable(
            event,
            &PKey::Str("isTrusted".to_owned()),
            Some(getter),
            None,
            true,
            false,
        )
    }

    pub(super) fn dom_dictionary(
        &mut self,
        value: Val<'gc>,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if self.is_nullish(value) {
            return Ok(None);
        }
        if self.is_object(value)? {
            return Ok(Some(value));
        }
        Err(self.type_error("The event init argument is not an object"))
    }

    fn dom_dictionary_bool(&mut self, dictionary: Val<'gc>, name: &str) -> Result<bool, Fail<'gc>> {
        let value = self.get_str(dictionary, name)?;
        self.to_boolean(value)
    }

    /// `Event.initEvent(type, bubbles, cancelable)` (legacy).
    ///
    /// Spec: WHATWG DOM §2.2. A no-op while the event is being dispatched, so
    /// a listener cannot re-initialize the running event; otherwise the whole
    /// event state returns to the initialized defaults.
    pub(crate) fn dom_event_init_event(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        bubbles: Val<'gc>,
        cancelable: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let cell = self.dom_event_cell(this)?;
        let type_name = self.to_string(type_arg)?;
        let bubbles = self.to_boolean(bubbles)?;
        let cancelable = self.to_boolean(cancelable)?;
        if self.dom_event_flag(cell, FLAG_DISPATCHING)? {
            return Ok(Val::undef());
        }
        self.dom_event_initialize(cell, &type_name, bubbles, cancelable)?;
        Ok(Val::undef())
    }

    /// `CustomEvent.initCustomEvent(type, bubbles, cancelable, detail)`.
    ///
    /// Spec: WHATWG DOM §2.4. Same dispatch guard as `initEvent`, plus the
    /// `detail` slot; an omitted `detail` defaults to `null`.
    pub(crate) fn dom_event_init_custom_event(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        bubbles: Val<'gc>,
        cancelable: Val<'gc>,
        detail: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let cell = self.dom_event_cell(this)?;
        let type_name = self.to_string(type_arg)?;
        let bubbles = self.to_boolean(bubbles)?;
        let cancelable = self.to_boolean(cancelable)?;
        if self.dom_event_flag(cell, FLAG_DISPATCHING)? {
            return Ok(Val::undef());
        }
        self.dom_event_initialize(cell, &type_name, bubbles, cancelable)?;
        let detail = if arg_count < 4 { Val::null() } else { detail };
        self.dom_event_set_detail(cell, detail)?;
        Ok(Val::undef())
    }

    /// The "initialize event" steps (WHATWG DOM §2.2).
    ///
    /// Unsets stop propagation, stop immediate propagation, and the canceled
    /// flag; sets `isTrusted` false; clears `target`; and stores the new type,
    /// `bubbles`, and `cancelable` values.
    pub(super) fn dom_event_initialize(
        &mut self,
        cell: Gc<'gc, JsCell>,
        type_name: &str,
        bubbles: bool,
        cancelable: bool,
    ) -> Result<(), Fail<'gc>> {
        let mut flags = self.dom_event_flags(cell)?;
        flags &= !(FLAG_STOP | FLAG_STOP_IMMEDIATE | FLAG_DEFAULT_PREVENTED | FLAG_TRUSTED);
        flags &= !PHASE_MASK;
        flags |= FLAG_INITIALIZED;
        if bubbles {
            flags |= FLAG_BUBBLES;
        } else {
            flags &= !FLAG_BUBBLES;
        }
        if cancelable {
            flags |= FLAG_CANCELABLE;
        } else {
            flags &= !FLAG_CANCELABLE;
        }
        self.dom_event_set_flags(cell, flags)?;
        self.scope
            .mutate_cell_payload(cell, |object| type_name.clone_into(&mut object.text))
            .map_err(fail_gc)?;
        self.dom_event_set_target_key(cell, 0, None)
    }

    pub(crate) fn dom_event_prevent_default(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        // Spec: WHATWG DOM §2.9, set the canceled flag. A passive listener's
        // `preventDefault` is a no-op, as is a non-cancelable event's.
        if self.dom_event_flag(cell, FLAG_CANCELABLE)?
            && !self.dom_event_flag(cell, FLAG_IN_PASSIVE)?
        {
            self.dom_event_set_flag(cell, FLAG_DEFAULT_PREVENTED, true)?;
        }
        Ok(Val::undef())
    }

    pub(crate) fn dom_event_stop_propagation(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        self.dom_event_set_flag(cell, FLAG_STOP, true)?;
        Ok(Val::undef())
    }

    pub(crate) fn dom_event_stop_immediate(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        self.dom_event_set_flag(cell, FLAG_STOP, true)?;
        self.dom_event_set_flag(cell, FLAG_STOP_IMMEDIATE, true)?;
        Ok(Val::undef())
    }

    /// `Event.composedPath()`. This tier has no shadow trees, so the path is
    /// the dispatch target's plain ancestor chain, plus the realm global when
    /// the chain reaches the realm document. The path is empty before a
    /// dispatch starts and after it completes (WHATWG DOM §2.9, dispatch sets
    /// the path to the empty list at the end).
    pub(crate) fn dom_event_composed_path(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        let array = self.new_array()?;
        if !self.dom_event_flag(cell, FLAG_DISPATCHING)? {
            return Ok(array);
        }
        let orig_val = self.get_str(Val::from_cell(cell), "\0origTargetKey")?;
        let key = if let Some(s) = self.primitive_string(orig_val)? {
            s
        } else {
            self.dom_event_target_key(cell, 0)?
        };
        if key.is_empty() {
            return Ok(array);
        }
        let type_name = self.scope.get(cell).map_err(fail_gc)?.text.clone();
        let composed = self.dom_event_flag(cell, FLAG_COMPOSED)?;
        let keys = self.dom_event_dispatch_keys_composed(&key, &type_name, composed)?;
        let current_key = self.dom_event_target_key(cell, 1)?;
        let current_closed_root = self.dom_closed_shadow_filter_root(&current_key)?;
        let mut out_idx = 0usize;
        for path_key in &keys {
            if let Some(allowed_handle) = current_closed_root
                && let Ok(h) = path_key.parse::<u64>()
                && self.dom_hidden_inside_closed_tree(h, allowed_handle)?
            {
                continue;
            }
            let Some(value) = self.dom_event_key_value(path_key)? else {
                return Err(host("DOM event path holds an empty key"));
            };
            self.set_str(array, &out_idx.to_string(), value, true)?;
            out_idx += 1;
        }
        Ok(array)
    }

    fn dom_uncomposed_root(&mut self, mut node: u64) -> Result<u64, Fail<'gc>> {
        while let Some(parent) = self.dom_host_call(|h| h.parent(node))? {
            node = parent;
        }
        Ok(node)
    }

    fn dom_key_in_shadow_tree(&mut self, key: &str) -> Result<bool, Fail<'gc>> {
        let Ok(handle) = key.parse::<u64>() else {
            return Ok(false);
        };
        let root = self.dom_uncomposed_root(handle)?;
        Ok(self.dom_host_call(|h| h.shadow_root_info(root))?.is_some())
    }

    fn dom_is_shadow_including_inclusive_ancestor(
        &mut self,
        ancestor: u64,
        mut node: u64,
    ) -> Result<bool, Fail<'gc>> {
        loop {
            if node == ancestor {
                return Ok(true);
            }
            if let Some(parent) = self.dom_host_call(|h| h.parent(node))? {
                node = parent;
                continue;
            }
            if let Some(info) = self.dom_host_call(|h| h.shadow_root_info(node))? {
                node = info.host;
                continue;
            }
            return Ok(false);
        }
    }

    /// WHATWG DOM §2.8: retarget `a` against `b_key`.
    fn dom_retarget_handle(&mut self, mut a: u64, b_key: Option<&str>) -> Result<u64, Fail<'gc>> {
        let b_handle = b_key.and_then(|k| k.parse::<u64>().ok());
        loop {
            let root = self.dom_uncomposed_root(a)?;
            let Some(info) = self.dom_host_call(|h| h.shadow_root_info(root))? else {
                return Ok(a);
            };
            if let Some(b) = b_handle
                && self.dom_is_shadow_including_inclusive_ancestor(root, b)?
            {
                return Ok(a);
            }
            a = info.host;
        }
    }

    fn dom_closed_shadow_filter_root(
        &mut self,
        current_key: &str,
    ) -> Result<Option<u64>, Fail<'gc>> {
        if current_key.is_empty() {
            return Ok(None);
        }
        Ok(Some(current_key.parse::<u64>().unwrap_or(u64::MAX)))
    }

    fn dom_hidden_inside_closed_tree(
        &mut self,
        mut candidate: u64,
        current_handle: u64,
    ) -> Result<bool, Fail<'gc>> {
        loop {
            let root = self.dom_uncomposed_root(candidate)?;
            let Some(info) = self.dom_host_call(|h| h.shadow_root_info(root))? else {
                return Ok(false);
            };
            if current_handle != u64::MAX
                && self.dom_is_shadow_including_inclusive_ancestor(root, current_handle)?
            {
                return Ok(false);
            }
            if info.mode == "closed" {
                return Ok(true);
            }
            candidate = info.host;
        }
    }

    pub(crate) fn dom_event_dispatch_keys(
        &mut self,
        target_key: &str,
        type_name: &str,
    ) -> Result<Vec<String>, Fail<'gc>> {
        self.dom_event_dispatch_keys_composed(target_key, type_name, false)
    }

    pub(crate) fn dom_event_dispatch_keys_composed(
        &mut self,
        target_key: &str,
        type_name: &str,
        composed: bool,
    ) -> Result<Vec<String>, Fail<'gc>> {
        let single = target_key == WINDOW_TARGET_KEY
            || super::dom_events_target::dom_key_is_event_target(target_key);
        if single {
            return Ok(vec![target_key.to_owned()]);
        }
        let target = target_key
            .parse::<u64>()
            .map_err(|_| host("DOM event holds a corrupt handle"))?;
        let mut handles = Vec::new();
        let mut cur = target;
        loop {
            handles.push(cur);
            if let Some(parent) = self.dom_host_call(|h| h.parent(cur))? {
                cur = parent;
                continue;
            }
            if composed && let Some(info) = self.dom_host_call(|h| h.shadow_root_info(cur))? {
                cur = info.host;
                continue;
            }
            break;
        }
        let append_window = type_name != "load"
            && handles.last().copied() == Some(self.dom_primary_document_handle()?);
        let mut keys: Vec<String> = handles
            .into_iter()
            .map(|handle| handle.to_string())
            .collect();
        if append_window {
            keys.push(WINDOW_TARGET_KEY.to_owned());
        }
        Ok(keys)
    }

    /// The realm document's host handle.
    pub(crate) fn dom_primary_document_handle(&mut self) -> Result<u64, Fail<'gc>> {
        let cell = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_DOCUMENT_ROOT)
            .map_err(fail_gc)?;
        self.dom_cell_handle(cell)
    }

    pub(crate) fn dom_event_type(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        let type_name = self.scope.get(cell).map_err(fail_gc)?.text.clone();
        self.new_string(&type_name)
    }

    pub(crate) fn dom_event_target(
        &mut self,
        this: Val<'gc>,
        current: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        let key = self.dom_event_target_key(cell, usize::from(current))?;
        match self.dom_event_target_value(&key)? {
            Some(value) => Ok(value),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_event_phase_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        let phase = self.dom_event_phase(cell)?;
        Ok(Val::number(f64::from(phase)))
    }

    pub(crate) fn dom_event_bubbles(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        Ok(Val::bool(self.dom_event_flag(cell, FLAG_BUBBLES)?))
    }

    /// `Event.composed` (WHATWG DOM §2.9): `EventInit.composed`, set by the
    /// constructor, `initEvent`, or a host-fired event.
    pub(crate) fn dom_event_composed(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        Ok(Val::bool(self.dom_event_flag(cell, FLAG_COMPOSED)?))
    }

    pub(crate) fn dom_event_cancelable(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        Ok(Val::bool(self.dom_event_flag(cell, FLAG_CANCELABLE)?))
    }

    pub(crate) fn dom_event_default_prevented(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        Ok(Val::bool(
            self.dom_event_flag(cell, FLAG_DEFAULT_PREVENTED)?,
        ))
    }

    pub(crate) fn dom_event_is_trusted(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        Ok(Val::bool(self.dom_event_flag(cell, FLAG_TRUSTED)?))
    }

    pub(crate) fn dom_event_time_stamp(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        // Deterministic tier: there is no monotonic clock, so every event
        // reports the epoch-relative origin as 0 (documented in the lane).
        let time_stamp = self.scope.get(cell).map_err(fail_gc)?.number;
        Ok(Val::number(time_stamp))
    }

    pub(crate) fn dom_event_detail_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        self.dom_event_detail(cell)
    }

    pub(crate) fn dom_event_cancel_bubble(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        Ok(Val::bool(self.dom_event_flag(cell, FLAG_STOP)?))
    }

    pub(crate) fn dom_event_set_cancel_bubble(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        let stop = self.to_boolean(value)?;
        if stop {
            self.dom_event_set_flag(cell, FLAG_STOP, true)?;
        }
        Ok(Val::undef())
    }

    pub(crate) fn dom_event_return_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        Ok(Val::bool(
            !self.dom_event_flag(cell, FLAG_DEFAULT_PREVENTED)?,
        ))
    }

    pub(crate) fn dom_event_set_return_value(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        if !self.to_boolean(value)?
            && self.dom_event_flag(cell, FLAG_CANCELABLE)?
            && !self.dom_event_flag(cell, FLAG_IN_PASSIVE)?
        {
            self.dom_event_set_flag(cell, FLAG_DEFAULT_PREVENTED, true)?;
        }
        Ok(Val::undef())
    }

    /// `EventTarget.addEventListener(type, callback, options)`.
    ///
    /// Spec: WHATWG DOM §2.7. `options` is a boolean `capture` or a dictionary
    /// with `capture` and `once`. A duplicate `(type, callback, capture)`
    /// registration is a no-op (WHATWG DOM §2.7), and `once` is implemented by
    /// removing the record before invoking the callback.
    pub(crate) fn dom_add_listener(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        callback: Val<'gc>,
        options: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        let handle = self.dom_handle(this)?;
        let default_passive_target = self.dom_node_default_passive_target(handle)?;
        let key = handle.to_string();
        self.dom_add_listener_for(&key, default_passive_target, type_arg, callback, options)
    }

    /// `addEventListener` for one listener-registry key.
    ///
    /// Spec: WHATWG DOM §2.7. A node registers under its decimal host handle,
    /// the `Window` target (`exec/window_event.rs`) under
    /// [`WINDOW_TARGET_KEY`], and an author-created `EventTarget` under its
    /// opaque key, so every target shares the duplicate, `once`, `passive`, and
    /// signal rules.
    ///
    /// `default_passive_target` is true when this target belongs to the
    /// default-passive set (a `Window`, a `Document`, the document element, or
    /// the body element); the event type is tested here because the type is
    /// converted inside this method.
    pub(crate) fn dom_add_listener_for(
        &mut self,
        key: &str,
        default_passive_target: bool,
        type_arg: Val<'gc>,
        callback: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let type_name = self.to_string(type_arg)?;
        let callback = self.dom_listener_callback(callback)?;
        let options = self.dom_listener_options(options)?;
        // Spec: WHATWG DOM §3.3.2, an already-aborted signal never adds.
        if let Some(signal) = options.signal
            && self.abort_value_aborted(signal)?
        {
            return Ok(Val::undef());
        }
        let Some(callback) = callback else {
            return Ok(Val::undef());
        };
        let capture = options.capture;
        let passive = options
            .passive
            .unwrap_or_else(|| Self::dom_default_passive(&type_name, default_passive_target));
        let mut flags = 0;
        if capture {
            flags |= LISTENER_CAPTURE;
        }
        if options.once {
            flags |= LISTENER_ONCE;
        }
        if passive {
            flags |= LISTENER_PASSIVE;
        }
        let existing = self.dom_listener_snapshot(key, &type_name)?;
        // WHATWG DOM §2.7: adding an event listener with the same type,
        // callback, and capture flag as an existing non-removed listener is a
        // no-op. An IDL handler has its own wrapper identity, even when its
        // current value is the same function as an ordinary listener.
        for record in existing {
            if record.cell.is_none() {
                continue;
            }
            let record_flags = self.dom_record_flags(record)?;
            if u32::from(record_flags & LISTENER_CAPTURE != 0) != u32::from(capture)
                || record_flags & (LISTENER_REMOVED | LISTENER_IDL_HANDLER) != 0
            {
                continue;
            }
            let registered = self.get_str(record, "2")?;
            if self.same_value(registered, callback)? {
                return Ok(Val::undef());
            }
        }
        self.with_native_roots(|vm| {
            let cb_root = vm.root_native(callback);
            let sig_root = vm.root_native(options.signal.unwrap_or_else(Val::undef));
            let registry = vm.dom_listener_registry()?;
            let reg_root = vm.root_native(registry);
            let record = vm.new_array()?;
            let rec_root = vm.root_native(record);
            let handle_text = vm.new_string(key)?;
            vm.set_str(rec_root.get(vm), "0", handle_text, true)?;
            let type_value = vm.new_string(&type_name)?;
            vm.set_str(rec_root.get(vm), "1", type_value, true)?;
            vm.set_str(rec_root.get(vm), "2", cb_root.get(vm), true)?;
            vm.set_str(
                rec_root.get(vm),
                RECORD_FLAGS_SLOT,
                Val::number(f64::from(flags)),
                true,
            )?;
            vm.set_str(rec_root.get(vm), RECORD_SIGNAL_SLOT, sig_root.get(vm), true)?;
            let index = vm.dom_listener_count(reg_root.get(vm))?;
            vm.set_str(reg_root.get(vm), &index.to_string(), rec_root.get(vm), true)?;
            vm.dom_listener_bucket_push(reg_root.get(vm), key, &type_name, rec_root.get(vm))?;
            if is_animation_event_type(&type_name) {
                vm.has_animation_event_listeners = true;
            }
            Ok(Val::undef())
        })
    }

    /// `EventTarget.removeEventListener(type, callback, options)`.
    ///
    /// Spec: WHATWG DOM §2.7, remove an event listener. Only `capture` is
    /// compared; the first matching record loses its `removed` flag.
    pub(crate) fn dom_remove_listener(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        callback: Val<'gc>,
        options: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        let key = self.dom_handle(this)?.to_string();
        self.dom_remove_listener_for(&key, type_arg, callback, options)
    }

    /// `removeEventListener` for one listener-registry key.
    ///
    /// Spec: WHATWG DOM §2.7, remove an event listener. Only `capture` is
    /// read from `options`; the first matching record loses its `removed`
    /// flag.
    pub(crate) fn dom_remove_listener_for(
        &mut self,
        key: &str,
        type_arg: Val<'gc>,
        callback: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let type_name = self.to_string(type_arg)?;
        let callback = self.dom_listener_callback(callback)?;
        let capture = self.dom_remove_listener_capture(options)?;
        let Some(callback) = callback else {
            return Ok(Val::undef());
        };
        let capture = u32::from(capture);
        let records = self.dom_listener_snapshot(key, &type_name)?;
        for record in records {
            if record.cell.is_none() {
                continue;
            }
            let record_flags = self.dom_record_flags(record)?;
            if record_flags & (LISTENER_REMOVED | LISTENER_IDL_HANDLER) != 0 {
                continue;
            }
            if u32::from(record_flags & LISTENER_CAPTURE != 0) != capture {
                continue;
            }
            let registered = self.get_str(record, "2")?;
            if !self.same_value(registered, callback)? {
                continue;
            }
            self.dom_set_record_flags(record, record_flags | LISTENER_REMOVED)?;
            break;
        }
        Ok(Val::undef())
    }

    /// `EventTarget.dispatchEvent(event)`, returning `!defaultPrevented`.
    ///
    /// Spec: WHATWG DOM §2.9, dispatch.
    pub(crate) fn dom_dispatch_event(
        &mut self,
        this: Val<'gc>,
        event: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let target = self.dom_handle(this)?;
        let event_cell = self.dom_event_argument(event)?;
        let type_name = self.scope.get(event_cell).map_err(fail_gc)?.text.clone();
        let composed = self.dom_event_flag(event_cell, FLAG_COMPOSED)?;
        let path =
            self.dom_event_dispatch_keys_composed(&target.to_string(), &type_name, composed)?;
        self.dom_dispatch_path(event, &path)
    }

    /// The WHATWG DOM §2.9 dispatch algorithm over `path`, target first, with
    /// `Window.event` tracking (WHATWG HTML §7.3).
    ///
    /// When the global's `event` is `undefined`, it is set to the event being
    /// dispatched and restored afterwards (nesting leaves the outer event in
    /// place); an author-replaced value is never touched.
    pub(crate) fn dom_dispatch_path(
        &mut self,
        event: Val<'gc>,
        path: &[String],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_dispatch_path_tracked(event, path, false)
    }

    /// Host dispatch over `path`, preserving the trusted bit.
    ///
    /// Spec: WHATWG DOM §2.9 — only a script `dispatchEvent` clears
    /// `isTrusted`; host-fired events (load, transitionend) stay trusted.
    pub(crate) fn dom_dispatch_path_host_trusted(
        &mut self,
        event: Val<'gc>,
        path: &[String],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_dispatch_path_tracked(event, path, true)
    }

    fn dom_dispatch_path_tracked(
        &mut self,
        event: Val<'gc>,
        path: &[String],
        keep_trusted: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let event = vm.root_native(event);
            let window = vm.window_object()?;
            let window = vm.root_native(window);
            let previous = vm.get_str(window.get(vm), "\0currentEvent")?;
            let previous = vm.root_native(previous);
            if let Some(win_cell) = window.get(vm).cell {
                vm.def_val(
                    win_cell,
                    &PKey::Str("\0currentEvent".to_owned()),
                    event.get(vm),
                    true,
                    false,
                    true,
                )?;
            }
            let result = vm.dom_dispatch_path_inner(event.get(vm), path, keep_trusted);
            if let Some(win_cell) = window.get(vm).cell {
                let restore = vm.def_val(
                    win_cell,
                    &PKey::Str("\0currentEvent".to_owned()),
                    previous.get(vm),
                    true,
                    false,
                    true,
                );
                match (result, restore) {
                    (Ok(value), Ok(())) => Ok(value),
                    (Err(fail), _) => Err(fail),
                    (Ok(_), Err(fail)) => Err(fail),
                }
            } else {
                result
            }
        })
    }

    /// The WHATWG DOM §2.9 dispatch algorithm over `path`, target first.
    ///
    /// A path entry is a listener-registry key: a decimal host handle for a
    /// node, or [`WINDOW_TARGET_KEY`] for the realm global. A node dispatch
    /// builds the ancestor chain; the `Window` target passes a single entry,
    /// so its capture and bubble listeners both run `AT_TARGET`.
    fn dom_dispatch_path_inner(
        &mut self,
        event: Val<'gc>,
        path: &[String],
        keep_trusted: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let event = vm.root_native(event);
            let event_cell = vm.dom_event_argument(event.get(vm))?;
            if vm.dom_event_flag(event_cell, FLAG_DISPATCHING)? {
                return Err(
                    vm.dom_exception("InvalidStateError", "The event is already being dispatched")
                );
            }
            if !vm.dom_event_flag(event_cell, FLAG_INITIALIZED)? {
                return Err(
                    vm.dom_exception("InvalidStateError", "The event has not been initialized")
                );
            }
            let type_name = vm.scope.get(event_cell).map_err(fail_gc)?.text.clone();
            // Spec: WHATWG DOM §2.9 dispatch step 1 and §2.9 dispatchEvent step 2:
            // mark the event running, drop the trusted bit for a script dispatch
            // (a script dispatch is never trusted; host dispatch keeps it), and
            // leave the stop flags as they are — an event that was stopped before
            // dispatch runs no listener and is cleared at the end. The canceled
            // (`defaultPrevented`) flag persists across dispatches, as in the spec.
            let mut flags = (vm.dom_event_flags(event_cell)? & !(PHASE_MASK | FLAG_DISPATCHING))
                | FLAG_DISPATCHING;
            if !keep_trusted {
                flags &= !FLAG_TRUSTED;
            }
            vm.dom_event_set_flags(event_cell, flags)?;
            let orig_target_key = path.first().cloned().unwrap_or_default();
            let orig_target_str = vm.new_string(&orig_target_key)?;
            vm.def_val(
                event_cell,
                &PKey::Str("\0origTargetKey".to_owned()),
                orig_target_str,
                true,
                false,
                true,
            )?;
            vm.dom_event_set_target_key(event_cell, 0, path.first().map(String::as_str))?;
            vm.dom_event_set_target_key(event_cell, 1, None)?;

            let orig_related_val = vm.dom_ui_load(event.get(vm), H_RELATED)?;
            let orig_related_root = vm.root_native(orig_related_val);
            let orig_related_handle = if let Some(rel_cell) = orig_related_val.cell
                && vm.kind(rel_cell)? == crate::cell::KIND_DOM_NODE
            {
                Some(vm.dom_cell_handle(rel_cell)?)
            } else {
                None
            };
            let orig_target_handle = orig_target_key.parse::<u64>().ok();

            if let (Some(th), Some(rh)) = (orig_target_handle, orig_related_handle) {
                let rt = vm.dom_retarget_handle(rh, Some(&orig_target_key))?;
                if rt == th {
                    let event_cell = vm.dom_event_argument(event.get(vm))?;
                    let mut clean = vm.dom_event_flags(event_cell)?;
                    clean &= !(FLAG_DISPATCHING
                        | PHASE_MASK
                        | FLAG_STOP
                        | FLAG_STOP_IMMEDIATE
                        | FLAG_IN_PASSIVE);
                    vm.dom_event_set_flags(event_cell, clean)?;
                    vm.dom_event_set_target_key(event_cell, 0, None)?;
                    vm.dom_event_set_target_key(event_cell, 1, None)?;
                    return Ok(Val::bool(clean & FLAG_DEFAULT_PREVENTED == 0));
                }
            }

            // Trusted pointer activation belongs to the embedder. Script-generated
            // clicks run WHATWG DOM §2.9 single-activation-target selection.
            let activation =
                if !keep_trusted && type_name == "click" && flags & FLAG_MOUSE_EVENT != 0 {
                    vm.select_and_pre_activate(path, flags & FLAG_BUBBLES != 0)?
                } else {
                    None
                };

            let prepare_item = |vm: &mut Interp<'gc>, key: &str| -> Result<bool, Fail<'gc>> {
                let ec = vm.dom_event_argument(event.get(vm))?;
                let retargeted_t = if let Some(th) = orig_target_handle {
                    Some(vm.dom_retarget_handle(th, Some(key))?)
                } else {
                    None
                };
                if let Some(rt_h) = retargeted_t {
                    vm.dom_event_set_target_key(ec, 0, Some(&rt_h.to_string()))?;
                } else {
                    vm.dom_event_set_target_key(ec, 0, Some(&orig_target_key))?;
                }
                if let Some(rh) = orig_related_handle {
                    let rt_r = vm.dom_retarget_handle(rh, Some(key))?;
                    if retargeted_t == Some(rt_r) && orig_target_handle != Some(rh) {
                        return Ok(false);
                    }
                    let wrapped = if vm.dom_host_call(|h| h.shadow_root_info(rt_r))?.is_some() {
                        vm.dom_shadow_wrap(rt_r)?
                    } else {
                        vm.dom_wrap(rt_r)?
                    };
                    let ec = vm.dom_event_argument(event.get(vm))?;
                    vm.dom_ui_store(ec, H_RELATED, wrapped)?;
                }
                Ok(true)
            };

            let is_trusted_event = flags & FLAG_TRUSTED != 0;
            let legacy_type = is_trusted_event
                .then(|| Self::legacy_webkit_event_type(&type_name))
                .flatten();
            let on_attr = Self::dom_event_handler_type_is_attributable(&type_name)
                .then(|| format!("on{}", type_name.to_ascii_lowercase()));
            let legacy_on_attr = legacy_type
                .filter(|lt| Self::dom_event_handler_type_is_attributable(lt))
                .map(|lt| format!("on{}", lt.to_ascii_lowercase()));

            // Capture phase: root -> target's parent.
            for key in path.iter().skip(1).rev() {
                let ec = vm.dom_event_argument(event.get(vm))?;
                if vm.dom_event_flag(ec, FLAG_STOP)? {
                    break;
                }
                if !vm.dom_path_step_has_work(
                    key,
                    &type_name,
                    legacy_type,
                    None,
                    None,
                    ListenerPhase::Capturing,
                )? {
                    continue;
                }
                if prepare_item(vm, key)? {
                    let phase = if orig_target_handle.is_some_and(|th| {
                        key.parse::<u64>().ok() == vm.dom_retarget_handle(th, Some(key)).ok()
                    }) {
                        PHASE_AT_TARGET
                    } else {
                        1
                    };
                    vm.dom_invoke_path_item(
                        event,
                        key,
                        ListenerPhase::Capturing,
                        phase,
                        &type_name,
                    )?;
                }
            }
            // Target: capture listeners, then bubble listeners, both AT_TARGET.
            if let Some(key) = path.first() {
                let ec = vm.dom_event_argument(event.get(vm))?;
                if !vm.dom_event_flag(ec, FLAG_STOP)? {
                    let mut prepared = false;
                    let need_cap = vm.dom_path_step_has_work(
                        key,
                        &type_name,
                        legacy_type,
                        None,
                        None,
                        ListenerPhase::Capturing,
                    )?;
                    if need_cap && prepare_item(vm, key)? {
                        prepared = true;
                        vm.dom_invoke_path_item(
                            event,
                            key,
                            ListenerPhase::Capturing,
                            PHASE_AT_TARGET,
                            &type_name,
                        )?;
                    }
                    // Re-evaluate after capture: a capture listener on the
                    // target may add a bubble listener or call stopPropagation
                    // (WHATWG DOM §2.9).
                    let ec = vm.dom_event_argument(event.get(vm))?;
                    if !vm.dom_event_flag(ec, FLAG_STOP)? {
                        let need_bub = vm.dom_path_step_has_work(
                            key,
                            &type_name,
                            legacy_type,
                            on_attr.as_deref(),
                            legacy_on_attr.as_deref(),
                            ListenerPhase::Bubbling,
                        )?;
                        if need_bub && (prepared || prepare_item(vm, key)?) {
                            vm.dom_invoke_path_item(
                                event,
                                key,
                                ListenerPhase::Bubbling,
                                PHASE_AT_TARGET,
                                &type_name,
                            )?;
                        }
                    }
                }
            }
            // Bubble phase only when the event bubbles; the target already ran.
            let event_cell = vm.dom_event_argument(event.get(vm))?;
            if vm.dom_event_flag(event_cell, FLAG_BUBBLES)? {
                for key in path.iter().skip(1) {
                    let ec = vm.dom_event_argument(event.get(vm))?;
                    if vm.dom_event_flag(ec, FLAG_STOP)? {
                        break;
                    }
                    if !vm.dom_path_step_has_work(
                        key,
                        &type_name,
                        legacy_type,
                        on_attr.as_deref(),
                        legacy_on_attr.as_deref(),
                        ListenerPhase::Bubbling,
                    )? {
                        continue;
                    }
                    if prepare_item(vm, key)? {
                        let phase = if orig_target_handle.is_some_and(|th| {
                            key.parse::<u64>().ok() == vm.dom_retarget_handle(th, Some(key)).ok()
                        }) {
                            PHASE_AT_TARGET
                        } else {
                            3
                        };
                        vm.dom_invoke_path_item(
                            event,
                            key,
                            ListenerPhase::Bubbling,
                            phase,
                            &type_name,
                        )?;
                    }
                }
            }

            let post_target_key = if let Some(th) = orig_target_handle {
                vm.dom_retarget_handle(th, None)?.to_string()
            } else {
                orig_target_key
            };
            let event_cell = vm.dom_event_argument(event.get(vm))?;
            if orig_related_handle.is_some() {
                vm.dom_ui_store(event_cell, H_RELATED, orig_related_root.get(vm))?;
            }
            let mut final_flags = vm.dom_event_flags(event_cell)?;
            final_flags &= !FLAG_DISPATCHING;
            final_flags &= !PHASE_MASK;
            final_flags &= !FLAG_STOP_IMMEDIATE;
            final_flags &= !FLAG_STOP;
            final_flags &= !FLAG_IN_PASSIVE;
            vm.dom_event_set_flags(event_cell, final_flags)?;
            vm.dom_event_set_target_key(event_cell, 0, Some(&post_target_key))?;
            vm.dom_event_set_target_key(event_cell, 1, None)?;
            let accepted = final_flags & FLAG_DEFAULT_PREVENTED == 0;
            if let Some(activation) = activation {
                vm.finish_activation(activation, accepted)?;
            }
            Ok(Val::bool(accepted))
        })
    }

    /// Spec: WHATWG DOM §2.9 dispatch single-activation-target selection + legacy pre-activation.
    fn select_and_pre_activate(
        &mut self,
        path: &[String],
        bubbles: bool,
    ) -> Result<Option<ActivationTarget>, Fail<'gc>> {
        let click_target = path.first().and_then(|k| k.parse::<u64>().ok());
        for (index, key) in path.iter().enumerate() {
            if index != 0 && !bubbles {
                break;
            }
            let Ok(handle) = key.parse::<u64>() else {
                continue;
            };
            if self.dom_host_call(|h| h.node_type(handle))? != NODE_TYPE_ELEMENT {
                continue;
            }
            if self.dom_host_call(|h| h.namespace_uri(handle))?.as_deref()
                != Some(super::dom::HTML_NAMESPACE_URI)
            {
                continue;
            }
            let local = self.dom_host_call(|h| h.local_name(handle))?;
            match local.as_str() {
                "input" => {
                    let kind = self
                        .dom_host_call(|h| h.get_attribute(handle, "type"))?
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    match kind.as_str() {
                        "checkbox" | "radio" => {
                            let radio = kind == "radio";
                            let checked = self.dom_host_call(|h| h.control_checked(handle))?;
                            let previous_radio = if radio && !checked {
                                self.checked_radio_peer(handle)?
                            } else {
                                None
                            };
                            self.dom_host_call(|h| {
                                h.set_control_checked(handle, radio || !checked)
                            })?;
                            return Ok(Some(ActivationTarget::Checkable {
                                handle,
                                checked,
                                previous_radio,
                            }));
                        }
                        "submit" | "image" => {
                            return Ok(Some(ActivationTarget::FormSubmit { submitter: handle }));
                        }
                        "reset" => {
                            return Ok(Some(ActivationTarget::FormReset { control: handle }));
                        }
                        "button" | "color" | "file" => {
                            return Ok(Some(ActivationTarget::ButtonNoop));
                        }
                        _ => {}
                    }
                }
                "button" => {
                    let kind = self
                        .dom_host_call(|h| h.get_attribute(handle, "type"))?
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    match kind.as_str() {
                        "reset" => {
                            return Ok(Some(ActivationTarget::FormReset { control: handle }));
                        }
                        "button" => {
                            return Ok(Some(ActivationTarget::ButtonNoop));
                        }
                        _ => {
                            return Ok(Some(ActivationTarget::FormSubmit { submitter: handle }));
                        }
                    }
                }
                "a" | "area" => {
                    if self.dom_host_call(|h| h.has_attribute_ns(handle, None, "href"))? {
                        return Ok(Some(ActivationTarget::Hyperlink { handle }));
                    }
                }
                "summary" => {
                    if let Some(parent) = self.dom_host_call(|h| h.parent(handle))?
                        && self.dom_host_call(|h| h.node_type(parent))? == NODE_TYPE_ELEMENT
                        && self.dom_host_call(|h| h.local_name(parent))? == "details"
                        && self.dom_host_call(|h| h.namespace_uri(parent))?.as_deref()
                            == Some(super::dom::HTML_NAMESPACE_URI)
                        && self.is_first_summary_child(parent, handle)?
                    {
                        return Ok(Some(ActivationTarget::Summary { details: parent }));
                    }
                }
                "label" => {
                    if let Some(ct) = click_target {
                        return Ok(Some(ActivationTarget::Label {
                            label: handle,
                            click_target: ct,
                        }));
                    }
                }
                _ => {}
            }
        }
        Ok(None)
    }

    fn is_first_summary_child(&mut self, details: u64, summary: u64) -> Result<bool, Fail<'gc>> {
        let mut child = self.dom_host_call(|h| h.first_element_child(details))?;
        while let Some(c) = child {
            if self.dom_host_call(|h| h.local_name(c))? == "summary"
                && self.dom_host_call(|h| h.namespace_uri(c))?.as_deref()
                    == Some(super::dom::HTML_NAMESPACE_URI)
            {
                return Ok(c == summary);
            }
            child = self.dom_host_call(|h| h.next_element_sibling(c))?;
        }
        Ok(false)
    }

    /// Spec: WHATWG HTML §4.10.5.1.16 radio button group.
    fn checked_radio_peer(&mut self, handle: u64) -> Result<Option<u64>, Fail<'gc>> {
        let Some(name) = self
            .dom_host_call(|h| h.get_attribute(handle, "name"))?
            .filter(|name| !name.is_empty())
        else {
            return Ok(None);
        };
        let owner = self.dom_host_call(|h| h.form_owner(handle))?;
        let root = self
            .dom_ancestor_path(handle)?
            .last()
            .copied()
            .unwrap_or(handle);
        for peer in self.dom_host_call(|h| h.get_elements_by_tag_name(root, "input"))? {
            if peer != handle
                && self
                    .dom_host_call(|h| h.get_attribute(peer, "name"))?
                    .as_ref()
                    == Some(&name)
                && self
                    .dom_host_call(|h| h.get_attribute(peer, "type"))?
                    .is_some_and(|kind| kind.eq_ignore_ascii_case("radio"))
                && self.dom_host_call(|h| h.form_owner(peer))? == owner
                && self.dom_host_call(|h| h.control_checked(peer))?
            {
                return Ok(Some(peer));
            }
        }
        Ok(None)
    }

    fn finish_activation(
        &mut self,
        activation: ActivationTarget,
        accepted: bool,
    ) -> Result<(), Fail<'gc>> {
        match activation {
            ActivationTarget::Checkable {
                handle,
                checked,
                previous_radio,
            } => {
                if !accepted {
                    self.dom_host_call(|h| h.set_control_checked(handle, checked))?;
                    if let Some(peer) = previous_radio {
                        self.dom_host_call(|h| h.set_control_checked(peer, true))?;
                    }
                } else if self.is_connected_to_document(handle)? {
                    for name in ["input", "change"] {
                        let (_, event) = self.dom_ui_alloc(
                            name,
                            true,
                            false,
                            name == "input",
                            crate::native::DOM_EVENT_PROTO_ROOT,
                        )?;
                        let path = self.dom_event_dispatch_keys_composed(
                            &handle.to_string(),
                            name,
                            name == "input",
                        )?;
                        self.dom_dispatch_path_host_trusted(event, &path)?;
                    }
                }
            }
            ActivationTarget::ButtonNoop => {}
            ActivationTarget::FormSubmit { submitter } => {
                if accepted
                    && self.is_connected_to_document(submitter)?
                    && !self.dom_host_call(|h| h.control_disabled(submitter))?
                    && let Some(form) = self.dom_host_call(|h| h.form_owner(submitter))?
                    && self.is_connected_to_document(form)?
                {
                    let form_val = self.dom_wrap(form)?;
                    let sub_val = self.dom_wrap(submitter)?;
                    let _ = self.dom_form_request_submit(form_val, sub_val)?;
                }
            }
            ActivationTarget::FormReset { control } => {
                if accepted
                    && self.is_connected_to_document(control)?
                    && !self.dom_host_call(|h| h.control_disabled(control))?
                    && let Some(form) = self.dom_host_call(|h| h.form_owner(control))?
                    && self.is_connected_to_document(form)?
                {
                    let form_val = self.dom_wrap(form)?;
                    let _ = self.dom_form_reset(form_val)?;
                }
            }
            ActivationTarget::Summary { details } => {
                if accepted {
                    let is_open =
                        self.dom_host_call(|h| h.has_attribute_ns(details, None, "open"))?;
                    if is_open {
                        self.dom_host_call(|h| h.remove_attribute_ns(details, None, "open"))?;
                    } else {
                        self.dom_host_call(|h| h.set_attribute_ns(details, None, "open", ""))?;
                    }
                }
            }
            ActivationTarget::Hyperlink { handle } => {
                if accepted && self.is_connected_to_document(handle)? {
                    self.activate_hyperlink(handle)?;
                }
            }
            ActivationTarget::Label {
                label,
                click_target,
            } => {
                if accepted {
                    self.activate_label(label, click_target)?;
                }
            }
        }
        Ok(())
    }

    fn activate_hyperlink(&mut self, handle: u64) -> Result<(), Fail<'gc>> {
        let Some(raw) = self.dom_host_call(|h| h.get_attribute_ns(handle, None, "href"))? else {
            return Ok(());
        };
        let doc = self.dom_document_of(handle)?;
        let base = self.dom_document_base_url(doc, false)?;
        let Ok(url) = ae_url::Url::parse_with_base(&raw, Some(&base)) else {
            return Ok(());
        };
        if url.scheme() == "javascript" {
            let full = url.href();
            let encoded = full.strip_prefix("javascript:").unwrap_or("");
            let script = ae_url::percent_decode_str(encoded);
            if !script.is_empty() {
                match self.eval_global_source(&script) {
                    Ok(_) => {}
                    Err(Fail::Throw(err)) => self.dom_record_listener_error(err)?,
                    Err(fail) => return Err(fail),
                }
            }
            return Ok(());
        }
        let _ = self.nav_apply_url_navigation(&url.href(), false);
        Ok(())
    }

    fn eval_global_source(&mut self, source: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let win = self.window_object()?;
        let eval_fn = self.get_str(win, "eval")?;
        let code = self.new_string(source)?;
        self.call_value(eval_fn, Val::undef(), &[code], CallMode::Call)
    }

    fn is_interactive_content(&mut self, el: u64) -> Result<bool, Fail<'gc>> {
        if self.dom_host_call(|h| h.node_type(el))? != NODE_TYPE_ELEMENT {
            return Ok(false);
        }
        if self.dom_host_call(|h| h.namespace_uri(el))?.as_deref()
            != Some(super::dom::HTML_NAMESPACE_URI)
        {
            return Ok(false);
        }
        let local = self.dom_host_call(|h| h.local_name(el))?;
        let interactive = match local.as_str() {
            "button" | "details" | "embed" | "iframe" | "label" | "select" | "textarea" => true,
            "a" => self.dom_host_call(|h| h.has_attribute_ns(el, None, "href"))?,
            "audio" | "video" => {
                self.dom_host_call(|h| h.has_attribute_ns(el, None, "controls"))?
            }
            "img" | "object" => self.dom_host_call(|h| h.has_attribute_ns(el, None, "usemap"))?,
            "input" => !self
                .dom_host_call(|h| h.get_attribute(el, "type"))?
                .is_some_and(|t| t.eq_ignore_ascii_case("hidden")),
            _ => false,
        };
        Ok(interactive)
    }

    fn find_labeled_control(&mut self, label: u64) -> Result<Option<u64>, Fail<'gc>> {
        let is_labelable = |vm: &mut Self, el: u64| -> Result<bool, Fail<'gc>> {
            if vm.dom_host_call(|h| h.namespace_uri(el))?.as_deref()
                != Some(super::dom::HTML_NAMESPACE_URI)
            {
                return Ok(false);
            }
            let local = vm.dom_host_call(|h| h.local_name(el))?;
            Ok(match local.as_str() {
                "button" | "meter" | "output" | "progress" | "select" | "textarea" => true,
                "input" => !vm
                    .dom_host_call(|h| h.get_attribute(el, "type"))?
                    .is_some_and(|t| t.eq_ignore_ascii_case("hidden")),
                _ => false,
            })
        };
        if let Some(for_id) = self.dom_host_call(|h| h.get_attribute_ns(label, None, "for"))? {
            if for_id.is_empty() {
                return Ok(None);
            }
            let root = self.dom_uncomposed_root(label)?;
            if let Some(found) = self.dom_host_call(|h| h.get_element_by_id_in(root, &for_id))?
                && is_labelable(self, found)?
            {
                return Ok(Some(found));
            }
            return Ok(None);
        }
        for el in self.dom_host_call(|h| h.get_elements_by_tag_name(label, "*"))? {
            if is_labelable(self, el)? {
                return Ok(Some(el));
            }
        }
        Ok(None)
    }

    fn activate_label(&mut self, label: u64, click_target: u64) -> Result<(), Fail<'gc>> {
        let mut cur = click_target;
        while cur != label {
            if self.is_interactive_content(cur)? {
                return Ok(());
            }
            let Some(parent) = self.dom_host_call(|h| h.parent(cur))? else {
                break;
            };
            cur = parent;
        }
        let Some(control) = self.find_labeled_control(label)? else {
            return Ok(());
        };
        if click_target == control
            || self.dom_is_shadow_including_inclusive_ancestor(control, click_target)?
        {
            return Ok(());
        }
        let wrapped = self.dom_wrap(control)?;
        let _ = self.dom_click(wrapped)?;
        Ok(())
    }

    fn legacy_webkit_event_type(type_name: &str) -> Option<&'static str> {
        match type_name {
            "animationstart" => Some("webkitAnimationStart"),
            "animationiteration" => Some("webkitAnimationIteration"),
            "animationend" => Some("webkitAnimationEnd"),
            "transitionend" => Some("webkitTransitionEnd"),
            _ => None,
        }
    }

    fn dom_target_has_live_bucket_listener(
        &mut self,
        key: &str,
        type_name: &str,
        phase_filter: Option<ListenerPhase>,
    ) -> Result<bool, Fail<'gc>> {
        let registry = self.dom_listener_registry()?;
        let buckets = self.dom_listener_buckets(registry)?;
        let bucket_key = format!("{key}\0{type_name}");
        let bucket = self.get_str(buckets, &bucket_key)?;
        if bucket.cell.is_none() {
            return Ok(false);
        }
        let length = self.dom_listener_count(bucket)?;
        for index in 0..length {
            let record = self.get_str(bucket, &index.to_string())?;
            if record.cell.is_none() {
                continue;
            }
            let flags = self.dom_record_flags(record)?;
            if flags & LISTENER_REMOVED != 0 {
                continue;
            }
            let capture = flags & LISTENER_CAPTURE != 0;
            let matches_phase = match phase_filter {
                Some(ListenerPhase::Capturing) => capture,
                Some(ListenerPhase::Bubbling) => !capture,
                None => true,
            };
            if matches_phase {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn dom_path_step_has_work(
        &mut self,
        key: &str,
        type_name: &str,
        legacy_type: Option<&str>,
        on_attr: Option<&str>,
        legacy_on_attr: Option<&str>,
        mode: ListenerPhase,
    ) -> Result<bool, Fail<'gc>> {
        if self.dom_target_has_live_bucket_listener(key, type_name, Some(mode))? {
            return Ok(true);
        }
        if let Some(lt) = legacy_type
            && self.dom_target_has_live_bucket_listener(key, lt, Some(mode))?
        {
            return Ok(true);
        }
        if mode == ListenerPhase::Bubbling
            && (on_attr.is_some() || legacy_on_attr.is_some())
            && key != WINDOW_TARGET_KEY
            && !super::dom_events_target::dom_key_is_event_target(key)
            && let Ok(handle) = key.parse::<u64>()
            && self.dom_host_call_raw(|h| h.node_type(handle))? == NODE_TYPE_ELEMENT
        {
            if let Some(attr) = on_attr
                && self
                    .dom_host_call_raw(|h| h.get_attribute(handle, attr))?
                    .is_some()
            {
                return Ok(true);
            }
            if let Some(attr) = legacy_on_attr
                && self
                    .dom_host_call_raw(|h| h.get_attribute(handle, attr))?
                    .is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn dom_target_has_any_listener_or_attr(
        &mut self,
        key: &str,
        type_name: &str,
    ) -> Result<bool, Fail<'gc>> {
        if self.dom_target_has_live_bucket_listener(key, type_name, None)? {
            return Ok(true);
        }
        if let Ok(handle) = key.parse::<u64>()
            && self.dom_host_call_raw(|h| h.node_type(handle))? == NODE_TYPE_ELEMENT
        {
            let attr = format!("on{}", type_name.to_ascii_lowercase());
            if self
                .dom_host_call_raw(|h| h.get_attribute(handle, &attr))?
                .is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Invokes one path step's listeners for `mode` and `phase`.
    fn dom_invoke_path_item(
        &mut self,
        event: NativeRoot<'gc>,
        key: &str,
        mode: ListenerPhase,
        phase: u32,
        type_name: &str,
    ) -> Result<(), Fail<'gc>> {
        let hide_win_ev = self.dom_key_in_shadow_tree(key)?;
        let saved_win_ev = if hide_win_ev {
            let win = self.window_object()?;
            let prev = self.get_str(win, "\0currentEvent")?;
            if let Some(wc) = win.cell {
                self.def_val(
                    wc,
                    &PKey::Str("\0currentEvent".to_owned()),
                    Val::undef(),
                    true,
                    false,
                    true,
                )?;
            }
            Some(prev)
        } else {
            None
        };
        let res = self.dom_invoke_path_item_inner(event, key, mode, phase, type_name);
        if let Some(prev) = saved_win_ev {
            let win = self.window_object()?;
            if let Some(wc) = win.cell {
                let _ = self.def_val(
                    wc,
                    &PKey::Str("\0currentEvent".to_owned()),
                    prev,
                    true,
                    false,
                    true,
                );
            }
        }
        res
    }

    fn dom_invoke_path_item_inner(
        &mut self,
        event: NativeRoot<'gc>,
        key: &str,
        mode: ListenerPhase,
        phase: u32,
        type_name: &str,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let event_cell = vm.dom_event_argument(event.get(vm))?;
            if vm.dom_event_flag(event_cell, FLAG_STOP)? {
                return Ok(());
            }
            let is_trusted = vm.dom_event_flag(event_cell, FLAG_TRUSTED)?;
            let mut effective_type = type_name;
            let mut rewrote_type = false;
            if is_trusted
                && let Some(legacy_type) = Self::legacy_webkit_event_type(type_name)
                && !vm.dom_target_has_any_listener_or_attr(key, type_name)?
                && vm.dom_target_has_any_listener_or_attr(key, legacy_type)?
            {
                effective_type = legacy_type;
                rewrote_type = true;
                let ec = vm.dom_event_argument(event.get(vm))?;
                vm.scope
                    .mutate_cell(ec, |c, _| legacy_type.clone_into(&mut c.text))
                    .map_err(fail_gc)?;
            }
            let current = vm
                .dom_event_target_value(key)?
                .ok_or_else(|| host("DOM event path holds an empty key"))?;
            let current = vm.root_native(current);
            let event_cell = vm.dom_event_argument(event.get(vm))?;
            vm.dom_event_set_target_key(event_cell, 1, Some(key))?;
            vm.dom_event_set_phase(event_cell, phase)?;
            if mode == ListenerPhase::Bubbling {
                let handler_res = vm.dom_event_invoke_handler(
                    event.get(vm),
                    key,
                    current.get(vm),
                    effective_type,
                );
                if let Err(err) = handler_res {
                    if rewrote_type && let Ok(ec) = vm.dom_event_argument(event.get(vm)) {
                        let _ = vm
                            .scope
                            .mutate_cell(ec, |c, _| type_name.clone_into(&mut c.text));
                    }
                    return Err(err);
                }
                let event_cell = vm.dom_event_argument(event.get(vm))?;
                if vm.dom_event_flag(event_cell, FLAG_STOP_IMMEDIATE)? {
                    if rewrote_type {
                        vm.scope
                            .mutate_cell(event_cell, |c, _| type_name.clone_into(&mut c.text))
                            .map_err(fail_gc)?;
                    }
                    return Ok(());
                }
            }
            let records = vm.dom_listener_snapshot(key, effective_type)?;
            let records: Vec<NativeRoot<'gc>> = records
                .iter()
                .map(|record| vm.root_native(*record))
                .collect();
            for record in records {
                // `stopPropagation` does not stop the remaining listeners on the
                // same node; only `stopImmediatePropagation` does.
                let event_cell = vm.dom_event_argument(event.get(vm))?;
                if vm.dom_event_flag(event_cell, FLAG_STOP_IMMEDIATE)? {
                    break;
                }
                if record.get(vm).cell.is_none() {
                    continue;
                }
                let flags = vm.dom_record_flags(record.get(vm))?;
                if flags & LISTENER_REMOVED != 0 {
                    continue;
                }
                let capture = flags & LISTENER_CAPTURE != 0;
                match mode {
                    ListenerPhase::Capturing if !capture => continue,
                    ListenerPhase::Bubbling if capture => continue,
                    _ => {}
                }
                if flags & LISTENER_ONCE != 0 {
                    vm.dom_set_record_flags(record.get(vm), flags | LISTENER_REMOVED)?;
                }
                if flags & LISTENER_PASSIVE != 0 {
                    vm.dom_event_set_flag(event_cell, FLAG_IN_PASSIVE, true)?;
                }
                let callback = vm.get_str(record.get(vm), "2")?;
                let callback = vm.root_native(callback);
                let is_win_onerror = flags & LISTENER_IDL_HANDLER != 0
                    && key == WINDOW_TARGET_KEY
                    && effective_type == "error"
                    && vm.dom_is_error_event(event.get(vm))?;
                let called = if vm.is_callable(callback.get(vm))? {
                    if is_win_onerror {
                        let msg = vm.dom_err_message(event.get(vm))?;
                        let fname = vm.dom_err_filename(event.get(vm))?;
                        let lineno = vm.dom_err_lineno(event.get(vm))?;
                        let colno = vm.dom_err_colno(event.get(vm))?;
                        let err_obj = vm.dom_err_error(event.get(vm))?;
                        vm.call_value(
                            callback.get(vm),
                            current.get(vm),
                            &[msg, fname, lineno, colno, err_obj],
                            CallMode::Call,
                        )
                    } else {
                        vm.call_value(
                            callback.get(vm),
                            current.get(vm),
                            &[event.get(vm)],
                            CallMode::Call,
                        )
                    }
                } else {
                    match vm.get_str(callback.get(vm), "handleEvent") {
                        Ok(method) if vm.is_callable(method)? => {
                            let method = vm.root_native(method);
                            vm.call_value(
                                method.get(vm),
                                callback.get(vm),
                                &[event.get(vm)],
                                CallMode::Call,
                            )
                        }
                        Err(Fail::Throw(value)) => {
                            vm.dom_record_listener_error(value)?;
                            Ok(Val::undef())
                        }
                        Err(fail) => return Err(fail),
                        Ok(_) => {
                            // Spec: WHATWG DOM §2.9 inner invoke step 13, "call a user
                            // object's operation": a non-callable `handleEvent` is a
                            // TypeError reported for the callback's realm, not a throw
                            // into the dispatcher.
                            let fail = vm.type_error("The provided value is not a function");
                            match fail {
                                Fail::Throw(value) => {
                                    vm.dom_record_listener_error(value)?;
                                    Ok(Val::undef())
                                }
                                fail => return Err(fail),
                            }
                        }
                    }
                };
                let event_cell = vm.dom_event_argument(event.get(vm))?;
                let in_passive = vm.dom_event_flag(event_cell, FLAG_IN_PASSIVE)?;
                vm.dom_event_set_flag(event_cell, FLAG_IN_PASSIVE, false)?;
                match called {
                    Ok(value) => {
                        if flags & LISTENER_IDL_HANDLER != 0 && !in_passive {
                            let should_cancel = if key == WINDOW_TARGET_KEY && type_name == "error"
                            {
                                vm.as_bool(value) == Some(true)
                            } else {
                                vm.as_bool(value) == Some(false)
                            };
                            if should_cancel && vm.dom_event_flag(event_cell, FLAG_CANCELABLE)? {
                                vm.dom_event_set_flag(event_cell, FLAG_DEFAULT_PREVENTED, true)?;
                            }
                        }
                    }
                    Err(Fail::Throw(value)) => vm.dom_record_listener_error(value)?,
                    Err(fail) => {
                        if rewrote_type && let Ok(ec) = vm.dom_event_argument(event.get(vm)) {
                            let _ = vm
                                .scope
                                .mutate_cell(ec, |c, _| type_name.clone_into(&mut c.text));
                        }
                        return Err(fail);
                    }
                }
            }
            if rewrote_type {
                let ec = vm.dom_event_argument(event.get(vm))?;
                vm.scope
                    .mutate_cell(ec, |c, _| type_name.clone_into(&mut c.text))
                    .map_err(fail_gc)?;
            }
            Ok(())
        })
    }

    fn dom_is_error_event(&mut self, event: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Ok(err_proto) = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_ERROR_EVENT_PROTO_ROOT)
        else {
            return Ok(false);
        };
        let mut cur = event.cell;
        while let Some(c) = cur {
            if c == err_proto {
                return Ok(true);
            }
            cur = self
                .scope
                .read_field(c, |cell| &cell.proto)
                .map_err(fail_gc)?;
        }
        Ok(false)
    }

    /// Records a listener exception as data and reports it via `ErrorEvent("error")` on `Window`.
    ///
    /// The realm has no global `error` handler in this tier, so the most
    /// recent value is retained at `web.dom.lastError[0]`. This is the same
    /// choice `ae_dom::DispatchOutcome` makes for listener effects: an
    /// invocation is recorded, not rethrown into the dispatcher.
    pub(super) fn dom_record_listener_error(&mut self, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        let _ = self.dom_report_error(value)?;
        Ok(())
    }

    /// Reports `value` via `ErrorEvent("error")` on `Window`, returning `true`
    /// when default error reporting was not canceled by `preventDefault()`.
    pub(super) fn dom_report_error(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let mut uncanceled = true;
        self.with_native_roots(|vm| {
            let val_root = vm.root_native(value);
            if let Ok(root) = vm
                .scope
                .handle_from_named_root::<JsCell>(DOM_LAST_ERROR_ROOT)
            {
                vm.set_str(Val::from_cell(root), "0", val_root.get(vm), true)?;
            }
            let Ok(cache) = vm.dom_cache_value() else {
                return Ok(());
            };
            let cache_root = vm.root_native(cache);
            let reporting = vm.get_str(cache_root.get(vm), "\0reportingError")?;
            if vm.as_bool(reporting) == Some(true) {
                return Ok(());
            }
            vm.set_str(
                cache_root.get(vm),
                "\0reportingError",
                Val::bool(true),
                true,
            )?;
            let report_res = (|| -> Result<(), Fail<'gc>> {
                let Ok(proto) = vm
                    .scope
                    .handle_from_named_root::<JsCell>(DOM_ERROR_EVENT_PROTO_ROOT)
                else {
                    return Ok(());
                };
                let time_stamp = vm.dom_event_next_time_stamp()?;
                let cell = vm.alloc_with(|token| {
                    let mut obj = JsCell::blank(KIND_DOM_EVENT);
                    obj.proto = token.field(proto);
                    obj.primitive_id = FLAG_INITIALIZED | FLAG_TRUSTED | FLAG_CANCELABLE;
                    "error".clone_into(&mut obj.text);
                    obj.number = time_stamp;
                    obj
                })?;
                let err_ev = Val::from_cell(cell);
                let err_ev_root = vm.root_native(err_ev);
                vm.dom_event_attach_own_is_trusted(err_ev_root.get(vm))?;
                let msg_text = if vm.is_object(val_root.get(vm))? {
                    let m = vm.get_str(val_root.get(vm), "message")?;
                    if vm.is_undefined(m) {
                        "Uncaught Error".to_owned()
                    } else {
                        vm.to_string(m)
                            .unwrap_or_else(|_| "Uncaught Error".to_owned())
                    }
                } else {
                    vm.to_string(val_root.get(vm))
                        .unwrap_or_else(|_| "Uncaught Error".to_owned())
                };
                let msg_val = vm.new_string(&msg_text)?;
                let empty_val = vm.new_string("")?;
                let cell = vm.dom_event_argument(err_ev_root.get(vm))?;
                vm.dom_ui_store(cell, H_MESSAGE, msg_val)?;
                vm.dom_ui_store(cell, H_FILENAME, empty_val)?;
                vm.dom_ui_store(cell, H_LINENO, Val::number(0.0))?;
                vm.dom_ui_store(cell, H_COLNO, Val::number(0.0))?;
                vm.dom_ui_store(cell, H_ERROR, val_root.get(vm))?;
                if let Ok(not_canceled) = vm.dom_dispatch_path_host_trusted(
                    err_ev_root.get(vm),
                    &[WINDOW_TARGET_KEY.to_owned()],
                ) {
                    uncanceled = vm.as_bool(not_canceled) != Some(false);
                }
                Ok(())
            })();
            let _ = vm.set_str(
                cache_root.get(vm),
                "\0reportingError",
                Val::bool(false),
                true,
            );
            let _ = report_res;
            Ok(())
        })?;
        Ok(uncanceled)
    }

    /// The hidden map of compiled `on<type>` content attributes.
    ///
    /// Spec: WHATWG HTML §8.1.8.1. The map belongs to the realm and roots every
    /// compiled handler, exactly as the listener registry roots every callback,
    /// because an event handler lives as long as the document does.
    fn dom_event_handler_cache(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_EVENT_HANDLER_ROOT)
            .map_err(fail_gc)?;
        Ok(Val::from_cell(root))
    }

    /// The cache key for one `(element, event type)` handler.
    ///
    /// Handles are host identities that already carry a generation (`ae-dom`
    /// packs a node slot's generation into the handle), so a re-parsed document
    /// addresses fresh entries instead of reusing a stale one. The entry also
    /// keeps its source text and is revalidated against the attribute on every
    /// dispatch, so a host that recycles a handle still recompiles rather than
    /// running a function compiled from another value.
    fn dom_event_handler_key(handle: u64, type_name: &str) -> String {
        format!("h{handle}:{type_name}")
    }

    /// Whether `type_name` can appear in an attribute name.
    ///
    /// An attribute lookup with a name the host rejects would make a dispatch
    /// throw, so a custom event type that cannot name an attribute simply has no
    /// content attribute handler. Event types are case-sensitive
    /// (WHATWG DOM §2.2), and every standard type is ASCII alphanumeric.
    fn dom_event_handler_type_is_attributable(type_name: &str) -> bool {
        !type_name.is_empty()
            && type_name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    }

    /// Drops the compiled handler for the content attribute `attr_name` on
    /// `handle`.
    ///
    /// Spec: WHATWG HTML §8.1.8.1. Called by every attribute write that can
    /// replace an `on<type>` value (`setAttribute`, `removeAttribute`, and their
    /// namespace-aware forms); `attr_name` is already ASCII-lowercased for an
    /// HTML element. The lazy source check in
    /// [`Self::dom_event_handler_content`] is the backstop for writes that do
    /// not route through those natives (an `Attr.value` write, `setAttributeNode`,
    /// or a host mutation).
    pub(crate) fn dom_event_handler_invalidate(
        &mut self,
        handle: u64,
        attr_name: &str,
    ) -> Result<(), Fail<'gc>> {
        let Some(type_name) = attr_name.strip_prefix("on") else {
            return Ok(());
        };
        if !Self::dom_event_handler_type_is_attributable(type_name) {
            return Ok(());
        }
        let cache = self.dom_event_handler_cache()?;
        let key = Self::dom_event_handler_key(handle, type_name);
        self.set_str(cache, &key, Val::undef(), true)?;
        self.dom_clear_idl_handler_override(&handle.to_string(), type_name)
    }

    /// The `on<type>` content attribute handler for one path step, if any.
    ///
    /// Spec: WHATWG HTML §8.1.8.1. Only an element owns content attributes, and
    /// only a content attribute is compiled here: the IDL `on<type>` slot keeps
    /// its existing host-fire paths (`fire_element_load`,
    /// `fire_transition_end_event`) rather than being compiled a second time at
    /// dispatch. The function is cached in [`DOM_EVENT_HANDLER_ROOT`] keyed by
    /// handle and type, and compiled once per source text.
    fn dom_event_invoke_handler(
        &mut self,
        event: Val<'gc>,
        key: &str,
        current: Val<'gc>,
        type_name: &str,
    ) -> Result<(), Fail<'gc>> {
        if key == WINDOW_TARGET_KEY || super::dom_events_target::dom_key_is_event_target(key) {
            return Ok(());
        }
        let Ok(handle) = key.parse::<u64>() else {
            return Ok(());
        };
        if !Self::dom_event_handler_type_is_attributable(type_name) {
            return Ok(());
        }
        if self.dom_host_call_raw(|host| host.node_type(handle))? != NODE_TYPE_ELEMENT {
            return Ok(());
        }
        if self.dom_has_active_idl_handler(key, type_name)?
            || self.dom_idl_handler_overridden(key, type_name)?
        {
            return Ok(());
        }
        let attr_name = format!("on{}", type_name.to_ascii_lowercase());
        let Some(handler) = self.dom_event_handler_content(handle, type_name, &attr_name)? else {
            return Ok(());
        };
        let handler = self.root_native(handler);
        let event_root = self.root_native(event);
        let this = self.root_native(current);
        let result = self.call_value(
            handler.get(self),
            this.get(self),
            &[event_root.get(self)],
            CallMode::Call,
        );
        match result {
            Ok(value) => {
                // Spec: WHATWG HTML §8.1.8.1, event handler processing: a
                // handler that returns the boolean `false` cancels the event.
                // This is the legacy `return false` behavior; a non-boolean
                // completion has no effect.
                if self.as_bool(value) == Some(false) {
                    let cell = self.dom_event_argument(event)?;
                    if self.dom_event_flag(cell, FLAG_CANCELABLE)? {
                        self.dom_event_set_flag(cell, FLAG_DEFAULT_PREVENTED, true)?;
                    }
                }
            }
            // A handler exception is recorded as data and dispatch continues,
            // exactly like a listener exception.
            Err(Fail::Throw(value)) => self.dom_record_listener_error(value)?,
            Err(fail) => return Err(fail),
        }
        Ok(())
    }

    /// Whether the element at `handle` carries the content attribute
    /// `attr_name`.
    ///
    /// The host fire paths use this to let a content attribute own the handler:
    /// [`Self::fire_element_load`] and [`Self::fire_transition_end_event`] invoke
    /// the IDL property only when the attribute is absent, because a body or
    /// frameset attribute forwards to the same window slot and the attribute is
    /// otherwise compiled and run by the dispatch's AT_TARGET bubble step.
    pub(crate) fn dom_event_handler_attribute_present(
        &mut self,
        handle: u64,
        attr_name: &str,
    ) -> Result<bool, Fail<'gc>> {
        let node_type = self.dom_host_call_raw(|host| host.node_type(handle))?;
        if node_type != NODE_TYPE_ELEMENT {
            return Ok(false);
        }
        Ok(self
            .dom_host_call_raw(|host| host.get_attribute(handle, attr_name))?
            .is_some())
    }

    /// Compiles (or reuses) the handler in one element's `on<type>` content
    /// attribute.
    ///
    /// Spec: WHATWG HTML §8.1.8.1: the attribute value is compiled as a function
    /// body in global scope, with `event` as the argument and `this` bound by the
    /// caller. A body that does not compile leaves the handler null, and the
    /// failure is cached with its source so the same broken body is not compiled
    /// again on every dispatch.
    pub(crate) fn dom_event_handler_content(
        &mut self,
        handle: u64,
        type_name: &str,
        attr_name: &str,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let Some(source) = self.dom_host_call_raw(|host| host.get_attribute(handle, attr_name))?
        else {
            return Ok(None);
        };
        let cache = self.dom_event_handler_cache()?;
        let key = Self::dom_event_handler_key(handle, type_name);
        let entry = self.get_str(cache, &key)?;
        if entry.cell.is_some() {
            let cached = self.get_str(entry, "source")?;
            if self.primitive_string(cached)?.as_deref() == Some(source.as_str()) {
                let handler = self.get_str(entry, "handler")?;
                return if self.is_callable(handler)? {
                    Ok(Some(handler))
                } else {
                    Ok(None)
                };
            }
        }
        let compiled = self.dom_compile_handler(&source)?;
        let entry = self.new_object()?;
        let source_value = self.new_string(&source)?;
        let handler_value = compiled.unwrap_or(Val::null());
        self.set_str(entry, "source", source_value, true)?;
        self.set_str(entry, "handler", handler_value, true)?;
        self.set_str(cache, &key, entry, true)?;
        Ok(compiled)
    }

    fn dom_listener_registry(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_LISTENERS_ROOT)
            .map_err(fail_gc)?;
        Ok(Val::from_cell(root))
    }

    pub(crate) fn dom_listener_count(&mut self, registry: Val<'gc>) -> Result<usize, Fail<'gc>> {
        let raw = self.get_str(registry, "length")?;
        let length = self.to_number(raw)?;
        Ok(usize::try_from(value::to_uint32(length)).unwrap_or(0))
    }

    /// Hidden `(key, type)` bucket map stored on `DOM_LISTENERS_ROOT` so
    /// listener lookups are O(1) instead of scanning every listener in the
    /// realm. Backfills lazily when a snapshot predates the bucket map.
    fn dom_listener_buckets(&mut self, registry: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let existing = self.get_str(registry, "\0buckets")?;
        if existing.cell.is_some() {
            return Ok(existing);
        }
        self.with_native_roots(|vm| {
            let reg_root = vm.root_native(registry);
            let buckets_cell = vm.alloc_with(|_| JsCell::blank(crate::cell::KIND_ORDINARY))?;
            let buckets_root = vm.root_native(Val::from_cell(buckets_cell));
            if let Some(reg_cell) = reg_root.get(vm).cell {
                vm.def_val(
                    reg_cell,
                    &PKey::Str("\0buckets".to_owned()),
                    buckets_root.get(vm),
                    true,
                    false,
                    true,
                )?;
            }
            let length = vm.dom_listener_count(reg_root.get(vm))?;
            for index in 0..length {
                let record = vm.get_str(reg_root.get(vm), &index.to_string())?;
                if record.cell.is_none() {
                    continue;
                }
                let rec_root = vm.root_native(record);
                let rec_key = vm.dom_record_string(rec_root.get(vm), 0)?;
                let rec_type = vm.dom_record_string(rec_root.get(vm), 1)?;
                vm.dom_listener_bucket_append(
                    buckets_root.get(vm),
                    &rec_key,
                    &rec_type,
                    rec_root.get(vm),
                )?;
            }
            Ok(buckets_root.get(vm))
        })
    }

    fn dom_listener_bucket_append(
        &mut self,
        buckets: Val<'gc>,
        key: &str,
        type_name: &str,
        record: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let buckets_root = vm.root_native(buckets);
            let rec_root = vm.root_native(record);
            let bucket_key = format!("{key}\0{type_name}");
            let mut bucket = vm.get_str(buckets_root.get(vm), &bucket_key)?;
            if bucket.cell.is_none() {
                bucket = vm.new_array()?;
                let b_root = vm.root_native(bucket);
                if let Some(bc) = buckets_root.get(vm).cell {
                    vm.def_val(
                        bc,
                        &PKey::Str(bucket_key),
                        b_root.get(vm),
                        true,
                        false,
                        true,
                    )?;
                }
                bucket = b_root.get(vm);
            }
            let b_root = vm.root_native(bucket);
            let len = vm.dom_listener_count(b_root.get(vm))?;
            vm.create_data_str(b_root.get(vm), &len.to_string(), rec_root.get(vm))?;
            Ok(())
        })
    }

    pub(crate) fn dom_listener_bucket_push(
        &mut self,
        registry: Val<'gc>,
        key: &str,
        type_name: &str,
        record: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let reg_root = vm.root_native(registry);
            let rec_root = vm.root_native(record);
            let buckets = vm.dom_listener_buckets(reg_root.get(vm))?;
            vm.dom_listener_bucket_append(buckets, key, type_name, rec_root.get(vm))
        })
    }

    /// Re-keys any event listeners attached to `old_key` onto `new_key` when a
    /// DOM node is adopted into another document (WHATWG DOM §4.2.3).
    pub(crate) fn dom_listeners_rebind_target(
        &mut self,
        old_key: &str,
        new_key: &str,
    ) -> Result<(), Fail<'gc>> {
        let registry = self.dom_listener_registry()?;
        let count = self.dom_listener_count(registry)?;
        if count == 0 {
            return Ok(());
        }
        self.with_native_roots(|vm| {
            let reg_root = vm.root_native(registry);
            let new_key_val = vm.new_string(new_key)?;
            let new_key_root = vm.root_native(new_key_val);
            for index in 0..count {
                let record = vm.get_str(reg_root.get(vm), &index.to_string())?;
                if record.cell.is_none() {
                    continue;
                }
                if vm.dom_record_string(record, 0)? != old_key {
                    continue;
                }
                let type_name = vm.dom_record_string(record, 1)?;
                vm.with_native_roots(|vm| {
                    let rec_root = vm.root_native(record);
                    vm.set_str(rec_root.get(vm), "0", new_key_root.get(vm), true)?;
                    vm.dom_listener_bucket_push(
                        reg_root.get(vm),
                        new_key,
                        &type_name,
                        rec_root.get(vm),
                    )
                })?;
            }
            Ok(())
        })
    }

    /// `[key, type, callback, flags, signal]` records for one target key and type.
    pub(crate) fn dom_listener_snapshot(
        &mut self,
        key: &str,
        type_name: &str,
    ) -> Result<Vec<Val<'gc>>, Fail<'gc>> {
        let registry = self.dom_listener_registry()?;
        let buckets = self.dom_listener_buckets(registry)?;
        let bucket_key = format!("{key}\0{type_name}");
        let bucket = self.get_str(buckets, &bucket_key)?;
        if bucket.cell.is_none() {
            return Ok(Vec::new());
        }
        let length = self.dom_listener_count(bucket)?;
        let mut records = Vec::with_capacity(length);
        for index in 0..length {
            let record = self.get_str(bucket, &index.to_string())?;
            if record.cell.is_some() {
                records.push(record);
            }
        }
        Ok(records)
    }

    fn dom_record_string(&mut self, record: Val<'gc>, index: usize) -> Result<String, Fail<'gc>> {
        let value = self.get_str(record, &index.to_string())?;
        Ok(self.primitive_string(value)?.unwrap_or_default())
    }

    pub(crate) fn dom_record_flags(&mut self, record: Val<'gc>) -> Result<u32, Fail<'gc>> {
        let value = self.get_str(record, RECORD_FLAGS_SLOT)?;
        let number = self.to_number(value)?;
        Ok(value::to_uint32(number))
    }

    pub(crate) fn dom_set_record_flags(
        &mut self,
        record: Val<'gc>,
        flags: u32,
    ) -> Result<(), Fail<'gc>> {
        self.set_str(
            record,
            RECORD_FLAGS_SLOT,
            Val::number(f64::from(flags)),
            true,
        )
    }

    /// Callback-interface conversion for an `EventListener`.
    ///
    /// Spec: WHATWG Web IDL §3.2.24 (callback interface types). Every object is
    /// accepted; the `handleEvent` lookup happens per dispatch, so an object
    /// without the member is a valid listener whose invocation throws a
    /// reported TypeError. A nullish callback makes `addEventListener` a no-op.
    fn dom_listener_callback(&mut self, callback: Val<'gc>) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if self.is_nullish(callback) {
            return Ok(None);
        }
        if self.is_object(callback)? {
            return Ok(Some(callback));
        }
        Err(self.type_error("parameter 2 is not of type 'EventListener'"))
    }

    /// The ancestor chain from `target` through its root, target first.
    fn dom_ancestor_path(&mut self, target: u64) -> Result<Vec<u64>, Fail<'gc>> {
        let mut path = vec![target];
        let mut current = target;
        while let Some(parent) = self.dom_host_call(|host| host.parent(current))? {
            path.push(parent);
            current = parent;
        }
        Ok(path)
    }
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

impl<'gc> Interp<'gc> {
    /// Stores one hidden UI-event member (writable, non-enumerable, configurable).
    ///
    /// Spec: UI Events §5.2–§5.8. Hidden storage keeps prototype accessors
    /// authoritative while preserving GC-traced values such as `view`.
    pub(super) fn dom_ui_store(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &str,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.def_val(cell, &PKey::Str(key.to_owned()), value, true, false, true)
    }

    /// Reads one hidden UI-event member; missing storage answers `undefined` so
    /// getters can substitute the interface default.
    pub(super) fn dom_ui_load(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        let value = self.get_str(Val::from_cell(cell), key)?;
        Ok(value)
    }

    /// `view` conversion (UI Events §5.2, `Window?`): `null`/`undefined` stay
    /// null, the realm global passes through, anything else is a `TypeError`.
    fn dom_ui_view(&mut self, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_null(value) || self.is_undefined(value) {
            return Ok(Val::null());
        }
        let window = self.window_object()?;
        if self.same_value(value, window)? {
            return Ok(window);
        }
        Err(self.type_error("The provided value is not of type 'Window'"))
    }

    /// Reads an optional dictionary member as a number, defaulting to `default`.
    fn dom_ui_number(
        &mut self,
        dictionary: Option<Val<'gc>>,
        name: &str,
        default: f64,
    ) -> Result<f64, Fail<'gc>> {
        let Some(dictionary) = dictionary else {
            return Ok(default);
        };
        let value = self.get_str(dictionary, name)?;
        if self.is_undefined(value) {
            return Ok(default);
        }
        self.to_number(value)
    }

    /// Reads an optional dictionary member as a boolean, defaulting to `default`.
    fn dom_ui_bool(
        &mut self,
        dictionary: Val<'gc>,
        has_dictionary: bool,
        name: &str,
        default: bool,
    ) -> Result<bool, Fail<'gc>> {
        if !has_dictionary {
            return Ok(default);
        }
        let value = self.get_str(dictionary, name)?;
        if self.is_undefined(value) {
            return Ok(default);
        }
        self.to_boolean(value)
    }

    /// Reads an optional dictionary member as a string, defaulting to `default`.
    fn dom_ui_string(
        &mut self,
        dictionary: Val<'gc>,
        has_dictionary: bool,
        name: &str,
        default: &str,
    ) -> Result<String, Fail<'gc>> {
        if !has_dictionary {
            return Ok(default.to_owned());
        }
        let value = self.get_str(dictionary, name)?;
        if self.is_undefined(value) {
            return Ok(default.to_owned());
        }
        self.to_string(value)
    }

    /// Reads an optional dictionary member as a nullable event target.
    /// `null`/`undefined` stay null; any other value is stored as-is so
    /// `relatedTarget` keeps object identity (Node, Window, or EventTarget).
    fn dom_ui_related(
        &mut self,
        dictionary: Val<'gc>,
        has_dictionary: bool,
        name: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !has_dictionary {
            return Ok(Val::null());
        }
        let value = self.get_str(dictionary, name)?;
        if self.is_null(value) || self.is_undefined(value) {
            return Ok(Val::null());
        }
        Ok(value)
    }

    /// Shared `EventInit` triple plus the `composed` flag.
    pub(super) fn dom_ui_flags(
        &mut self,
        dictionary: Option<Val<'gc>>,
    ) -> Result<(bool, bool, bool), Fail<'gc>> {
        let Some(dictionary) = dictionary else {
            return Ok((false, false, false));
        };
        Ok((
            self.dom_dictionary_bool(dictionary, "bubbles")?,
            self.dom_dictionary_bool(dictionary, "cancelable")?,
            self.dom_dictionary_bool(dictionary, "composed")?,
        ))
    }

    /// Allocates one `KIND_DOM_EVENT` cell with the given prototype, flags,
    /// and `type_name`, attaches `isTrusted`, and stores the timestamp.
    pub(super) fn dom_event_alloc_with_proto(
        &mut self,
        type_name: &str,
        bubbles: bool,
        cancelable: bool,
        composed: bool,
        proto: Gc<'gc, JsCell>,
    ) -> Result<(Gc<'gc, JsCell>, Val<'gc>), Fail<'gc>> {
        let mut flags = FLAG_INITIALIZED;
        if bubbles {
            flags |= FLAG_BUBBLES;
        }
        if cancelable {
            flags |= FLAG_CANCELABLE;
        }
        if composed {
            flags |= FLAG_COMPOSED;
        }
        let time_stamp = self.dom_event_next_time_stamp()?;
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.proto = token.field(proto);
            object.primitive_id = flags;
            type_name.clone_into(&mut object.text);
            object.number = time_stamp;
            object
        })?;
        let event = Val::from_cell(cell);
        self.dom_event_attach_own_is_trusted(event)?;
        Ok((cell, event))
    }

    /// Allocates one `KIND_DOM_EVENT` cell under `proto_root` with `flags` and
    /// `type_name`, attaches the shared `isTrusted` accessor, and stores the
    /// deterministic timestamp.
    fn dom_ui_alloc(
        &mut self,
        type_name: &str,
        bubbles: bool,
        cancelable: bool,
        composed: bool,
        proto_root: &str,
    ) -> Result<(Gc<'gc, JsCell>, Val<'gc>), Fail<'gc>> {
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(proto_root)
            .map_err(fail_gc)?;
        let mut flags = 0;
        if bubbles {
            flags |= FLAG_BUBBLES;
        }
        if cancelable {
            flags |= FLAG_CANCELABLE;
        }
        if composed {
            flags |= FLAG_COMPOSED;
        }
        flags |= FLAG_INITIALIZED;
        if proto_root == crate::native::DOM_MOUSE_EVENT_PROTO_ROOT {
            flags |= FLAG_MOUSE_EVENT;
        }
        let time_stamp = self.dom_event_next_time_stamp()?;
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.proto = token.field(proto);
            object.primitive_id = flags;
            type_name.clone_into(&mut object.text);
            object.number = time_stamp;
            object
        })?;
        let event = Val::from_cell(cell);
        self.dom_event_attach_own_is_trusted(event)?;
        Ok((cell, event))
    }

    /// `new UIEvent(type, eventInitDict)` (UI Events §5.2).
    pub(crate) fn dom_ui_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor UIEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let view = if has_dictionary {
            let raw = self.get_str(dictionary.unwrap_or(Val::undef()), "view")?;
            if self.is_undefined(raw) {
                Val::null()
            } else {
                self.dom_ui_view(raw)?
            }
        } else {
            Val::null()
        };
        let detail = self.dom_ui_number(dictionary, "detail", 0.0)?;
        let which = self.dom_ui_number(dictionary, "which", 0.0)?;
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_UI_EVENT_PROTO_ROOT,
        )?;
        self.dom_ui_store(cell, H_VIEW, view)?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
        self.dom_ui_store(cell, H_WHICH, Val::number(which))?;
        crate::native::apply_new_target(self, event, new_target)
    }

    /// `new FocusEvent(type, eventInitDict)` (UI Events §5.5).
    pub(crate) fn dom_focus_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor FocusEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let view = if has_dictionary {
            let raw = self.get_str(dictionary.unwrap_or(Val::undef()), "view")?;
            if self.is_undefined(raw) {
                Val::null()
            } else {
                self.dom_ui_view(raw)?
            }
        } else {
            Val::null()
        };
        let detail = self.dom_ui_number(dictionary, "detail", 0.0)?;
        let related = if has_dictionary {
            self.dom_ui_related(dictionary.unwrap_or(Val::undef()), true, "relatedTarget")?
        } else {
            Val::null()
        };
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_FOCUS_EVENT_PROTO_ROOT,
        )?;
        self.dom_ui_store(cell, H_VIEW, view)?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
        self.dom_ui_store(cell, H_RELATED, related)?;
        crate::native::apply_new_target(self, event, new_target)
    }

    /// Shared modifier quadruple from an `EventModifierInit` dictionary.
    fn dom_ui_modifiers(
        &mut self,
        dictionary: Val<'gc>,
        has_dictionary: bool,
    ) -> Result<(bool, bool, bool, bool), Fail<'gc>> {
        Ok((
            self.dom_ui_bool(dictionary, has_dictionary, "ctrlKey", false)?,
            self.dom_ui_bool(dictionary, has_dictionary, "shiftKey", false)?,
            self.dom_ui_bool(dictionary, has_dictionary, "altKey", false)?,
            self.dom_ui_bool(dictionary, has_dictionary, "metaKey", false)?,
        ))
    }

    /// `new MouseEvent(type, eventInitDict)` (UI Events §5.3).
    pub(crate) fn dom_mouse_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor MouseEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let probe = dictionary.unwrap_or(Val::undef());
        let view = if has_dictionary {
            let raw = self.get_str(probe, "view")?;
            if self.is_undefined(raw) {
                Val::null()
            } else {
                self.dom_ui_view(raw)?
            }
        } else {
            Val::null()
        };
        let detail = self.dom_ui_number(dictionary, "detail", 0.0)?;
        let screen_x = self.dom_ui_number(dictionary, "screenX", 0.0)?;
        let screen_y = self.dom_ui_number(dictionary, "screenY", 0.0)?;
        let client_x = self.dom_ui_number(dictionary, "clientX", 0.0)?;
        let client_y = self.dom_ui_number(dictionary, "clientY", 0.0)?;
        let button = self.dom_ui_number(dictionary, "button", 0.0)?;
        let buttons = self.dom_ui_number(dictionary, "buttons", 0.0)?;
        let (ctrl, shift, alt, meta) = self.dom_ui_modifiers(probe, has_dictionary)?;
        let related = self.dom_ui_related(probe, has_dictionary, "relatedTarget")?;
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_MOUSE_EVENT_PROTO_ROOT,
        )?;
        self.dom_ui_store(cell, H_VIEW, view)?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
        self.dom_ui_store(cell, H_SCREEN_X, Val::number(screen_x))?;
        self.dom_ui_store(cell, H_SCREEN_Y, Val::number(screen_y))?;
        self.dom_ui_store(cell, H_CLIENT_X, Val::number(client_x))?;
        self.dom_ui_store(cell, H_CLIENT_Y, Val::number(client_y))?;
        self.dom_ui_store(cell, H_BUTTON, Val::number(button))?;
        self.dom_ui_store(cell, H_BUTTONS, Val::number(buttons))?;
        self.dom_ui_store(cell, H_CTRL, Val::bool(ctrl))?;
        self.dom_ui_store(cell, H_SHIFT, Val::bool(shift))?;
        self.dom_ui_store(cell, H_ALT, Val::bool(alt))?;
        self.dom_ui_store(cell, H_META, Val::bool(meta))?;
        self.dom_ui_store(cell, H_RELATED, related)?;
        let is_drag = if let Some(target_cell) = new_target.cell {
            self.scope
                .get(target_cell)
                .map_err(|_| super::host("GC failure"))?
                .name
                == "DragEvent"
        } else {
            false
        };
        if is_drag {
            crate::exec::data_transfer::drag_event_init(self, cell, probe, has_dictionary)?;
        }
        crate::native::apply_new_target(self, event, new_target)
    }

    /// `new WheelEvent(type, eventInitDict)` (UI Events §5.6).
    pub(crate) fn dom_wheel_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor WheelEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let probe = dictionary.unwrap_or(Val::undef());
        let view = if has_dictionary {
            let raw = self.get_str(probe, "view")?;
            if self.is_undefined(raw) {
                Val::null()
            } else {
                self.dom_ui_view(raw)?
            }
        } else {
            Val::null()
        };
        let detail = self.dom_ui_number(dictionary, "detail", 0.0)?;
        let delta_x = self.dom_ui_number(dictionary, "deltaX", 0.0)?;
        let delta_y = self.dom_ui_number(dictionary, "deltaY", 0.0)?;
        let delta_z = self.dom_ui_number(dictionary, "deltaZ", 0.0)?;
        let delta_mode = self.dom_ui_number(dictionary, "deltaMode", 0.0)?;
        let (ctrl, shift, alt, meta) = self.dom_ui_modifiers(probe, has_dictionary)?;
        let screen_x = self.dom_ui_number(dictionary, "screenX", 0.0)?;
        let screen_y = self.dom_ui_number(dictionary, "screenY", 0.0)?;
        let client_x = self.dom_ui_number(dictionary, "clientX", 0.0)?;
        let client_y = self.dom_ui_number(dictionary, "clientY", 0.0)?;
        let button = self.dom_ui_number(dictionary, "button", 0.0)?;
        let buttons = self.dom_ui_number(dictionary, "buttons", 0.0)?;
        let related = self.dom_ui_related(probe, has_dictionary, "relatedTarget")?;
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_WHEEL_EVENT_PROTO_ROOT,
        )?;
        self.dom_ui_store(cell, H_VIEW, view)?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
        self.dom_ui_store(cell, H_SCREEN_X, Val::number(screen_x))?;
        self.dom_ui_store(cell, H_SCREEN_Y, Val::number(screen_y))?;
        self.dom_ui_store(cell, H_CLIENT_X, Val::number(client_x))?;
        self.dom_ui_store(cell, H_CLIENT_Y, Val::number(client_y))?;
        self.dom_ui_store(cell, H_BUTTON, Val::number(button))?;
        self.dom_ui_store(cell, H_BUTTONS, Val::number(buttons))?;
        self.dom_ui_store(cell, H_RELATED, related)?;
        self.dom_ui_store(cell, H_DELTAX, Val::number(delta_x))?;
        self.dom_ui_store(cell, H_DELTAY, Val::number(delta_y))?;
        self.dom_ui_store(cell, H_DELTAZ, Val::number(delta_z))?;
        self.dom_ui_store(cell, H_DELTAMODE, Val::number(delta_mode))?;
        self.dom_ui_store(cell, H_CTRL, Val::bool(ctrl))?;
        self.dom_ui_store(cell, H_SHIFT, Val::bool(shift))?;
        self.dom_ui_store(cell, H_ALT, Val::bool(alt))?;
        self.dom_ui_store(cell, H_META, Val::bool(meta))?;
        crate::native::apply_new_target(self, event, new_target)
    }

    /// `new KeyboardEvent(type, eventInitDict)` (UI Events §5.4).
    pub(crate) fn dom_keyboard_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor KeyboardEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let probe = dictionary.unwrap_or(Val::undef());
        let view = if has_dictionary {
            let raw = self.get_str(probe, "view")?;
            if self.is_undefined(raw) {
                Val::null()
            } else {
                self.dom_ui_view(raw)?
            }
        } else {
            Val::null()
        };
        let detail = self.dom_ui_number(dictionary, "detail", 0.0)?;
        let key = self.dom_ui_string(probe, has_dictionary, "key", "")?;
        let code = self.dom_ui_string(probe, has_dictionary, "code", "")?;
        let location = self.dom_ui_number(dictionary, "location", 0.0)?;
        let repeat = self.dom_ui_bool(probe, has_dictionary, "repeat", false)?;
        let is_composing = self.dom_ui_bool(probe, has_dictionary, "isComposing", false)?;
        let (ctrl, shift, alt, meta) = self.dom_ui_modifiers(probe, has_dictionary)?;
        let key_code = self.dom_ui_number(dictionary, "keyCode", 0.0)?;
        let char_code = self.dom_ui_number(dictionary, "charCode", 0.0)?;
        let which = self.dom_ui_number(dictionary, "which", 0.0)?;
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_KEYBOARD_EVENT_PROTO_ROOT,
        )?;
        let key_value = self.new_string(&key)?;
        let code_value = self.new_string(&code)?;
        self.dom_ui_store(cell, H_VIEW, view)?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
        self.dom_ui_store(cell, H_KEY, key_value)?;
        self.dom_ui_store(cell, H_CODE, code_value)?;
        self.dom_ui_store(cell, H_LOCATION, Val::number(location))?;
        self.dom_ui_store(cell, H_REPEAT, Val::bool(repeat))?;
        self.dom_ui_store(cell, H_COMPOSING, Val::bool(is_composing))?;
        self.dom_ui_store(cell, H_CTRL, Val::bool(ctrl))?;
        self.dom_ui_store(cell, H_SHIFT, Val::bool(shift))?;
        self.dom_ui_store(cell, H_ALT, Val::bool(alt))?;
        self.dom_ui_store(cell, H_META, Val::bool(meta))?;
        self.dom_ui_store(cell, H_KEYCODE, Val::number(key_code))?;
        self.dom_ui_store(cell, H_CHARCODE, Val::number(char_code))?;
        self.dom_ui_store(cell, H_WHICH, Val::number(which))?;
        crate::native::apply_new_target(self, event, new_target)
    }

    /// `new CompositionEvent(type, eventInitDict)` (UI Events §5.7).
    pub(crate) fn dom_composition_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor CompositionEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let probe = dictionary.unwrap_or(Val::undef());
        let view = if has_dictionary {
            let raw = self.get_str(probe, "view")?;
            if self.is_undefined(raw) {
                Val::null()
            } else {
                self.dom_ui_view(raw)?
            }
        } else {
            Val::null()
        };
        let detail = self.dom_ui_number(dictionary, "detail", 0.0)?;
        let data = self.dom_ui_string(probe, has_dictionary, "data", "")?;
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_COMPOSITION_EVENT_PROTO_ROOT,
        )?;
        let data_value = self.new_string(&data)?;
        self.dom_ui_store(cell, H_VIEW, view)?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
        self.dom_ui_store(cell, H_DATA, data_value)?;
        crate::native::apply_new_target(self, event, new_target)
    }

    /// `new InputEvent(type, eventInitDict)` (UI Events §5.8).
    pub(crate) fn dom_input_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor InputEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let probe = dictionary.unwrap_or(Val::undef());
        let view = if has_dictionary {
            let raw = self.get_str(probe, "view")?;
            if self.is_undefined(raw) {
                Val::null()
            } else {
                self.dom_ui_view(raw)?
            }
        } else {
            Val::null()
        };
        let detail = self.dom_ui_number(dictionary, "detail", 0.0)?;
        let is_composing = self.dom_ui_bool(probe, has_dictionary, "isComposing", false)?;
        let input_type = self.dom_ui_string(probe, has_dictionary, "inputType", "")?;
        let data_value = if !has_dictionary {
            Val::null()
        } else {
            let raw = self.get_str(probe, "data")?;
            if self.is_undefined(raw) || self.is_null(raw) {
                Val::null()
            } else {
                raw
            }
        };
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_INPUT_EVENT_PROTO_ROOT,
        )?;
        let input_type_value = self.new_string(&input_type)?;
        self.dom_ui_store(cell, H_VIEW, view)?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
        self.dom_ui_store(cell, H_DATA, data_value)?;
        self.dom_ui_store(cell, H_COMPOSING, Val::bool(is_composing))?;
        self.dom_ui_store(cell, H_INPUT_TYPE, input_type_value)?;
        crate::native::apply_new_target(self, event, new_target)
    }

    /// `new ErrorEvent(type, eventInitDict)` (HTML §7.5.2).
    pub(crate) fn dom_error_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor ErrorEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let probe = dictionary.unwrap_or(Val::undef());
        let message = self.dom_ui_string(probe, has_dictionary, "message", "")?;
        let filename = self.dom_ui_string(probe, has_dictionary, "filename", "")?;
        let lineno = self.dom_ui_number(dictionary, "lineno", 0.0)?;
        let colno = self.dom_ui_number(dictionary, "colno", 0.0)?;
        let error = if !has_dictionary {
            Val::undef()
        } else {
            let raw = self.get_str(probe, "error")?;
            if self.is_undefined(raw) {
                Val::undef()
            } else {
                raw
            }
        };
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_ERROR_EVENT_PROTO_ROOT,
        )?;
        let message_value = self.new_string(&message)?;
        let filename_value = self.new_string(&filename)?;
        self.dom_ui_store(cell, H_MESSAGE, message_value)?;
        self.dom_ui_store(cell, H_FILENAME, filename_value)?;
        self.dom_ui_store(cell, H_LINENO, Val::number(lineno))?;
        self.dom_ui_store(cell, H_COLNO, Val::number(colno))?;
        self.dom_ui_store(cell, H_ERROR, error)?;
        crate::native::apply_new_target(self, event, new_target)
    }

    /// `new TouchEvent(type, eventInitDict)` (Touch Events §5.1, minimal).
    ///
    /// Only the `EventInit` surface plus empty touch lists are modeled; the
    /// `Touch` interface itself stays absent, so list entries are empty arrays.
    pub(crate) fn dom_touch_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor TouchEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let (_cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_TOUCH_EVENT_PROTO_ROOT,
        )?;
        crate::native::apply_new_target(self, event, new_target)
    }

    /// `new TransitionEvent(type, transitionEventInitDict)` (CSS Transitions
    /// Level 2 §4). The init dictionary extends `UIEventInit`: `view` and
    /// `detail` are consumed exactly as `UIEvent` consumes them.
    /// `propertyName` and `pseudoElement` default to the empty string;
    /// `elapsedTime` defaults to `0` seconds.
    pub(crate) fn dom_transition_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor TransitionEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let probe = dictionary.unwrap_or(Val::undef());
        let property_name = self.dom_ui_string(probe, has_dictionary, "propertyName", "")?;
        let elapsed_time = self.dom_ui_number(dictionary, "elapsedTime", 0.0)?;
        let pseudo_element = self.dom_ui_string(probe, has_dictionary, "pseudoElement", "")?;
        let view = if has_dictionary {
            let raw = self.get_str(probe, "view")?;
            if self.is_undefined(raw) {
                Val::null()
            } else {
                self.dom_ui_view(raw)?
            }
        } else {
            Val::null()
        };
        let detail = self.dom_ui_number(dictionary, "detail", 0.0)?;
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_TRANSITION_EVENT_PROTO_ROOT,
        )?;
        let property_value = self.new_string(&property_name)?;
        let pseudo_value = self.new_string(&pseudo_element)?;
        self.dom_ui_store(cell, H_TRANS_PROPERTY, property_value)?;
        self.dom_ui_store(cell, H_TRANS_ELAPSED, Val::number(elapsed_time))?;
        self.dom_ui_store(cell, H_TRANS_PSEUDO, pseudo_value)?;
        self.dom_ui_store(cell, H_VIEW, view)?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
        crate::native::apply_new_target(self, event, new_target)
    }

    /// Reads a hidden member or answers `default` when storage is absent.
    fn dom_ui_or(
        &mut self,
        this: Val<'gc>,
        key: &str,
        default: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let value = self.dom_ui_load(this, key)?;
        if self.is_undefined(value) {
            return Ok(default);
        }
        Ok(value)
    }

    /// `UIEvent.view` (UI Events §5.2).
    pub(crate) fn dom_ui_view_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_or(this, H_VIEW, Val::null())
    }

    /// `UIEvent.detail` (UI Events §5.2).
    pub(crate) fn dom_ui_detail_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_or(this, H_DETAIL, Val::number(0.0))
    }

    /// `FocusEvent.relatedTarget` (UI Events §5.5).
    pub(crate) fn dom_focus_related_value(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_or(this, H_RELATED, Val::null())
    }

    /// Generic numeric UI member.
    fn dom_ui_num(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_or(this, key, Val::number(0.0))
    }

    /// Generic boolean UI member.
    fn dom_ui_flag(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_or(this, key, Val::bool(false))
    }

    /// Generic string UI member.
    fn dom_ui_text(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let empty = self.new_string("")?;
        self.dom_ui_or(this, key, empty)
    }

    /// `MouseEvent.screenX` and siblings.
    pub(crate) fn dom_mouse_screen_x(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_SCREEN_X)
    }

    /// `MouseEvent.screenY`.
    pub(crate) fn dom_mouse_screen_y(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_SCREEN_Y)
    }

    /// `MouseEvent.clientX`.
    pub(crate) fn dom_mouse_client_x(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_CLIENT_X)
    }

    /// `MouseEvent.clientY`.
    pub(crate) fn dom_mouse_client_y(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_CLIENT_Y)
    }

    /// `MouseEvent.button`.
    pub(crate) fn dom_mouse_button(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_BUTTON)
    }

    /// `MouseEvent.buttons`.
    pub(crate) fn dom_mouse_buttons(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_BUTTONS)
    }

    /// `MouseEvent.relatedTarget`.
    pub(crate) fn dom_mouse_related(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_or(this, H_RELATED, Val::null())
    }

    /// `EventModifierInit.ctrlKey`.
    pub(crate) fn dom_mod_ctrl(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_flag(this, H_CTRL)
    }

    /// `EventModifierInit.shiftKey`.
    pub(crate) fn dom_mod_shift(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_flag(this, H_SHIFT)
    }

    /// `EventModifierInit.altKey`.
    pub(crate) fn dom_mod_alt(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_flag(this, H_ALT)
    }

    /// `EventModifierInit.metaKey`.
    pub(crate) fn dom_mod_meta(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_flag(this, H_META)
    }

    /// `getModifierState(key)` (UI Events §5.2.2).
    pub(crate) fn dom_mod_get_state(
        &mut self,
        this: Val<'gc>,
        key: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        self.dom_event_cell(this)?;
        let name = self.to_string(key)?;
        let stored = match name.as_str() {
            "Control" => self.dom_ui_load(this, H_CTRL)?,
            "Shift" => self.dom_ui_load(this, H_SHIFT)?,
            "Alt" => self.dom_ui_load(this, H_ALT)?,
            "Meta" => self.dom_ui_load(this, H_META)?,
            _ => Val::bool(false),
        };
        if self.is_undefined(stored) {
            return Ok(Val::bool(false));
        }
        Ok(Val::bool(self.to_boolean(stored)?))
    }

    /// `KeyboardEvent.key`.
    pub(crate) fn dom_key_key(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, H_KEY)
    }

    /// `KeyboardEvent.code`.
    pub(crate) fn dom_key_code_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, H_CODE)
    }

    /// `KeyboardEvent.location`.
    pub(crate) fn dom_key_location(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_LOCATION)
    }

    /// `KeyboardEvent.repeat`.
    pub(crate) fn dom_key_repeat(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_flag(this, H_REPEAT)
    }

    /// `KeyboardEvent.isComposing`.
    pub(crate) fn dom_key_composing(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_flag(this, H_COMPOSING)
    }

    /// `KeyboardEvent.keyCode` (legacy).
    pub(crate) fn dom_key_keycode(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_KEYCODE)
    }

    /// `KeyboardEvent.charCode` (legacy).
    pub(crate) fn dom_key_charcode(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_CHARCODE)
    }

    /// `KeyboardEvent.which` (legacy).
    pub(crate) fn dom_key_which(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_WHICH)
    }

    /// `WheelEvent.deltaX`.
    pub(crate) fn dom_wheel_delta_x(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_DELTAX)
    }

    /// `WheelEvent.deltaY`.
    pub(crate) fn dom_wheel_delta_y(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_DELTAY)
    }

    /// `WheelEvent.deltaZ`.
    pub(crate) fn dom_wheel_delta_z(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_DELTAZ)
    }

    /// `WheelEvent.deltaMode`.
    pub(crate) fn dom_wheel_delta_mode(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_DELTAMODE)
    }

    /// `CompositionEvent.data`.
    pub(crate) fn dom_comp_data(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, H_DATA)
    }

    /// `InputEvent.data` (nullable).
    pub(crate) fn dom_input_data(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_or(this, H_DATA, Val::null())
    }

    /// `InputEvent.isComposing`.
    pub(crate) fn dom_input_composing(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_flag(this, H_COMPOSING)
    }

    /// `InputEvent.inputType`.
    pub(crate) fn dom_input_type(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, H_INPUT_TYPE)
    }

    /// `ErrorEvent.message`.
    pub(crate) fn dom_err_message(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, H_MESSAGE)
    }

    /// `ErrorEvent.filename`.
    pub(crate) fn dom_err_filename(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, H_FILENAME)
    }

    /// `ErrorEvent.lineno`.
    pub(crate) fn dom_err_lineno(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_LINENO)
    }

    /// `ErrorEvent.colno`.
    pub(crate) fn dom_err_colno(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_COLNO)
    }

    /// `ErrorEvent.error`.
    pub(crate) fn dom_err_error(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let value = self.dom_ui_load(this, H_ERROR)?;
        if self.is_undefined(value) {
            return Ok(Val::undef());
        }
        Ok(value)
    }

    /// `TransitionEvent.propertyName` (CSS Transitions Level 2 §4).
    pub(crate) fn dom_trans_property_name(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, H_TRANS_PROPERTY)
    }

    /// `TransitionEvent.elapsedTime` in seconds (CSS Transitions Level 2 §4).
    pub(crate) fn dom_trans_elapsed_time(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_TRANS_ELAPSED)
    }

    /// `TransitionEvent.pseudoElement` (CSS Transitions Level 2 §4).
    pub(crate) fn dom_trans_pseudo_element(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, H_TRANS_PSEUDO)
    }

    /// `new AnimationEvent(type, animationEventInitDict)` (CSS Animations Level 1 §4.2).
    pub(crate) fn dom_animation_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor AnimationEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let probe = dictionary.unwrap_or(Val::undef());
        let animation_name = self.dom_ui_string(probe, has_dictionary, "animationName", "")?;
        let elapsed_time = self.dom_ui_number(dictionary, "elapsedTime", 0.0)?;
        let pseudo_element = self.dom_ui_string(probe, has_dictionary, "pseudoElement", "")?;
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            DOM_ANIMATION_EVENT_PROTO_ROOT,
        )?;
        let anim_value = self.new_string(&animation_name)?;
        let pseudo_value = self.new_string(&pseudo_element)?;
        self.dom_ui_store(cell, "\0animName", anim_value)?;
        self.dom_ui_store(cell, H_TRANS_ELAPSED, Val::number(elapsed_time))?;
        self.dom_ui_store(cell, H_TRANS_PSEUDO, pseudo_value)?;
        apply_new_target(self, event, new_target)
    }

    pub(crate) fn dom_anim_animation_name(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, "\0animName")
    }

    pub(crate) fn dom_anim_elapsed_time(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_TRANS_ELAPSED)
    }

    pub(crate) fn dom_anim_pseudo_element(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, H_TRANS_PSEUDO)
    }

    pub(crate) fn fire_animation_event_internal(
        &mut self,
        handle: u64,
        type_name: &str,
        animation_name: &str,
        elapsed_s: f64,
        pseudo_element: &str,
    ) -> Result<(), Fail<'gc>> {
        let path = self.dom_event_dispatch_keys(&handle.to_string(), type_name)?;
        let legacy = Self::legacy_webkit_event_type(type_name);
        let mut any_listener = false;
        for key in &path {
            if self.dom_target_has_any_listener_or_attr(key, type_name)? {
                any_listener = true;
                break;
            }
            if let Some(legacy_type) = legacy
                && self.dom_target_has_any_listener_or_attr(key, legacy_type)?
            {
                any_listener = true;
                break;
            }
        }
        if !any_listener {
            return Ok(());
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_ANIMATION_EVENT_PROTO_ROOT)
            .map_err(fail_gc)?;
        let time_stamp = self.dom_event_next_time_stamp()?;
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.proto = token.field(proto);
            object.primitive_id = FLAG_INITIALIZED | FLAG_TRUSTED | FLAG_BUBBLES;
            type_name.clone_into(&mut object.text);
            object.number = time_stamp;
            object
        })?;
        let event = Val::from_cell(cell);
        self.with_native_roots(|this| {
            let event_root = this.root_native(event);
            this.dom_event_attach_own_is_trusted(event_root.get(this))?;
            let anim_val = this.new_string(animation_name)?;
            let anim_root = this.root_native(anim_val);
            let pseudo_val = this.new_string(pseudo_element)?;
            let pseudo_root = this.root_native(pseudo_val);
            let elapsed = if elapsed_s.is_finite() {
                elapsed_s
            } else {
                0.0
            };
            if let Some(event_cell) = event_root.get(this).cell() {
                let anim = anim_root.get(this);
                this.dom_ui_store(event_cell, "\0animName", anim)?;
            }
            if let Some(event_cell) = event_root.get(this).cell() {
                this.dom_ui_store(event_cell, H_TRANS_ELAPSED, Val::number(elapsed))?;
            }
            if let Some(event_cell) = event_root.get(this).cell() {
                let pseudo = pseudo_root.get(this);
                this.dom_ui_store(event_cell, H_TRANS_PSEUDO, pseudo)?;
            }
            let event = event_root.get(this);
            this.dom_dispatch_path_host_trusted(event, &path)?;
            this.drain_microtasks()?;
            Ok(())
        })
    }

    pub(crate) fn flush_details_toggles_internal(&mut self) -> Result<usize, Fail<'gc>> {
        let toggles = self.dom_host_call(|host| host.drain_details_toggles())?;
        let count = toggles.len();
        for (handle, old_state, new_state) in toggles {
            let proto = self
                .scope
                .handle_from_named_root::<JsCell>(DOM_EVENT_PROTO_ROOT)
                .map_err(fail_gc)?;
            let time_stamp = self.dom_event_next_time_stamp()?;
            let cell = self.alloc_with(|token| {
                let mut object = JsCell::blank(KIND_DOM_EVENT);
                object.proto = token.field(proto);
                object.primitive_id = FLAG_INITIALIZED | FLAG_TRUSTED;
                "toggle".clone_into(&mut object.text);
                object.number = time_stamp;
                object
            })?;
            let event = Val::from_cell(cell);
            self.dom_event_attach_own_is_trusted(event)?;
            let old_v = self.new_string(&old_state)?;
            let new_v = self.new_string(&new_state)?;
            self.def_val(
                cell,
                &PKey::Str("oldState".to_owned()),
                old_v,
                false,
                true,
                true,
            )?;
            self.def_val(
                cell,
                &PKey::Str("newState".to_owned()),
                new_v,
                false,
                true,
                true,
            )?;
            let path = vec![handle.to_string()];
            self.dom_dispatch_path_host_trusted(event, &path)?;
            self.drain_microtasks()?;
        }
        Ok(count)
    }

    /// Fires trusted `readystatechange` (`"interactive"`), `DOMContentLoaded`,
    /// `readystatechange` (`"complete"`), and window `load` per WHATWG HTML §13.2.7.
    pub(crate) fn fire_dom_content_loaded_and_window_load_internal(
        &mut self,
    ) -> Result<(), Fail<'gc>> {
        let doc_handle = self.dom_primary_document_handle()?;
        let doc_key = doc_handle.to_string();

        // Step 1: transition current document readiness to "interactive" and
        // fire non-bubbling `readystatechange` at `document`.
        self.document_ready_state = "interactive";
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_EVENT_PROTO_ROOT)
            .map_err(fail_gc)?;
        let ts_rs1 = self.dom_event_next_time_stamp()?;
        let rs1_cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.proto = token.field(proto);
            object.primitive_id = FLAG_INITIALIZED | FLAG_TRUSTED;
            "readystatechange".clone_into(&mut object.text);
            object.number = ts_rs1;
            object
        })?;
        let rs1 = Val::from_cell(rs1_cell);
        self.dom_event_attach_own_is_trusted(rs1)?;
        self.dom_dispatch_path_host_trusted(rs1, std::slice::from_ref(&doc_key))?;
        self.drain_microtasks()?;

        // Step 4: fire bubbling `DOMContentLoaded` at `document`.
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_EVENT_PROTO_ROOT)
            .map_err(fail_gc)?;
        let ts1 = self.dom_event_next_time_stamp()?;
        let dcl_cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.proto = token.field(proto);
            object.primitive_id = FLAG_INITIALIZED | FLAG_TRUSTED | FLAG_BUBBLES;
            "DOMContentLoaded".clone_into(&mut object.text);
            object.number = ts1;
            object
        })?;
        let dcl = Val::from_cell(dcl_cell);
        self.dom_event_attach_own_is_trusted(dcl)?;
        let dcl_path = self.dom_event_dispatch_keys(&doc_key, "DOMContentLoaded")?;
        self.dom_dispatch_path_host_trusted(dcl, &dcl_path)?;
        self.drain_microtasks()?;

        // Step 7: transition current document readiness to "complete" and fire
        // non-bubbling `readystatechange` at `document`.
        self.document_ready_state = "complete";
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_EVENT_PROTO_ROOT)
            .map_err(fail_gc)?;
        let ts_rs2 = self.dom_event_next_time_stamp()?;
        let rs2_cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.proto = token.field(proto);
            object.primitive_id = FLAG_INITIALIZED | FLAG_TRUSTED;
            "readystatechange".clone_into(&mut object.text);
            object.number = ts_rs2;
            object
        })?;
        let rs2 = Val::from_cell(rs2_cell);
        self.dom_event_attach_own_is_trusted(rs2)?;
        self.dom_dispatch_path_host_trusted(rs2, std::slice::from_ref(&doc_key))?;
        self.drain_microtasks()?;

        // Step 8: fire `load` at `window`.
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_EVENT_PROTO_ROOT)
            .map_err(fail_gc)?;
        let ts2 = self.dom_event_next_time_stamp()?;
        let load_cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.proto = token.field(proto);
            object.primitive_id = FLAG_INITIALIZED | FLAG_TRUSTED;
            "load".clone_into(&mut object.text);
            object.number = ts2;
            object
        })?;
        let load_ev = Val::from_cell(load_cell);
        self.dom_event_attach_own_is_trusted(load_ev)?;
        self.dom_dispatch_path_host_trusted(load_ev, &[WINDOW_TARGET_KEY.to_owned()])?;
        self.drain_microtasks()?;
        Ok(())
    }

    /// Shared legacy-init guard: a no-op while the event is dispatching (WHATWG
    /// DOM §2.2), otherwise delegates to `update`.
    fn dom_ui_init_guard(
        &mut self,
        this: Val<'gc>,
        update: impl FnOnce(&mut Self, Gc<'gc, JsCell>) -> Result<(), Fail<'gc>>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        if self.dom_event_flag(cell, FLAG_DISPATCHING)? {
            return Ok(Val::undef());
        }
        update(self, cell)?;
        Ok(Val::undef())
    }

    /// `UIEvent.initUIEvent(type, bubbles, cancelable, view, detail)` (legacy).
    pub(crate) fn dom_ui_init_event(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        bubbles: Val<'gc>,
        cancelable: Val<'gc>,
        view: Val<'gc>,
        detail: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let type_name = self.to_string(type_arg)?;
        let bubbles = self.to_boolean(bubbles)?;
        let cancelable = self.to_boolean(cancelable)?;
        let view = if arg_count < 4 || self.is_undefined(view) {
            Val::null()
        } else {
            self.dom_ui_view(view)?
        };
        let detail = if arg_count < 5 || self.is_undefined(detail) {
            0.0
        } else {
            self.to_number(detail)?
        };
        self.dom_ui_init_guard(this, |vm, cell| {
            vm.dom_event_initialize(cell, &type_name, bubbles, cancelable)?;
            vm.dom_ui_store(cell, H_VIEW, view)?;
            vm.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
            Ok(())
        })
    }

    /// `MouseEvent.initMouseEvent(...)` (legacy, 15 parameters).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn dom_mouse_init_event(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        bubbles: Val<'gc>,
        cancelable: Val<'gc>,
        view: Val<'gc>,
        detail: Val<'gc>,
        screen_x: Val<'gc>,
        screen_y: Val<'gc>,
        client_x: Val<'gc>,
        client_y: Val<'gc>,
        ctrl: Val<'gc>,
        alt: Val<'gc>,
        shift: Val<'gc>,
        meta: Val<'gc>,
        button: Val<'gc>,
        related: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let type_name = self.to_string(type_arg)?;
        let bubbles = self.to_boolean(bubbles)?;
        let cancelable = self.to_boolean(cancelable)?;
        let view = if arg_count < 4 || self.is_undefined(view) {
            Val::null()
        } else {
            self.dom_ui_view(view)?
        };
        let number_or = |vm: &mut Self,
                         value: Val<'gc>,
                         count: usize,
                         index: usize|
         -> Result<f64, Fail<'gc>> {
            if arg_count < count || vm.is_undefined(value) {
                let _ = index;
                return Ok(0.0);
            }
            vm.to_number(value)
        };
        let flag_or = |vm: &mut Self, value: Val<'gc>, count: usize| -> Result<bool, Fail<'gc>> {
            if arg_count < count || vm.is_undefined(value) {
                return Ok(false);
            }
            vm.to_boolean(value)
        };
        let detail = number_or(self, detail, 5, 0)?;
        let screen_x = number_or(self, screen_x, 6, 0)?;
        let screen_y = number_or(self, screen_y, 7, 0)?;
        let client_x = number_or(self, client_x, 8, 0)?;
        let client_y = number_or(self, client_y, 9, 0)?;
        let ctrl = flag_or(self, ctrl, 10)?;
        let alt = flag_or(self, alt, 11)?;
        let shift = flag_or(self, shift, 12)?;
        let meta = flag_or(self, meta, 13)?;
        let button = number_or(self, button, 14, 0)?;
        let related = if arg_count < 16 || self.is_null(related) || self.is_undefined(related) {
            Val::null()
        } else {
            related
        };
        self.dom_ui_init_guard(this, |vm, cell| {
            vm.dom_event_initialize(cell, &type_name, bubbles, cancelable)?;
            vm.dom_ui_store(cell, H_VIEW, view)?;
            vm.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
            vm.dom_ui_store(cell, H_SCREEN_X, Val::number(screen_x))?;
            vm.dom_ui_store(cell, H_SCREEN_Y, Val::number(screen_y))?;
            vm.dom_ui_store(cell, H_CLIENT_X, Val::number(client_x))?;
            vm.dom_ui_store(cell, H_CLIENT_Y, Val::number(client_y))?;
            vm.dom_ui_store(cell, H_CTRL, Val::bool(ctrl))?;
            vm.dom_ui_store(cell, H_ALT, Val::bool(alt))?;
            vm.dom_ui_store(cell, H_SHIFT, Val::bool(shift))?;
            vm.dom_ui_store(cell, H_META, Val::bool(meta))?;
            vm.dom_ui_store(cell, H_BUTTON, Val::number(button))?;
            vm.dom_ui_store(cell, H_BUTTONS, Val::number(0.0))?;
            vm.dom_ui_store(cell, H_RELATED, related)?;
            Ok(())
        })
    }

    /// `KeyboardEvent.initKeyboardEvent(...)` (legacy, WebKit nine-argument form
    /// plus the modern key/location tail). Only the dispatch guard is
    /// observable in `init-while-dispatching`; otherwise positional arguments
    /// update the most common members.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn dom_keyboard_init_event(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        bubbles: Val<'gc>,
        cancelable: Val<'gc>,
        view: Val<'gc>,
        key: Val<'gc>,
        location: Val<'gc>,
        modifiers: Val<'gc>,
        repeat: Val<'gc>,
        locale: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let type_name = self.to_string(type_arg)?;
        let bubbles = self.to_boolean(bubbles)?;
        let cancelable = self.to_boolean(cancelable)?;
        let view = if arg_count < 4 || self.is_undefined(view) {
            Val::null()
        } else {
            self.dom_ui_view(view)?
        };
        let key = if arg_count < 5 || self.is_undefined(key) {
            None
        } else {
            Some(self.to_string(key)?)
        };
        let location = if arg_count < 6 || self.is_undefined(location) {
            None
        } else {
            Some(self.to_number(location)?)
        };
        let repeat = if arg_count < 9 || self.is_undefined(repeat) {
            None
        } else {
            Some(self.to_boolean(repeat)?)
        };
        let modifiers = if arg_count < 7 || self.is_undefined(modifiers) {
            None
        } else {
            Some(self.to_string(modifiers)?)
        };
        let locale = if arg_count < 10 || self.is_undefined(locale) {
            None
        } else {
            Some(self.to_string(locale)?)
        };
        let _ = locale;
        self.dom_ui_init_guard(this, |vm, cell| {
            vm.dom_event_initialize(cell, &type_name, bubbles, cancelable)?;
            vm.dom_ui_store(cell, H_VIEW, view)?;
            if let Some(key) = key.clone() {
                let value = vm.new_string(&key)?;
                vm.dom_ui_store(cell, H_KEY, value)?;
            }
            if let Some(location) = location {
                vm.dom_ui_store(cell, H_LOCATION, Val::number(location))?;
            }
            if let Some(repeat) = repeat {
                vm.dom_ui_store(cell, H_REPEAT, Val::bool(repeat))?;
            }
            if let Some(modifiers) = modifiers.clone() {
                let lower = modifiers.to_ascii_lowercase();
                let has = |name: &str| lower.contains(name);
                vm.dom_ui_store(cell, H_CTRL, Val::bool(has("ctrl")))?;
                vm.dom_ui_store(cell, H_SHIFT, Val::bool(has("shift")))?;
                vm.dom_ui_store(cell, H_ALT, Val::bool(has("alt")))?;
                vm.dom_ui_store(cell, H_META, Val::bool(has("meta")))?;
            }
            Ok(())
        })
    }

    /// `FocusEvent.initFocusEvent(type, bubbles, cancelable, view, detail,
    /// relatedTarget)` (legacy).
    pub(crate) fn dom_focus_init_event(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        bubbles: Val<'gc>,
        cancelable: Val<'gc>,
        view: Val<'gc>,
        detail: Val<'gc>,
        related: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let type_name = self.to_string(type_arg)?;
        let bubbles = self.to_boolean(bubbles)?;
        let cancelable = self.to_boolean(cancelable)?;
        let view = if arg_count < 4 || self.is_undefined(view) {
            Val::null()
        } else {
            self.dom_ui_view(view)?
        };
        let detail = if arg_count < 5 || self.is_undefined(detail) {
            0.0
        } else {
            self.to_number(detail)?
        };
        let related = if arg_count < 6 || self.is_null(related) || self.is_undefined(related) {
            Val::null()
        } else {
            related
        };
        self.dom_ui_init_guard(this, |vm, cell| {
            vm.dom_event_initialize(cell, &type_name, bubbles, cancelable)?;
            vm.dom_ui_store(cell, H_VIEW, view)?;
            vm.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
            vm.dom_ui_store(cell, H_RELATED, related)?;
            Ok(())
        })
    }

    /// `CompositionEvent.initCompositionEvent(type, bubbles, cancelable, view,
    /// data)` (legacy).
    pub(crate) fn dom_composition_init_event(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        bubbles: Val<'gc>,
        cancelable: Val<'gc>,
        view: Val<'gc>,
        data: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let type_name = self.to_string(type_arg)?;
        let bubbles = self.to_boolean(bubbles)?;
        let cancelable = self.to_boolean(cancelable)?;
        let view = if arg_count < 4 || self.is_undefined(view) {
            Val::null()
        } else {
            self.dom_ui_view(view)?
        };
        let data = if arg_count < 5 || self.is_undefined(data) {
            String::new()
        } else {
            self.to_string(data)?
        };
        self.dom_ui_init_guard(this, |vm, cell| {
            vm.dom_event_initialize(cell, &type_name, bubbles, cancelable)?;
            vm.dom_ui_store(cell, H_VIEW, view)?;
            let value = vm.new_string(&data)?;
            vm.dom_ui_store(cell, H_DATA, value)?;
            Ok(())
        })
    }

    /// `TextEvent.initTextEvent(type, bubbles, cancelable, view, data)`
    /// (legacy UI Events §5.8). Spec: the default `data` value in the IDL is the
    /// string "undefined"; otherwise the initializer matches `initUIEvent`.
    pub(crate) fn dom_text_init_event(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        bubbles: Val<'gc>,
        cancelable: Val<'gc>,
        view: Val<'gc>,
        data: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let type_name = self.to_string(type_arg)?;
        let bubbles = self.to_boolean(bubbles)?;
        let cancelable = self.to_boolean(cancelable)?;
        let view = if arg_count < 4 || self.is_undefined(view) {
            Val::null()
        } else {
            self.dom_ui_view(view)?
        };
        let data = if arg_count < 5 || self.is_undefined(data) {
            "undefined".to_owned()
        } else {
            self.to_string(data)?
        };
        self.dom_ui_init_guard(this, |vm, cell| {
            vm.dom_event_initialize(cell, &type_name, bubbles, cancelable)?;
            vm.dom_ui_store(cell, H_VIEW, view)?;
            let value = vm.new_string(&data)?;
            vm.dom_ui_store(cell, H_DATA, value)?;
            Ok(())
        })
    }

    /// Fires one host-generated `MouseEvent` at the DOM node identified by
    /// `handle`, returning whether the event's default action may proceed
    /// (`!defaultPrevented`).
    ///
    /// Spec: UI Events §3.2/§5.3 and WHATWG DOM §2.9. The event is trusted
    /// (host dispatch, not `dispatchEvent`), bubbles, is cancelable and
    /// composed, and carries the host's client coordinates, button, and
    /// button state. Running the activation behavior — following a link,
    /// toggling a checkbox, submitting a form — is the embedder's job
    /// (WHATWG HTML §6.5); this only dispatches and reports the verdict.
    /// Non-finite coordinates are reported as 0 rather than leaking `NaN`.
    pub(crate) fn fire_host_mouse_event(
        &mut self,
        handle: u64,
        kind: HostMouseEvent,
        client_x: f64,
        client_y: f64,
        button: u16,
    ) -> Result<bool, Fail<'gc>> {
        let type_name = kind.type_name();
        let (cell, event) = self.dom_ui_alloc(
            type_name,
            true,
            true,
            true,
            crate::native::DOM_MOUSE_EVENT_PROTO_ROOT,
        )?;
        // Host dispatch is trusted (WHATWG DOM §2.9); `dom_ui_alloc` only sets
        // the init-dictionary flags, so the bit is set here exactly as
        // `fire_element_load` does.
        let flags = self.dom_event_flags(cell)? | FLAG_TRUSTED;
        self.dom_event_set_flags(cell, flags)?;
        let client_x = if client_x.is_finite() { client_x } else { 0.0 };
        let client_y = if client_y.is_finite() { client_y } else { 0.0 };
        // No screen mapping exists in this tier: screen coordinates repeat the
        // client coordinates rather than pretending to know the window origin.
        self.dom_ui_store(cell, H_VIEW, Val::null())?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(kind.detail()))?;
        self.dom_ui_store(cell, H_SCREEN_X, Val::number(client_x))?;
        self.dom_ui_store(cell, H_SCREEN_Y, Val::number(client_y))?;
        self.dom_ui_store(cell, H_CLIENT_X, Val::number(client_x))?;
        self.dom_ui_store(cell, H_CLIENT_Y, Val::number(client_y))?;
        self.dom_ui_store(cell, H_BUTTON, Val::number(f64::from(button)))?;
        self.dom_ui_store(cell, H_BUTTONS, Val::number(kind.buttons()))?;
        self.dom_ui_store(cell, H_CTRL, Val::bool(false))?;
        self.dom_ui_store(cell, H_SHIFT, Val::bool(false))?;
        self.dom_ui_store(cell, H_ALT, Val::bool(false))?;
        self.dom_ui_store(cell, H_META, Val::bool(false))?;
        self.dom_ui_store(cell, H_RELATED, Val::null())?;
        let path = self.dom_event_dispatch_keys(&handle.to_string(), type_name)?;
        let verdict = self.dom_dispatch_path_host_trusted(event, &path)?;
        let allowed = self.as_bool(verdict).unwrap_or(false);
        self.drain_microtasks()?;
        Ok(allowed)
    }

    /// Fires a non-bubbling, non-cancelable `load` event on the DOM element at `handle`
    /// (WHATWG HTML §4.8.5 and §4.8.7).
    pub(crate) fn fire_element_load(&mut self, handle: u64) -> Result<(), Fail<'gc>> {
        self.fire_element_simple_event(handle, "load")
    }

    /// Fires a non-bubbling, non-cancelable `error` event on the DOM element at `handle`
    /// (WHATWG HTML §4.12.1).
    pub(crate) fn fire_element_error(&mut self, handle: u64) -> Result<(), Fail<'gc>> {
        self.fire_element_simple_event(handle, "error")
    }

    fn fire_element_simple_event(&mut self, handle: u64, type_name: &str) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let proto = vm
                .scope
                .handle_from_named_root::<JsCell>(DOM_EVENT_PROTO_ROOT)
                .map_err(fail_gc)?;
            let time_stamp = vm.dom_event_next_time_stamp()?;
            let cell = vm.alloc_with(|token| {
                let mut object = JsCell::blank(KIND_DOM_EVENT);
                object.proto = token.field(proto);
                object.primitive_id = FLAG_INITIALIZED | FLAG_TRUSTED;
                type_name.clone_into(&mut object.text);
                object.number = time_stamp;
                object
            })?;
            let event_root = vm.root_native(Val::from_cell(cell));
            vm.dom_event_attach_own_is_trusted(event_root.get(vm))?;
            // The IDL `on<type>` slot runs here unless the element carries an
            // `on<type>` content attribute: that attribute is compiled and invoked
            // by the dispatch's AT_TARGET bubble step below, and a body/frameset
            // attribute forwards to the same window slot, so running both would
            // invoke one handler twice.
            let handler_attr = format!("on{type_name}");
            let handle_key = handle.to_string();
            if !vm.dom_event_handler_attribute_present(handle, &handler_attr)?
                && !vm.dom_has_active_idl_handler(&handle_key, type_name)?
            {
                let target = vm.dom_wrap(handle)?;
                let target_root = vm.root_native(target);
                let on_handler = vm.get_str(target_root.get(vm), &handler_attr)?;
                let on_handler_root = vm.root_native(on_handler);
                if vm.is_callable(on_handler_root.get(vm))? {
                    if let Some(ev_cell) = event_root.get(vm).cell() {
                        vm.dom_event_set_target_key(ev_cell, 0, Some(&handle_key))?;
                        vm.dom_event_set_target_key(ev_cell, 1, Some(&handle_key))?;
                        vm.dom_event_set_phase(ev_cell, PHASE_AT_TARGET)?;
                    }
                    let call_res = vm.call_value(
                        on_handler_root.get(vm),
                        target_root.get(vm),
                        &[event_root.get(vm)],
                        CallMode::Call,
                    );
                    if let Some(ev_cell) = event_root.get(vm).cell() {
                        vm.dom_event_set_target_key(ev_cell, 1, None)?;
                        vm.dom_event_set_phase(ev_cell, 0)?;
                    }
                    call_res?;
                }
            }
            let path = vec![handle_key];
            vm.dom_dispatch_path_host_trusted(event_root.get(vm), &path)?;
            vm.drain_microtasks()?;
            Ok(())
        })
    }

    /// Fires a trusted `transitionend` event at the DOM node identified by
    /// `handle` (CSS Transitions Level 2 §4). The event bubbles and is
    /// composed but not cancelable, as the transition event kinds are; the
    /// `ontransitionend` IDL property runs at the target before the listener
    /// path unless the element carries an `ontransitionend` content attribute,
    /// which the dispatch's AT_TARGET bubble step compiles and runs instead.
    pub(crate) fn fire_transition_end_event(
        &mut self,
        handle: u64,
        property: &str,
        elapsed_s: f64,
        pseudo_element: &str,
    ) -> Result<(), Fail<'gc>> {
        self.fire_transition_event_internal(
            handle,
            "transitionend",
            property,
            elapsed_s,
            pseudo_element,
        )
    }

    pub(crate) fn fire_transition_event_internal(
        &mut self,
        handle: u64,
        type_name: &str,
        property: &str,
        elapsed_s: f64,
        pseudo_element: &str,
    ) -> Result<(), Fail<'gc>> {
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_TRANSITION_EVENT_PROTO_ROOT)
            .map_err(fail_gc)?;
        let time_stamp = self.dom_event_next_time_stamp()?;
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.proto = token.field(proto);
            object.primitive_id = FLAG_INITIALIZED | FLAG_TRUSTED | FLAG_BUBBLES | FLAG_COMPOSED;
            type_name.clone_into(&mut object.text);
            object.number = time_stamp;
            object
        })?;
        let event = Val::from_cell(cell);
        self.dom_event_attach_own_is_trusted(event)?;
        let property_value = self.new_string(property)?;
        let pseudo_value = self.new_string(pseudo_element)?;
        self.dom_ui_store(cell, H_TRANS_PROPERTY, property_value)?;
        let elapsed = if elapsed_s.is_finite() {
            elapsed_s
        } else {
            0.0
        };
        self.dom_ui_store(cell, H_TRANS_ELAPSED, Val::number(elapsed))?;
        self.dom_ui_store(cell, H_TRANS_PSEUDO, pseudo_value)?;
        // See `fire_element_load`: a content attribute, when present, owns the
        // handler and the dispatch step runs it.
        let handler_attr = format!("on{type_name}");
        if !self.dom_event_handler_attribute_present(handle, &handler_attr)?
            && !self.dom_has_active_idl_handler(&handle.to_string(), type_name)?
        {
            let target = self.dom_wrap(handle)?;
            let on_handler = self.get_str(target, &handler_attr)?;
            if self.is_callable(on_handler)? {
                self.dom_event_set_target_key(cell, 0, Some(&handle.to_string()))?;
                self.dom_event_set_target_key(cell, 1, Some(&handle.to_string()))?;
                self.dom_event_set_phase(cell, PHASE_AT_TARGET)?;
                let call_res = self.call_value(on_handler, target, &[event], CallMode::Call);
                self.dom_event_set_target_key(cell, 1, None)?;
                self.dom_event_set_phase(cell, 0)?;
                call_res?;
            }
        }
        let path = self.dom_event_dispatch_keys_composed(&handle.to_string(), type_name, true)?;
        self.dom_dispatch_path_host_trusted(event, &path)?;
        self.drain_microtasks()?;
        Ok(())
    }
}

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

impl HostMouseEvent {
    /// The DOM event type this kind fires.
    #[must_use]
    pub const fn type_name(self) -> &'static str {
        match self {
            Self::Down => "mousedown",
            Self::Up => "mouseup",
            Self::Click => "click",
        }
    }

    /// `MouseEvent.buttons` while this event fires (UI Events §5.3): the
    /// primary button is held during `mousedown` and released by `mouseup`
    /// and `click`.
    #[must_use]
    pub const fn buttons(self) -> f64 {
        match self {
            Self::Down => 1.0,
            Self::Up | Self::Click => 0.0,
        }
    }

    /// `MouseEvent.detail`: `mousedown`/`mouseup` report 0, `click` the
    /// current click count, which a single host click reports as 1.
    #[must_use]
    pub const fn detail(self) -> f64 {
        match self {
            Self::Down | Self::Up => 0.0,
            Self::Click => 1.0,
        }
    }
}

impl crate::Realm {
    /// Whether the hidden `web.dom.lastError` slot holds a recorded handler or
    /// listener exception.
    ///
    /// Test-only: no web-facing API exposes the realm's exception slot, so the
    /// VM's integration tests use this to prove that a throwing
    /// `on<type>` handler was recorded as data instead of aborting dispatch.
    #[cfg(test)]
    pub(crate) fn dom_last_error_present(&mut self) -> Result<bool, crate::VmError> {
        self.with_interp(|vm| {
            let root = vm
                .scope
                .handle_from_named_root::<JsCell>(DOM_LAST_ERROR_ROOT)
                .map_err(fail_gc)
                .map_err(|fail| vm.fail_to_vm(fail))?;
            let value = vm
                .get_str(Val::from_cell(root), "0")
                .map_err(|fail| vm.fail_to_vm(fail))?;
            Ok(!vm.is_undefined(value))
        })
    }

    /// Fires a `load` event at the DOM node identified by `handle` (WHATWG HTML §4.8.5, §4.8.7).
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when the callback throws or the interpreter fails.
    pub fn fire_dom_load(&mut self, handle: u64) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.fire_element_load(handle)
                .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Fires an `error` event at the DOM node identified by `handle` (WHATWG HTML §4.12.1).
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when the callback throws or the interpreter fails.
    pub fn fire_dom_error(&mut self, handle: u64) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.fire_element_error(handle)
                .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Sets `document.currentScript` to the DOM wrapper for `handle`, or `null`
    /// when `None` (WHATWG HTML §4.12.1).
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when the realm cannot update the document object.
    pub fn set_current_script(&mut self, handle: Option<u64>) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.with_native_roots(|vm| {
                let doc = vm.get_str(Val::from_cell(vm.global), "document")?;
                if doc.cell().is_none() {
                    return Ok(());
                }
                let doc_root = vm.root_native(doc);
                let value = match handle {
                    Some(id) => vm.dom_wrap(id)?,
                    None => Val::null(),
                };
                let value_root = vm.root_native(value);
                let Some(doc_cell) = doc_root.get(vm).cell() else {
                    return Ok(());
                };
                let key = PKey::Str("currentScript".to_owned());
                vm.def_val(doc_cell, &key, value_root.get(vm), true, true, true)
            })
            .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Fires a host-generated mouse event at the DOM node identified by
    /// `handle`, returning `false` when a listener canceled the event (so the
    /// caller must skip the activation behavior).
    ///
    /// Spec: UI Events §3.2/§5.3, WHATWG DOM §2.9, WHATWG HTML §6.5.
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when a listener throws or the interpreter fails.
    pub fn fire_dom_mouse_event(
        &mut self,
        handle: u64,
        kind: HostMouseEvent,
        client_x: f64,
        client_y: f64,
        button: u16,
    ) -> Result<bool, crate::VmError> {
        self.with_interp(|vm| {
            vm.fire_host_mouse_event(handle, kind, client_x, client_y, button)
                .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Fires a `transitionend` event at the DOM node identified by `handle`
    /// (CSS Transitions Level 2 §4). `elapsed_s` is the active-phase duration
    /// in seconds, excluding delay.
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when the callback throws or the interpreter fails.
    pub fn fire_transition_end(
        &mut self,
        handle: u64,
        property: &str,
        elapsed_s: f64,
        pseudo_element: &str,
    ) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.fire_transition_end_event(handle, property, elapsed_s, pseudo_element)
                .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Fires a trusted `TransitionEvent` (`transitionrun`, `transitionstart`,
    /// `transitioncancel`, `transitionend`) at `handle` (CSS Transitions Level 2 §4).
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when dispatch fails.
    pub fn fire_transition_event(
        &mut self,
        handle: u64,
        type_name: &str,
        property: &str,
        elapsed_s: f64,
        pseudo_element: &str,
    ) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.fire_transition_event_internal(
                handle,
                type_name,
                property,
                elapsed_s,
                pseudo_element,
            )
            .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Fires a trusted CSS `AnimationEvent` (`animationstart`, `animationiteration`,
    /// `animationend`, `animationcancel`) at `handle` (CSS Animations Level 1 §4.2).
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when dispatch fails.
    pub fn fire_animation_event(
        &mut self,
        handle: u64,
        type_name: &str,
        animation_name: &str,
        elapsed_s: f64,
        pseudo_element: &str,
    ) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.fire_animation_event_internal(
                handle,
                type_name,
                animation_name,
                elapsed_s,
                pseudo_element,
            )
            .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Dispatches a batch of trusted CSS animation events in a single VM epoch.
    ///
    /// Spec: CSS Animations 1 §4.2.
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when dispatch fails.
    pub fn fire_animation_events_batch(
        &mut self,
        events: &[(u64, &str, &str, f64, &str)],
    ) -> Result<(), crate::VmError> {
        if events.is_empty() {
            return Ok(());
        }
        self.with_interp(|vm| {
            for &(handle, type_name, animation_name, elapsed_s, pseudo_element) in events {
                vm.fire_animation_event_internal(
                    handle,
                    type_name,
                    animation_name,
                    elapsed_s,
                    pseudo_element,
                )
                .map_err(|fail| vm.fail_to_vm(fail))?;
            }
            Ok(())
        })
    }

    /// Drains pending `<details>` toggle tasks and dispatches trusted `toggle` events.
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when dispatch fails.
    pub fn flush_details_toggles(&mut self) -> Result<usize, crate::VmError> {
        self.with_interp(|vm| {
            vm.flush_details_toggles_internal()
                .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Fires trusted `DOMContentLoaded` on `document` and trusted `load` on `window`.
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when dispatch fails.
    pub fn fire_dom_content_loaded_and_window_load(&mut self) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.fire_dom_content_loaded_and_window_load_internal()
                .map_err(|fail| vm.fail_to_vm(fail))
        })
    }
}
