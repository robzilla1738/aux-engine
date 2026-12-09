//! DOM events inside the interpreter.
//!
//! Spec: WHATWG DOM §2.9 (events), UI Events (`Event`, `CustomEvent`), and
//! WHATWG DOM §2.7 (`addEventListener`/`removeEventListener`). The host owns
//! the tree, so the VM reads only `parent(handle)` to build the ancestor path;
//! every callback, listener record, and event slot lives on the JavaScript
//! heap so it survives the per-evaluation interpreter epoch.
//!
//! Listener storage is one hidden rooted array of record arrays
//! `[target, type, callback, flags]`, where `target` is a decimal host handle
//! for a node or [`WINDOW_TARGET_KEY`](super::window_event::WINDOW_TARGET_KEY)
//! for the realm global. Records are strong references for the
//! life of the realm, as the document requires. A removal sets the record's
//! `removed` bit instead of compacting the array, so a dispatch snapshot taken
//! before the removal observes exactly the WHATWG rule that a removed listener
//! does not run while later listeners keep their place.
//!
//! Dispatch order is WHATWG DOM: capture from the root down to the target's
//! parent, the target's capture listeners, the target's bubble listeners, then
//! bubbling up to the root when `bubbles` is set. A listener exception is
//! recorded as data in the hidden `web.dom.lastError` root and dispatch
//! continues — the realm has no global error handler in this tier, so this
//! mirrors `ae_dom::DispatchOutcome`'s trace-as-data convention rather than
//! aborting the dispatch with the throw. `#![forbid(unsafe_code)]` still holds:
//! every value is an ordinary traced `Val`/`Slot`.

use ae_gc::Gc;

use super::exec_run::{fail_gc, write_slot};
use super::window_event::WINDOW_TARGET_KEY;
use super::{CallMode, Fail, Interp, Val, host};
use crate::cell::{JsCell, KIND_DOM_EVENT};
use crate::native::{
    DOM_CUSTOM_EVENT_PROTO_ROOT, DOM_EVENT_PROTO_ROOT, DOM_LAST_ERROR_ROOT, DOM_LISTENERS_ROOT,
    apply_new_target,
};
use crate::value;

/// `EventInit.bubbles`: bubble past the target when the path allows it.
const FLAG_BUBBLES: u32 = 1 << 0;
/// `EventInit.cancelable`: `preventDefault` may set `defaultPrevented`.
const FLAG_CANCELABLE: u32 = 1 << 1;
/// `defaultPrevented` was set by a listener.
const FLAG_DEFAULT_PREVENTED: u32 = 1 << 2;
/// `stopPropagation` was called.
const FLAG_STOP: u32 = 1 << 3;
/// `stopImmediatePropagation` was called.
const FLAG_STOP_IMMEDIATE: u32 = 1 << 4;
/// `Event.isTrusted`. Script-created events never set this bit.
const FLAG_TRUSTED: u32 = 1 << 5;
/// The event is currently inside `dispatchEvent`.
const FLAG_DISPATCHING: u32 = 1 << 6;
/// `EventInit.composed`. Retained even though this tier has no shadow trees.
const FLAG_COMPOSED: u32 = 1 << 7;
/// The event completed a dispatch; `composedPath()` returns an empty path.
const FLAG_DISPATCHED: u32 = 1 << 10;
/// `eventPhase` occupies bits 8-9: 0 `NONE`, 1 `CAPTURING_PHASE`,
/// 2 `AT_TARGET`, 3 `BUBBLING_PHASE`.
const PHASE_SHIFT: u32 = 8;
const PHASE_MASK: u32 = 3 << PHASE_SHIFT;

/// Listener record flag: the callback runs during capture.
const LISTENER_CAPTURE: u32 = 1 << 0;
/// Listener record flag: remove the listener before invoking it.
const LISTENER_ONCE: u32 = 1 << 1;
/// Listener record flag: removed by `removeEventListener` or `once`.
const LISTENER_REMOVED: u32 = 1 << 2;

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
    fn dom_event_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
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
            .mutate_cell(cell, |object, _| object.primitive_id = flags)
            .map_err(fail_gc)
    }

    fn dom_event_flag(&mut self, cell: Gc<'gc, JsCell>, flag: u32) -> Result<bool, Fail<'gc>> {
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
            .keys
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
                while object.keys.len() <= slot {
                    object.keys.push(String::new());
                }
                if let Some(text) = object.keys.get_mut(slot) {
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
        if key.is_empty() {
            return Ok(None);
        }
        if key == WINDOW_TARGET_KEY {
            return self.window_object().map(Some);
        }
        let handle = key
            .parse::<u64>()
            .map_err(|_| host("DOM event holds a corrupt handle"))?;
        self.dom_wrap(handle).map(Some)
    }

    /// `CustomEvent.detail`; `undefined` for a plain `Event`.
    fn dom_event_detail(&mut self, cell: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        let imm = self.scope.get(cell).map_err(fail_gc)?.promise_result.imm;
        match self
            .scope
            .read_field(cell, |object| &object.promise_result.edge)
            .map_err(fail_gc)?
        {
            Some(detail) => Ok(Val::from_cell(detail)),
            None => Ok(Val::bits(imm)),
        }
    }

    fn dom_event_set_detail(
        &mut self,
        cell: Gc<'gc, JsCell>,
        detail: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(cell, |object, token| {
                write_slot(token, &mut object.promise_result, detail);
            })
            .map_err(fail_gc)
    }

    /// `Event(type, eventInitDict)` / `CustomEvent(type, customEventInitDict)`.
    ///
    /// Spec: WHATWG DOM §2.9 (`Event` constructor) and UI Events
    /// (`CustomEvent` constructor). Calling either constructor without `new`
    /// is a `TypeError`, and an empty type is a `TypeError`.
    pub(crate) fn dom_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        custom: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let name = if custom { "CustomEvent" } else { "Event" };
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error(&format!("Constructor {name} requires 'new'")));
        }
        let type_name = self.to_string(type_arg)?;
        if type_name.is_empty() {
            return Err(self.type_error("The event type must not be empty"));
        }
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = match dictionary {
            Some(dictionary) => (
                self.dom_dictionary_bool(dictionary, "bubbles")?,
                self.dom_dictionary_bool(dictionary, "cancelable")?,
                self.dom_dictionary_bool(dictionary, "composed")?,
            ),
            None => (false, false, false),
        };
        let detail = if custom {
            match dictionary {
                Some(dictionary) => {
                    let detail = self.get_str(dictionary, "detail")?;
                    if self.is_undefined(detail) {
                        Val::null()
                    } else {
                        detail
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
        let proto_root = if custom {
            DOM_CUSTOM_EVENT_PROTO_ROOT
        } else {
            DOM_EVENT_PROTO_ROOT
        };
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(proto_root)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.proto = token.field(proto);
            object.primitive_id = flags;
            object.text = type_name;
            object
        })?;
        let event = Val::from_cell(cell);
        if custom {
            self.dom_event_set_detail(cell, detail)?;
        }
        apply_new_target(self, event, new_target)
    }

    fn dom_dictionary(&mut self, value: Val<'gc>) -> Result<Option<Val<'gc>>, Fail<'gc>> {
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

    pub(crate) fn dom_event_prevent_default(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        // Spec: WHATWG DOM §2.9, cancel an event. Passive listeners do not
        // exist in this lane, so cancelable is the only gate.
        if self.dom_event_flag(cell, FLAG_CANCELABLE)? {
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
    /// the plain ancestor chain from the target through the document. A
    /// `Window` target has no host handle and no ancestors, so its path is the
    /// window itself.
    pub(crate) fn dom_event_composed_path(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        let array = self.new_array()?;
        if self.dom_event_flag(cell, FLAG_DISPATCHED)? {
            return Ok(array);
        }
        let key = self.dom_event_target_key(cell, 0)?;
        if key.is_empty() {
            return Ok(array);
        }
        if key == WINDOW_TARGET_KEY {
            let window = self.window_object()?;
            self.set_str(array, "0", window, true)?;
            return Ok(array);
        }
        let target = key
            .parse::<u64>()
            .map_err(|_| host("DOM event holds a corrupt handle"))?;
        let path = self.dom_ancestor_path(target)?;
        for (index, handle) in path.iter().enumerate() {
            let wrapper = self.dom_wrap(*handle)?;
            self.set_str(array, &index.to_string(), wrapper, true)?;
        }
        Ok(array)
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
        if !self.to_boolean(value)? && self.dom_event_flag(cell, FLAG_CANCELABLE)? {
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
        let key = self.dom_handle(this)?.to_string();
        self.dom_add_listener_for(&key, type_arg, callback, options)
    }

    /// `addEventListener` for one listener-registry key.
    ///
    /// Spec: WHATWG DOM §2.7. A node registers under its decimal host handle
    /// and the `Window` target (`exec/window_event.rs`) under
    /// [`WINDOW_TARGET_KEY`], so both share the duplicate and `once` rules.
    pub(crate) fn dom_add_listener_for(
        &mut self,
        key: &str,
        type_arg: Val<'gc>,
        callback: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let type_name = self.to_string(type_arg)?;
        let Some(callback) = self.dom_listener_callback(callback)? else {
            return Ok(Val::undef());
        };
        let (capture, once) = self.dom_listener_options(options)?;
        let mut flags = 0;
        if capture {
            flags |= LISTENER_CAPTURE;
        }
        if once {
            flags |= LISTENER_ONCE;
        }
        let registry = self.dom_listener_registry()?;
        // WHATWG DOM §2.7: adding an event listener with the same type,
        // callback, and capture flag as an existing non-removed listener is a
        // no-op. A removed record does not block re-adding the listener.
        let length = self.dom_listener_count(registry)?;
        for index in 0..length {
            let record = self.get_str(registry, &index.to_string())?;
            if record.cell.is_none() {
                continue;
            }
            let record_handle = self.dom_record_string(record, 0)?;
            let record_type = self.dom_record_string(record, 1)?;
            let record_flags = self.dom_record_flags(record)?;
            if record_handle != key
                || record_type != type_name
                || u32::from(record_flags & LISTENER_CAPTURE != 0) != u32::from(capture)
                || record_flags & LISTENER_REMOVED != 0
            {
                continue;
            }
            let registered = self.get_str(record, "2")?;
            if self.same_value(registered, callback)? {
                return Ok(Val::undef());
            }
        }
        let record = self.new_array()?;
        let handle_text = self.new_string(key)?;
        let type_value = self.new_string(&type_name)?;
        self.set_str(record, "0", handle_text, true)?;
        self.set_str(record, "1", type_value, true)?;
        self.set_str(record, "2", callback, true)?;
        self.set_str(record, "3", Val::number(f64::from(flags)), true)?;
        let index = self.dom_listener_count(registry)?;
        self.set_str(registry, &index.to_string(), record, true)?;
        Ok(Val::undef())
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
    /// compared; the first matching record loses its `removed` flag.
    pub(crate) fn dom_remove_listener_for(
        &mut self,
        key: &str,
        type_arg: Val<'gc>,
        callback: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let type_name = self.to_string(type_arg)?;
        let Some(callback) = self.dom_listener_callback(callback)? else {
            return Ok(Val::undef());
        };
        let (capture, _) = self.dom_listener_options(options)?;
        let capture = u32::from(capture);
        let registry = self.dom_listener_registry()?;
        let length = self.dom_listener_count(registry)?;
        for index in 0..length {
            let record = self.get_str(registry, &index.to_string())?;
            if record.cell.is_none() {
                continue;
            }
            let record_handle = self.dom_record_string(record, 0)?;
            let record_type = self.dom_record_string(record, 1)?;
            let record_flags = self.dom_record_flags(record)?;
            if record_handle != key
                || record_type != type_name
                || u32::from(record_flags & LISTENER_CAPTURE != 0) != capture
            {
                continue;
            }
            let registered = self.get_str(record, "2")?;
            if !self.same_value(registered, callback)? {
                continue;
            }
            self.set_str(
                record,
                "3",
                Val::number(f64::from(record_flags | LISTENER_REMOVED)),
                true,
            )?;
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
        let path: Vec<String> = self
            .dom_ancestor_path(target)?
            .into_iter()
            .map(|handle| handle.to_string())
            .collect();
        self.dom_dispatch_path(event, &path)
    }

    /// The WHATWG DOM §2.9 dispatch algorithm over `path`, target first.
    ///
    /// A path entry is a listener-registry key: a decimal host handle for a
    /// node, or [`WINDOW_TARGET_KEY`] for the realm global. A node dispatch
    /// builds the ancestor chain; the `Window` target passes a single entry,
    /// so its capture and bubble listeners both run `AT_TARGET`.
    pub(crate) fn dom_dispatch_path(
        &mut self,
        event: Val<'gc>,
        path: &[String],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let event_cell = self.dom_event_argument(event)?;
        if self.dom_event_flag(event_cell, FLAG_DISPATCHING)? {
            return Err(
                self.dom_exception("InvalidStateError", "The event is already being dispatched")
            );
        }
        let type_name = self.scope.get(event_cell).map_err(fail_gc)?.text.clone();
        // Reset the per-dispatch flags from any previous dispatch (an event may
        // be dispatched again after it completes), then mark it running. The
        // canceled (`defaultPrevented`) flag persists across dispatches, as in
        // the spec.
        let flags = (self.dom_event_flags(event_cell)?
            & !(PHASE_MASK | FLAG_STOP | FLAG_STOP_IMMEDIATE))
            | FLAG_DISPATCHING;
        self.dom_event_set_flags(event_cell, flags)?;
        self.dom_event_set_target_key(event_cell, 0, path.first().map(String::as_str))?;
        self.dom_event_set_target_key(event_cell, 1, None)?;

        // Capture phase: root -> target's parent. `invoke` checks the stop
        // flag on entry, so stopPropagation during capture also skips the
        // target passes, exactly as the spec's inner invoke does.
        for key in path.iter().skip(1).rev() {
            self.dom_invoke_path_item(
                event_cell,
                event,
                key,
                ListenerPhase::Capturing,
                1,
                &type_name,
            )?;
        }
        // Target: capture listeners, then bubble listeners, both AT_TARGET.
        if let Some(key) = path.first() {
            self.dom_invoke_path_item(
                event_cell,
                event,
                key,
                ListenerPhase::Capturing,
                PHASE_AT_TARGET,
                &type_name,
            )?;
            self.dom_invoke_path_item(
                event_cell,
                event,
                key,
                ListenerPhase::Bubbling,
                PHASE_AT_TARGET,
                &type_name,
            )?;
        }
        // Bubble phase only when the event bubbles; the target already ran.
        if self.dom_event_flag(event_cell, FLAG_BUBBLES)? {
            for key in path.iter().skip(1) {
                self.dom_invoke_path_item(
                    event_cell,
                    event,
                    key,
                    ListenerPhase::Bubbling,
                    3,
                    &type_name,
                )?;
            }
        }

        let mut final_flags = self.dom_event_flags(event_cell)?;
        final_flags &= !FLAG_DISPATCHING;
        final_flags &= !PHASE_MASK;
        final_flags &= !FLAG_STOP_IMMEDIATE;
        final_flags &= !FLAG_STOP;
        final_flags |= FLAG_DISPATCHED;
        self.dom_event_set_flags(event_cell, final_flags)?;
        self.dom_event_set_target_key(event_cell, 1, None)?;
        Ok(Val::bool(
            !self.dom_event_flag(event_cell, FLAG_DEFAULT_PREVENTED)?,
        ))
    }

    /// Invokes one path step's listeners for `mode` and `phase`.
    fn dom_invoke_path_item(
        &mut self,
        event_cell: Gc<'gc, JsCell>,
        event: Val<'gc>,
        key: &str,
        mode: ListenerPhase,
        phase: u32,
        type_name: &str,
    ) -> Result<(), Fail<'gc>> {
        // Spec: WHATWG DOM §2.9, inner invoke step 1.
        if self.dom_event_flag(event_cell, FLAG_STOP)? {
            return Ok(());
        }
        let current = self
            .dom_event_target_value(key)?
            .ok_or_else(|| host("DOM event path holds an empty key"))?;
        self.dom_event_set_target_key(event_cell, 1, Some(key))?;
        self.dom_event_set_phase(event_cell, phase)?;
        let records = self.dom_listener_snapshot(key, type_name)?;
        for record in records {
            // `stopPropagation` does not stop the remaining listeners on the
            // same node; only `stopImmediatePropagation` does.
            if self.dom_event_flag(event_cell, FLAG_STOP_IMMEDIATE)? {
                break;
            }
            if record.cell.is_none() {
                continue;
            }
            let flags = self.dom_record_flags(record)?;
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
                self.set_str(
                    record,
                    "3",
                    Val::number(f64::from(flags | LISTENER_REMOVED)),
                    true,
                )?;
            }
            let callback = self.get_str(record, "2")?;
            let called = if self.is_callable(callback)? {
                self.call_value(callback, current, &[event], CallMode::Call)
            } else {
                let method = self.get_str(callback, "handleEvent")?;
                if self.is_callable(method)? {
                    self.call_value(method, callback, &[event], CallMode::Call)
                } else {
                    Ok(Val::undef())
                }
            };
            match called {
                Ok(_) => {}
                Err(Fail::Throw(value)) => self.dom_record_listener_error(value)?,
                Err(fail) => return Err(fail),
            }
        }
        self.dom_event_set_target_key(event_cell, 1, None)?;
        Ok(())
    }

    /// Records a listener exception as data and lets dispatch continue.
    ///
    /// The realm has no global `error` handler in this tier, so the most
    /// recent value is retained at `web.dom.lastError[0]`. This is the same
    /// choice `ae_dom::DispatchOutcome` makes for listener effects: an
    /// invocation is recorded, not rethrown into the dispatcher.
    fn dom_record_listener_error(&mut self, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        let root = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_LAST_ERROR_ROOT)
            .map_err(fail_gc)?;
        self.set_str(Val::from_cell(root), "0", value, true)
    }

    fn dom_listener_registry(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_LISTENERS_ROOT)
            .map_err(fail_gc)?;
        Ok(Val::from_cell(root))
    }

    fn dom_listener_count(&mut self, registry: Val<'gc>) -> Result<usize, Fail<'gc>> {
        let raw = self.get_str(registry, "length")?;
        let length = self.to_number(raw)?;
        Ok(usize::try_from(value::to_uint32(length)).unwrap_or(0))
    }

    /// `[key, type, callback, flags]` records for one target key and type.
    fn dom_listener_snapshot(
        &mut self,
        key: &str,
        type_name: &str,
    ) -> Result<Vec<Val<'gc>>, Fail<'gc>> {
        let registry = self.dom_listener_registry()?;
        let length = self.dom_listener_count(registry)?;
        let mut records = Vec::new();
        for index in 0..length {
            let record = self.get_str(registry, &index.to_string())?;
            if record.cell.is_none() {
                continue;
            }
            if self.dom_record_string(record, 0)? != key
                || self.dom_record_string(record, 1)? != type_name
            {
                continue;
            }
            records.push(record);
        }
        Ok(records)
    }

    fn dom_record_string(&mut self, record: Val<'gc>, index: usize) -> Result<String, Fail<'gc>> {
        let value = self.get_str(record, &index.to_string())?;
        Ok(self.primitive_string(value)?.unwrap_or_default())
    }

    fn dom_record_flags(&mut self, record: Val<'gc>) -> Result<u32, Fail<'gc>> {
        let value = self.get_str(record, "3")?;
        let number = self.to_number(value)?;
        Ok(value::to_uint32(number))
    }

    /// Callback-interface conversion: a callable, or an object with a callable
    /// `handleEvent`. A nullish callback makes `addEventListener` a no-op.
    fn dom_listener_callback(&mut self, callback: Val<'gc>) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if self.is_nullish(callback) {
            return Ok(None);
        }
        if self.is_object(callback)? {
            if self.is_callable(callback)? {
                return Ok(Some(callback));
            }
            let method = self.get_str(callback, "handleEvent")?;
            if self.is_callable(method)? {
                return Ok(Some(callback));
            }
        }
        Err(self.type_error("parameter 2 is not of type 'EventListener'"))
    }

    /// `(capture, once)` from a boolean or `AddEventListenerOptions` dictionary.
    fn dom_listener_options(&mut self, options: Val<'gc>) -> Result<(bool, bool), Fail<'gc>> {
        if self.is_nullish(options) {
            return Ok((false, false));
        }
        if let Some(capture) = self.as_bool(options) {
            return Ok((capture, false));
        }
        if self.is_object(options)? {
            let capture = self.get_str(options, "capture")?;
            let capture = self.to_boolean(capture)?;
            let once = self.get_str(options, "once")?;
            let once = self.to_boolean(once)?;
            return Ok((capture, once));
        }
        Ok((self.to_boolean(options)?, false))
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
