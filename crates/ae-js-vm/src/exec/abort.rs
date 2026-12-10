//! `AbortController` and `AbortSignal` inside the interpreter.
//!
//! Spec: WHATWG DOM §3.2 (`AbortController`) and §3.3 (`AbortSignal`), with
//! `AbortSignal.abort` (§3.3.4), `AbortSignal.any` (§3.3.5), and the
//! `EventTarget` listener surface of §2.7. `abort()` synchronously dispatches a
//! trusted `abort` event at the signal and then aborts every dependent signal
//! created by `AbortSignal.any`, in that order.
//!
//! Nothing here is host-backed, so the whole API lives on the GC heap:
//!
//! * A signal is an ordinary cell branded through `primitive_id`. Script cannot
//!   write that field, so `Object.create(AbortSignal.prototype)` fails the
//!   receiver brand check the same way an object without the internal slots does.
//! * `iter_done` is the aborted flag, `promise_result` the reason, `home` the
//!   `Event` prototype the abort event is minted from, `target` the listener
//!   record array, and `parent` the dependent signals of `AbortSignal.any`.
//! * A controller is an ordinary cell whose `target` edge is its single signal,
//!   so `signal` is `[SameObject]` without a lookup.
//!
//! Listener storage mirrors [`super::dom_event`]: one hidden array of
//! `[type, callback, flags]` arrays, appended in registration order and never
//! compacted, so a record removed during dispatch keeps its place and a record
//! added during dispatch does not join the running dispatch. A signal has no
//! ancestor path, so every listener is an at-target listener: capture listeners
//! run first, then the bubble ones, both with `eventPhase` `AT_TARGET`.
//!
//! The abort event is a real `Event` cell minted from the realm `Event`
//! prototype, so `event instanceof Event` holds and every `Event` member keeps
//! working. Its `target`, `currentTarget`, and `eventPhase` are own data
//! properties instead of the host-handle slots the shared accessors read: a
//! signal is not a DOM node, so the handle channel cannot carry it. `target`
//! stays on the event after dispatch (the signals it names has no ancestor
//! path to leave), `currentTarget` returns to `null`, and `composedPath()` keeps
//! reporting the empty path because it reads only the handle channel.
//!
//! These interfaces are installed with the document's platform objects, because
//! `AbortSignal` is an `EventTarget` whose event is a DOM `Event`; a realm
//! without a DOM host exposes no `AbortController` either.
//!
//! `AbortSignal.timeout()` is not installed: it is defined by a timer that fires
//! from the event loop, and this tier has no timer queue yet (the timers lane
//! owns it). `abort`, `any`, the reason/abort-state members, and the listener
//! surface are complete, and `timeout` is reported as a residual rather than
//! stubbed.

use ae_gc::cage::CompressedPtr;
use ae_gc::{Gc, GcField};

use super::exec_run::{fail_gc, write_slot};
use super::{CallMode, Fail, Interp, PKey, Val, host};
use crate::cell::{JsCell, KIND_DOM_EVENT, KIND_ORDINARY};
use crate::native::{DOM_LAST_ERROR_ROOT, apply_new_target};
use crate::value;

/// `AbortSignal` brand stored in [`JsCell::primitive_id`].
const ABORT_SIGNAL_BRAND: u32 = 0x00ab_5101;
/// `AbortController` brand stored in [`JsCell::primitive_id`].
const ABORT_CONTROLLER_BRAND: u32 = 0x00ab_5102;

/// Listener record flag: the callback runs in the capture pass.
const LISTENER_CAPTURE: u32 = 1 << 0;
/// Listener record flag: remove the record before invoking the callback.
const LISTENER_ONCE: u32 = 1 << 1;
/// Listener record flag: removed by `removeEventListener` or `once`.
const LISTENER_REMOVED: u32 = 1 << 2;
/// Listener record flag: the record is the `onabort` event handler attribute.
const LISTENER_HANDLER: u32 = 1 << 3;

/// `Event.isTrusted` bit, as packed by [`super::dom_event`]. The constant is
/// duplicated because that module keeps its flag layout private; the value is
/// part of the shared event cell contract.
const EVENT_FLAG_TRUSTED: u32 = 1 << 5;
/// `Event` dispatch flag, packed by [`super::dom_event`] the same way.
const EVENT_FLAG_DISPATCHING: u32 = 1 << 6;
/// `Event` `stopPropagation` flag, packed the same way.
const EVENT_FLAG_STOP: u32 = 1 << 3;
/// `Event` `stopImmediatePropagation` flag, packed the same way. A signal has no
/// ancestor path, so this is the only stop flag that affects its listeners:
/// `stopPropagation` never suppresses a remaining at-target listener.
const EVENT_FLAG_STOP_IMMEDIATE: u32 = 1 << 4;

/// `Event.AT_TARGET` (WHATWG DOM §2.9 `Event.eventPhase`).
const EVENT_PHASE_AT_TARGET: f64 = 2.0;

impl<'gc> Interp<'gc> {
    /// The brand stored in `primitive_id`.
    fn abort_marker(&mut self, cell: Gc<'gc, JsCell>) -> Result<u32, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.primitive_id)
    }

    /// `true` when `cell` is an `AbortSignal` object.
    fn abort_is_signal(&mut self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.kind(cell)? == KIND_ORDINARY && self.abort_marker(cell)? == ABORT_SIGNAL_BRAND)
    }

    /// `true` when `value` is a branded `AbortSignal`.
    ///
    /// Used by `AddEventListenerOptions.signal`, which must reject every other
    /// value (including `null`) with a `TypeError`.
    pub(crate) fn abort_value_is_signal(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Ok(false);
        };
        self.abort_is_signal(cell)
    }

    /// `true` when `value` is an `AbortSignal` whose aborted flag is set.
    pub(crate) fn abort_value_aborted(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Ok(false);
        };
        if !self.abort_is_signal(cell)? {
            return Ok(false);
        }
        self.abort_state(cell)
    }

    /// The receiver as an `AbortSignal`, with the Web IDL brand check.
    fn abort_signal_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if !self.abort_is_signal(cell)? {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    /// The receiver as an `AbortController`, with the Web IDL brand check.
    fn abort_controller_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_ORDINARY || self.abort_marker(cell)? != ABORT_CONTROLLER_BRAND {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn abort_read_edge(
        &mut self,
        owner: Gc<'gc, JsCell>,
        selector: impl for<'a> Fn(&'a JsCell) -> &'a GcField<JsCell>,
    ) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        self.scope.read_field(owner, selector).map_err(fail_gc)
    }

    fn abort_write_edge(
        &mut self,
        owner: Gc<'gc, JsCell>,
        edge: Option<Gc<'gc, JsCell>>,
        selector: impl for<'a> Fn(&'a mut JsCell) -> &'a mut GcField<JsCell>,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(owner, |cell, token| {
                *selector(cell) = token.field_option(edge);
            })
            .map_err(fail_gc)
    }

    /// One internal slot read back as a value.
    fn abort_read_slot(
        &mut self,
        owner: Gc<'gc, JsCell>,
        selector: impl for<'a> Fn(&'a JsCell) -> &'a crate::cell::Slot,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (imm, raw) = {
            let object = self.scope.get(owner).map_err(fail_gc)?;
            let slot = selector(object);
            (slot.imm, slot.edge.raw().raw())
        };
        if raw == 0 {
            return Ok(Val::bits(imm));
        }
        let cell = self
            .scope
            .handle_from_live::<JsCell>(CompressedPtr::from_raw(raw))
            .map_err(fail_gc)?;
        Ok(Val::from_cell(cell))
    }

    fn abort_write_slot(
        &mut self,
        owner: Gc<'gc, JsCell>,
        value: Val<'gc>,
        selector: impl for<'a> Fn(&'a mut JsCell) -> &'a mut crate::cell::Slot + Copy,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(owner, |cell, token| {
                write_slot(token, selector(cell), value)
            })
            .map_err(fail_gc)
    }

    /// The prototype stored on an interface object's hidden `target` edge.
    fn abort_interface_proto(
        &mut self,
        callee: Val<'gc>,
        name: &str,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = callee.cell else {
            return Err(host(format!("{name} interface object is missing")));
        };
        match self.abort_read_edge(cell, |cell| &cell.target)? {
            Some(proto) => Ok(proto),
            None => Err(host(format!("{name} interface object lost its prototype"))),
        }
    }

    /// The `Event` prototype a signal mints its abort event from.
    fn abort_event_proto(
        &mut self,
        signal_proto: Gc<'gc, JsCell>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        match self.abort_read_edge(signal_proto, |cell| &cell.home)? {
            Some(event_proto) => Ok(event_proto),
            None => Err(host("AbortSignal.prototype lost its Event prototype")),
        }
    }

    fn abort_new_signal(
        &mut self,
        proto: Gc<'gc, JsCell>,
        event_proto: Gc<'gc, JsCell>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.proto = token.field(proto);
            cell.primitive_id = ABORT_SIGNAL_BRAND;
            cell.home = token.field(event_proto);
            cell
        })
    }

    fn abort_array_length(&mut self, array: Val<'gc>) -> Result<usize, Fail<'gc>> {
        let length = self.get_str(array, "length")?;
        let number = self.to_number(length)?;
        Ok(usize::try_from(value::to_uint32(number)).unwrap_or(0))
    }

    /// `AbortController.prototype.signal`.
    pub(crate) fn abort_controller_signal(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let controller = self.abort_controller_cell(this)?;
        match self.abort_read_edge(controller, |cell| &cell.target)? {
            Some(signal) => Ok(Val::from_cell(signal)),
            None => Err(host("AbortController lost its signal")),
        }
    }

    /// `new AbortController()`.
    ///
    /// Spec: WHATWG DOM §3.2.1. The constructor creates the controller and its
    /// signal; `new.target` supplies the controller prototype exactly as
    /// `GetPrototypeFromConstructor` requires.
    pub(crate) fn abort_controller_constructor(
        &mut self,
        callee: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor AbortController requires 'new'"));
        }
        let controller_proto = self.abort_interface_proto(callee, "AbortController")?;
        let Some(signal_proto) = self.abort_read_edge(controller_proto, |cell| &cell.target)?
        else {
            return Err(host(
                "AbortController.prototype lost its AbortSignal prototype",
            ));
        };
        let event_proto = self.abort_event_proto(signal_proto)?;
        let signal = self.abort_new_signal(signal_proto, event_proto)?;
        let controller = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.proto = token.field(controller_proto);
            cell.primitive_id = ABORT_CONTROLLER_BRAND;
            cell.target = token.field(signal);
            cell
        })?;
        apply_new_target(self, Val::from_cell(controller), new_target)
    }

    /// `AbortController.prototype.abort(reason)`.
    ///
    /// Spec: WHATWG DOM §3.2.4. The method defers to the signal abort steps, so
    /// a second call is a no-op that keeps the first reason.
    pub(crate) fn abort_controller_abort(
        &mut self,
        this: Val<'gc>,
        reason: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let controller = self.abort_controller_cell(this)?;
        let Some(signal) = self.abort_read_edge(controller, |cell| &cell.target)? else {
            return Err(host("AbortController lost its signal"));
        };
        let reason = if arg_count == 0 || self.is_undefined(reason) {
            None
        } else {
            Some(reason)
        };
        self.abort_signal_abort(signal, reason)?;
        Ok(Val::undef())
    }

    /// `AbortSignal.aborted`.
    pub(crate) fn abort_signal_aborted(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let signal = self.abort_signal_cell(this)?;
        Ok(Val::bool(self.abort_state(signal)?))
    }

    /// `AbortSignal.reason`.
    pub(crate) fn abort_signal_reason(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let signal = self.abort_signal_cell(this)?;
        if !self.abort_state(signal)? {
            return Ok(Val::undef());
        }
        self.abort_read_slot(signal, |cell| &cell.promise_result)
    }

    /// `AbortSignal.throwIfAborted()`.
    ///
    /// Spec: WHATWG DOM §3.3.5. The reason is thrown as-is, so any value —
    /// including a primitive — can be the completion.
    pub(crate) fn abort_signal_throw_if_aborted(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let signal = self.abort_signal_cell(this)?;
        if !self.abort_state(signal)? {
            return Ok(Val::undef());
        }
        Err(Fail::Throw(
            self.abort_read_slot(signal, |cell| &cell.promise_result)?,
        ))
    }

    /// `AbortSignal.prototype.onabort` getter.
    pub(crate) fn abort_signal_onabort(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let signal = self.abort_signal_cell(this)?;
        let stored = self.abort_read_slot(signal, |cell| &cell.capability_resolve)?;
        if self.is_undefined(stored) {
            return Ok(Val::null());
        }
        Ok(stored)
    }

    /// `AbortSignal.prototype.onabort` setter.
    ///
    /// Spec: WHATWG DOM §2.7, event handler IDL attribute. A callable value
    /// replaces the registered handler listener in place; anything else clears
    /// it, which is the Web IDL "set to null" step for a non-callable value.
    pub(crate) fn abort_signal_set_onabort(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let signal = self.abort_signal_cell(this)?;
        let registry = self.abort_ensure_registry(signal)?;
        self.abort_remove_handler_record(registry)?;
        // Web IDL event handler attributes never throw on assignment: a value
        // that is not a callable (or an object with `handleEvent`) clears the
        // attribute instead.
        let callable = self.abort_handler_value(value)?;
        let stored = if callable { value } else { Val::null() };
        if callable {
            let record = self.new_array()?;
            let type_value = self.new_string("abort")?;
            self.set_str(record, "0", type_value, true)?;
            self.set_str(record, "1", value, true)?;
            self.set_str(record, "2", Val::number(f64::from(LISTENER_HANDLER)), true)?;
            self.array_push_val(registry, record)?;
        }
        self.abort_write_slot(signal, stored, |cell| &mut cell.capability_resolve)?;
        Ok(Val::undef())
    }

    /// `AbortSignal.abort(reason)`.
    ///
    /// Spec: WHATWG DOM §3.3.4. The signal is created and aborted before the
    /// call returns, so no listener can observe the abort event.
    pub(crate) fn abort_signal_abort_static(
        &mut self,
        callee: Val<'gc>,
        reason: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let signal_proto = self.abort_interface_proto(callee, "AbortSignal")?;
        let event_proto = self.abort_event_proto(signal_proto)?;
        let signal = self.abort_new_signal(signal_proto, event_proto)?;
        let reason = if arg_count == 0 || self.is_undefined(reason) {
            None
        } else {
            Some(reason)
        };
        self.abort_signal_abort(signal, reason)?;
        Ok(Val::from_cell(signal))
    }

    /// `AbortSignal.any(signals)`.
    ///
    /// Spec: WHATWG DOM §3.3.5. The result aborts with the reason of the first
    /// source that aborts; a source that is already aborted short-circuits the
    /// loop, and an empty iterable yields a signal that never aborts.
    pub(crate) fn abort_signal_any(
        &mut self,
        callee: Val<'gc>,
        signals: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let signal_proto = self.abort_interface_proto(callee, "AbortSignal")?;
        let event_proto = self.abort_event_proto(signal_proto)?;
        let result = self.abort_new_signal(signal_proto, event_proto)?;
        let iterator = self.get_iterator(signals)?;
        let next = self.get_str(iterator, "next")?;
        loop {
            let step = self.call_value(next, iterator, &[], CallMode::Call)?;
            let (done, element) = self.iterator_result_pair(step)?;
            if done {
                break;
            }
            let Some(cell) = element.cell else {
                return Err(self.type_error("The provided value is not of type 'AbortSignal'"));
            };
            if !self.abort_is_signal(cell)? {
                return Err(self.type_error("The provided value is not of type 'AbortSignal'"));
            }
            if self.abort_state(cell)? {
                let reason = self.abort_read_slot(cell, |cell| &cell.promise_result)?;
                self.abort_signal_abort(result, Some(reason))?;
                return Ok(Val::from_cell(result));
            }
            let dependents = self.abort_ensure_dependents(cell)?;
            self.array_push_val(dependents, Val::from_cell(result))?;
        }
        Ok(Val::from_cell(result))
    }

    /// `AbortSignal.prototype.addEventListener(type, callback, options)`.
    ///
    /// Spec: WHATWG DOM §2.7. The duplicate rule compares type, callback, and
    /// capture; a removed record does not block re-adding the listener.
    pub(crate) fn abort_add_listener(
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
        let signal = self.abort_signal_cell(this)?;
        let type_name = self.to_string(type_arg)?;
        let Some(callback) = self.abort_listener_callback(callback)? else {
            return Ok(Val::undef());
        };
        let (capture, once) = self.abort_listener_options(options)?;
        let registry = self.abort_ensure_registry(signal)?;
        let length = self.abort_array_length(registry)?;
        for index in 0..length {
            let record = self.get_str(registry, &index.to_string())?;
            if record.cell.is_none() {
                continue;
            }
            let flags = self.abort_record_flags(record)?;
            if flags & LISTENER_REMOVED != 0 {
                continue;
            }
            if self.abort_record_string(record, 0)? != type_name
                || (flags & LISTENER_CAPTURE != 0) != capture
            {
                continue;
            }
            let registered = self.get_str(record, "1")?;
            if self.same_value(registered, callback)? {
                return Ok(Val::undef());
            }
        }
        let mut flags = 0;
        if capture {
            flags |= LISTENER_CAPTURE;
        }
        if once {
            flags |= LISTENER_ONCE;
        }
        let record = self.new_array()?;
        let type_value = self.new_string(&type_name)?;
        self.set_str(record, "0", type_value, true)?;
        self.set_str(record, "1", callback, true)?;
        self.set_str(record, "2", Val::number(f64::from(flags)), true)?;
        self.array_push_val(registry, record)?;
        Ok(Val::undef())
    }

    /// `AbortSignal.prototype.removeEventListener(type, callback, options)`.
    pub(crate) fn abort_remove_listener(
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
        let signal = self.abort_signal_cell(this)?;
        let type_name = self.to_string(type_arg)?;
        let Some(callback) = self.abort_listener_callback(callback)? else {
            return Ok(Val::undef());
        };
        let (capture, _) = self.abort_listener_options(options)?;
        let Some(registry) = self.abort_read_edge(signal, |cell| &cell.target)? else {
            return Ok(Val::undef());
        };
        let length = self.abort_array_length(Val::from_cell(registry))?;
        for index in 0..length {
            let record = self.get_str(Val::from_cell(registry), &index.to_string())?;
            if record.cell.is_none() {
                continue;
            }
            let flags = self.abort_record_flags(record)?;
            if self.abort_record_string(record, 0)? != type_name
                || (flags & LISTENER_CAPTURE != 0) != capture
            {
                continue;
            }
            let registered = self.get_str(record, "1")?;
            if !self.same_value(registered, callback)? {
                continue;
            }
            self.abort_set_record_flags(record, flags | LISTENER_REMOVED)?;
            break;
        }
        Ok(Val::undef())
    }

    /// `AbortSignal.prototype.dispatchEvent(event)`, returning
    /// `!event.defaultPrevented`.
    pub(crate) fn abort_dispatch_event(
        &mut self,
        this: Val<'gc>,
        event: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let signal = self.abort_signal_cell(this)?;
        let Some(cell) = event.cell else {
            return Err(self.type_error("parameter 1 is not of type 'Event'"));
        };
        if self.kind(cell)? != KIND_DOM_EVENT {
            return Err(self.type_error("parameter 1 is not of type 'Event'"));
        }
        if self.abort_event_flags(cell)? & EVENT_FLAG_DISPATCHING != 0 {
            return Err(
                self.dom_exception("InvalidStateError", "The event is already being dispatched")
            );
        }
        let dispatched = self.abort_dispatch(signal, Some(event))?;
        Ok(Val::bool(dispatched))
    }

    fn abort_event_flags(&mut self, event: Gc<'gc, JsCell>) -> Result<u32, Fail<'gc>> {
        Ok(self.scope.get(event).map_err(fail_gc)?.primitive_id)
    }

    /// Sets or clears the dispatch flag. Entering a dispatch also clears the two
    /// stop flags, because a completed dispatch leaves no stop request behind
    /// for a later one (WHATWG DOM §2.9, dispatch step 1).
    fn abort_set_event_dispatching(
        &mut self,
        event: Gc<'gc, JsCell>,
        dispatching: bool,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(event, |cell, _| {
                if dispatching {
                    cell.primitive_id |= EVENT_FLAG_DISPATCHING;
                    cell.primitive_id &= !(EVENT_FLAG_STOP | EVENT_FLAG_STOP_IMMEDIATE);
                } else {
                    cell.primitive_id &= !EVENT_FLAG_DISPATCHING;
                }
            })
            .map_err(fail_gc)
    }

    fn abort_state(&mut self, signal: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(signal).map_err(fail_gc)?.iter_done)
    }

    /// The DOMException an `abort()` without an explicit reason installs.
    fn abort_error_reason(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        match self.dom_exception("AbortError", "signal is aborted without reason") {
            Fail::Throw(value) => Ok(value),
            fail => Err(fail),
        }
    }

    /// Abort steps (WHATWG DOM §3.3.2): set the flag and reason, dispatch the
    /// trusted `abort` event, then propagate to the dependent signals.
    fn abort_signal_abort(
        &mut self,
        signal: Gc<'gc, JsCell>,
        reason: Option<Val<'gc>>,
    ) -> Result<(), Fail<'gc>> {
        if self.abort_state(signal)? {
            return Ok(());
        }
        let reason = match reason {
            Some(value) => value,
            None => self.abort_error_reason()?,
        };
        self.scope
            .mutate_cell(signal, |cell, _| cell.iter_done = true)
            .map_err(fail_gc)?;
        self.abort_write_slot(signal, reason, |cell| &mut cell.promise_result)?;
        self.abort_dispatch(signal, None)?;
        // Spec: WHATWG DOM §3.3.2 abort steps: every listener added with this
        // signal as `AddEventListenerOptions.signal` is removed once the abort
        // event has fired.
        self.dom_remove_listeners_for_signal(Val::from_cell(signal))?;
        if let Some(dependents) = self.abort_read_edge(signal, |cell| &cell.parent)? {
            let length = self.abort_array_length(Val::from_cell(dependents))?;
            for index in 0..length {
                let dependent = self.get_str(Val::from_cell(dependents), &index.to_string())?;
                let Some(cell) = dependent.cell else {
                    continue;
                };
                if self.abort_is_signal(cell)? {
                    self.abort_signal_abort(cell, Some(reason))?;
                }
            }
        }
        Ok(())
    }

    /// Dispatches `event` at `signal`. A missing event mints the trusted `abort`
    /// event. Returns `!defaultPrevented`.
    fn abort_dispatch(
        &mut self,
        signal: Gc<'gc, JsCell>,
        event: Option<Val<'gc>>,
    ) -> Result<bool, Fail<'gc>> {
        let event = match event {
            Some(value) => value,
            None => self.abort_event(signal)?,
        };
        let Some(event_cell) = event.cell else {
            return Err(host("abort dispatch lost its event"));
        };
        let type_name = self.scope.get(event_cell).map_err(fail_gc)?.text.clone();
        let signal_value = Val::from_cell(signal);
        // The event cell's own target slots are host handles, and a signal is
        // not a host node, so target/currentTarget/eventPhase are own data
        // properties on this one event. They shadow the prototype accessors and
        // are cleared the way `Event.dispatch` clears the dispatch state.
        self.abort_def_own(event_cell, "target", signal_value)?;
        self.abort_def_own(event_cell, "currentTarget", signal_value)?;
        self.abort_def_own(event_cell, "eventPhase", Val::number(EVENT_PHASE_AT_TARGET))?;
        self.abort_set_event_dispatching(event_cell, true)?;
        if let Some(registry) = self.abort_read_edge(signal, |cell| &cell.target)? {
            let length = self.abort_array_length(Val::from_cell(registry))?;
            for capture in [true, false] {
                for index in 0..length {
                    if self.abort_stop_immediate(event_cell)? {
                        break;
                    }
                    let record = self.get_str(Val::from_cell(registry), &index.to_string())?;
                    if record.cell.is_none() {
                        continue;
                    }
                    let flags = self.abort_record_flags(record)?;
                    if flags & LISTENER_REMOVED != 0
                        || (flags & LISTENER_CAPTURE != 0) != capture
                        || self.abort_record_string(record, 0)? != type_name
                    {
                        continue;
                    }
                    if flags & LISTENER_ONCE != 0 {
                        self.abort_set_record_flags(record, flags | LISTENER_REMOVED)?;
                    }
                    let callback = self.get_str(record, "1")?;
                    let called = if self.is_callable(callback)? {
                        self.call_value(callback, signal_value, &[event], CallMode::Call)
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
                        Err(Fail::Throw(value)) => self.abort_record_error(value)?,
                        Err(fail) => return Err(fail),
                    }
                }
            }
        }
        self.abort_set_event_dispatching(event_cell, false)?;
        self.abort_def_own(event_cell, "currentTarget", Val::null())?;
        self.abort_def_own(event_cell, "eventPhase", Val::number(0.0))?;
        let prevented = self.get_str(event, "defaultPrevented")?;
        let prevented = self.to_boolean(prevented)?;
        Ok(!prevented)
    }

    /// The trusted `abort` event for `signal`.
    fn abort_event(&mut self, signal: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(event_proto) = self.abort_read_edge(signal, |cell| &cell.home)? else {
            return Err(host("AbortSignal lost its Event prototype"));
        };
        let event = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_EVENT);
            cell.proto = token.field(event_proto);
            "abort".clone_into(&mut cell.text);
            cell.primitive_id = EVENT_FLAG_TRUSTED;
            cell
        })?;
        Ok(Val::from_cell(event))
    }

    fn abort_def_own(
        &mut self,
        event: Gc<'gc, JsCell>,
        key: &str,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.def_val(event, &PKey::Str(key.to_owned()), value, false, false, true)
    }

    /// `stopImmediatePropagation` at the target. `stopPropagation` alone does
    /// not stop the remaining listeners on the target node, and a signal has no
    /// other node to reach.
    fn abort_stop_immediate(&mut self, event: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.abort_event_flags(event)? & EVENT_FLAG_STOP_IMMEDIATE != 0)
    }

    /// The signal's listener record array, created on first use.
    fn abort_ensure_registry(&mut self, signal: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        if let Some(registry) = self.abort_read_edge(signal, |cell| &cell.target)? {
            return Ok(Val::from_cell(registry));
        }
        let registry = self.new_array()?;
        let Some(cell) = registry.cell else {
            return Err(host("abort listener registry is not an object"));
        };
        self.abort_write_edge(signal, Some(cell), |cell| &mut cell.target)?;
        Ok(registry)
    }

    /// The dependent signal array of an `AbortSignal.any` source.
    fn abort_ensure_dependents(&mut self, signal: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        if let Some(dependents) = self.abort_read_edge(signal, |cell| &cell.parent)? {
            return Ok(Val::from_cell(dependents));
        }
        let dependents = self.new_array()?;
        let Some(cell) = dependents.cell else {
            return Err(host("abort dependent list is not an object"));
        };
        self.abort_write_edge(signal, Some(cell), |cell| &mut cell.parent)?;
        Ok(dependents)
    }

    /// Drops the previous `onabort` record so a replacement keeps its slot order
    /// from the new assignment and a cleared attribute stops invoking.
    fn abort_remove_handler_record(&mut self, registry: Val<'gc>) -> Result<(), Fail<'gc>> {
        let length = match registry.cell {
            Some(cell) => self.abort_array_length(Val::from_cell(cell))?,
            None => return Ok(()),
        };
        for index in 0..length {
            let record = self.get_str(registry, &index.to_string())?;
            if record.cell.is_none() {
                continue;
            }
            let flags = self.abort_record_flags(record)?;
            if flags & LISTENER_HANDLER != 0 && flags & LISTENER_REMOVED == 0 {
                self.abort_set_record_flags(record, flags | LISTENER_REMOVED)?;
                break;
            }
        }
        Ok(())
    }

    fn abort_record_string(&mut self, record: Val<'gc>, index: usize) -> Result<String, Fail<'gc>> {
        let value = self.get_str(record, &index.to_string())?;
        Ok(self.primitive_string(value)?.unwrap_or_default())
    }

    fn abort_record_flags(&mut self, record: Val<'gc>) -> Result<u32, Fail<'gc>> {
        let value = self.get_str(record, "2")?;
        let number = self.to_number(value)?;
        Ok(value::to_uint32(number))
    }

    fn abort_set_record_flags(&mut self, record: Val<'gc>, flags: u32) -> Result<(), Fail<'gc>> {
        self.set_str(record, "2", Val::number(f64::from(flags)), true)
    }

    /// Records a listener exception as data and lets the abort continue. The
    /// realm has no global error handler in this tier; the most recent value is
    /// retained at `web.dom.lastError[0]`, matching [`super::dom_event`].
    fn abort_record_error(&mut self, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        let root = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_LAST_ERROR_ROOT)
            .map_err(fail_gc)?;
        self.set_str(Val::from_cell(root), "0", value, true)
    }

    /// Callback-interface conversion: a callable, or an object with a callable
    /// `handleEvent`. A nullish callback makes `addEventListener` a no-op.
    fn abort_listener_callback(
        &mut self,
        callback: Val<'gc>,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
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

    /// Non-throwing event handler attribute conversion: `true` when the value
    /// can serve as a handler, `false` when the attribute must clear instead.
    fn abort_handler_value(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        if self.is_nullish(value) || !self.is_object(value)? {
            return Ok(false);
        }
        if self.is_callable(value)? {
            return Ok(true);
        }
        let method = self.get_str(value, "handleEvent")?;
        self.is_callable(method)
    }
    /// `(capture, once)` from a boolean or `AddEventListenerOptions` dictionary.
    fn abort_listener_options(&mut self, options: Val<'gc>) -> Result<(bool, bool), Fail<'gc>> {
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
}
