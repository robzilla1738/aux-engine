//! `AbortController` and `AbortSignal` inside the interpreter.
//!
//! Spec: WHATWG DOM §3.2 (`AbortController`) and §3.3 (`AbortSignal`), with
//! `AbortSignal.abort` (§3.3.4), `AbortSignal.timeout` (§3.3.5),
//! `AbortSignal.any` (§3.3.6), and the `EventTarget` listener surface of §2.7.
//! `abort()` marks the signal aborted, marks every direct dependent signal
//! aborted with the same reason, then runs the abort steps (the trusted `abort`
//! event) for the source and for each dependent in creation order — the exact
//! order of "signal abort" in §3.3.2.
//!
//! Nothing here is host-backed, so the whole API lives on the GC heap:
//!
//! * A signal is an ordinary cell branded through `primitive_id`. Script cannot
//!   write that field, so `Object.create(AbortSignal.prototype)` fails the
//!   receiver brand check the same way an object without the internal slots does.
//! * `iter_done` is the aborted flag, `promise_result` the reason, `home` the
//!   `Event` prototype the abort event is minted from, `target` the listener
//!   record array, `parent` the direct dependent signals, `env` the source
//!   signals of a dependent signal, `captured_this` the abort algorithm list,
//!   and `iter_index` the `dependent` flag.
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
//! `AbortSignal.timeout` schedules its abort through the realm timer queue
//! (`TimerOutcome`, HTML §8.6), so the host's virtual clock controls when it
//! fires. The timer callback is a native function whose hidden `target` edge
//! keeps the signal alive while the timer is pending.
//!
//! These interfaces are installed with the document's platform objects, because
//! `AbortSignal` is an `EventTarget` whose event is a DOM `Event`; a realm
//! without a DOM host exposes no `AbortController` either.

use ae_gc::cage::CompressedPtr;
use ae_gc::{Gc, GcField};

use super::exec_run::{fail_gc, write_slot};
use super::{CallMode, Fail, Interp, PKey, Val, host};
use crate::cell::{JsCell, KIND_DOM_EVENT, KIND_FUNCTION, KIND_ORDINARY};
use crate::native::{
    DOM_LAST_ERROR_ROOT, N_ABORT_SIGNAL_OPTION_FIRED, N_ABORT_TIMEOUT_FIRE, apply_new_target,
};
use crate::value;

/// `AbortSignal` brand stored in [`JsCell::primitive_id`].
const ABORT_SIGNAL_BRAND: u32 = 0x00ab_5101;
/// `AbortController` brand stored in [`JsCell::primitive_id`].
const ABORT_CONTROLLER_BRAND: u32 = 0x00ab_5102;

/// `iter_index` value marking a signal created by `AbortSignal.any` as a
/// dependent signal (WHATWG DOM §3.3.6, "dependent").
const SIGNAL_DEPENDENT: u32 = 1;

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
/// `Event` initialized flag, packed by [`super::dom_event`] the same way.
const EVENT_FLAG_INITIALIZED: u32 = 1 << 10;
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
        Ok(self.scope.get(cell).map_err(fail_gc)?.primitive_id())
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

    /// One internal slot read back as a value from `extra`.
    fn abort_read_extra_slot(
        &mut self,
        owner: Gc<'gc, JsCell>,
        selector: impl for<'a> Fn(&'a crate::cell::CellExtra) -> &'a crate::cell::Slot,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (imm, raw) = {
            let object = self.scope.get(owner).map_err(fail_gc)?;
            let Some(extra) = object.extra() else {
                return Ok(Val::undef());
            };
            let slot = selector(extra);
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

    fn abort_write_extra_slot(
        &mut self,
        owner: Gc<'gc, JsCell>,
        value: Val<'gc>,
        selector: impl for<'a> Fn(&'a mut crate::cell::CellExtra) -> &'a mut crate::cell::Slot + Copy,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(owner, |cell, token| {
                write_slot(token, selector(cell.extra_mut()), value)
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
        match self.abort_read_edge(cell, |cell| cell.target())? {
            Some(proto) => Ok(proto),
            None => Err(host(format!("{name} interface object lost its prototype"))),
        }
    }

    /// The `Event` prototype a signal mints its abort event from.
    fn abort_event_proto(
        &mut self,
        signal_proto: Gc<'gc, JsCell>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        match self.abort_read_edge(signal_proto, |cell| cell.home())? {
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
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(ABORT_SIGNAL_BRAND);
            cell.set_home(token.field(event_proto));
            cell
        })
    }

    /// `true` when `signal` was created by `AbortSignal.any` as a dependent.
    fn abort_is_dependent(&mut self, signal: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(signal).map_err(fail_gc)?.iter_index() == SIGNAL_DEPENDENT)
    }

    fn abort_set_dependent(&mut self, signal: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(signal, |cell, _| cell.set_iter_index(SIGNAL_DEPENDENT))
            .map_err(fail_gc)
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
        match self.abort_read_edge(controller, |cell| cell.target())? {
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
        let Some(signal_proto) = self.abort_read_edge(controller_proto, |cell| cell.target())?
        else {
            return Err(host(
                "AbortController.prototype lost its AbortSignal prototype",
            ));
        };
        let event_proto = self.abort_event_proto(signal_proto)?;
        let signal = self.abort_new_signal(signal_proto, event_proto)?;
        let controller = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.set_proto(token.field(controller_proto));
            cell.set_primitive_id(ABORT_CONTROLLER_BRAND);
            cell.set_target(token.field(signal));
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
        let Some(signal) = self.abort_read_edge(controller, |cell| cell.target())? else {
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
        self.abort_read_extra_slot(signal, |extra| extra.promise_result())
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
            self.abort_read_extra_slot(signal, |extra| extra.promise_result())?,
        ))
    }

    /// `AbortSignal.prototype.onabort` getter.
    pub(crate) fn abort_signal_onabort(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let signal = self.abort_signal_cell(this)?;
        let stored = self.abort_read_extra_slot(signal, |extra| extra.capability_resolve())?;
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
        self.abort_write_extra_slot(signal, stored, |extra| extra.capability_resolve_mut())?;
        Ok(Val::undef())
    }

    /// `AbortSignal.abort(reason)`.
    ///
    /// Spec: WHATWG DOM §3.3.4. The signal's abort reason is installed before
    /// the call returns; the static method does not run the abort steps, so no
    /// `abort` event is dispatched at the new signal.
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
            self.abort_error_reason()?
        } else {
            reason
        };
        self.abort_set_reason(signal, reason)?;
        Ok(Val::from_cell(signal))
    }

    /// `AbortSignal.timeout(milliseconds)`.
    ///
    /// Spec: WHATWG DOM §3.3.5. The `[EnforceRange] unsigned long long` delay
    /// is converted before the signal is returned, and the abort is queued on
    /// the realm timer queue (WHATWG HTML §8.6.1): the host's clock decides
    /// when the trusted `TimeoutError` abort runs.
    pub(crate) fn abort_signal_timeout(
        &mut self,
        callee: Val<'gc>,
        milliseconds: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let signal_proto = self.abort_interface_proto(callee, "AbortSignal")?;
        let event_proto = self.abort_event_proto(signal_proto)?;
        let signal = self.abort_new_signal(signal_proto, event_proto)?;
        let delay = self.abort_timeout_delay(milliseconds)?;
        let callback = self.abort_timeout_callback(signal)?;
        self.timer_schedule(callback, Val::number(delay), &[], false, 1)?;
        Ok(Val::from_cell(signal))
    }

    /// Web IDL `[EnforceRange] unsigned long long` conversion for the timeout
    /// delay. `NaN`, the infinities, and values outside `0 … 2^64−1` are a
    /// `TypeError`; `−0` is the valid zero (WHATWG Web IDL §3.2.5).
    fn abort_timeout_delay(&mut self, value: Val<'gc>) -> Result<f64, Fail<'gc>> {
        let number = self.to_number(value)?;
        if !number.is_finite() {
            return Err(self.type_error("The provided value is not a finite number"));
        }
        let truncated = number.trunc();
        // `2^64` as f64. The upper bound is not exactly representable, so any
        // value at or above it is necessarily out of the unsigned long long
        // range; every representable value below it truncates into range.
        if truncated < 0.0 || truncated >= 18_446_744_073_709_551_616.0 {
            return Err(
                self.type_error("The provided value is outside the range of an unsigned long long")
            );
        }
        Ok(truncated)
    }

    /// The timer callback for `signal`: a native function whose hidden `target`
    /// edge keeps `signal` reachable until the timer fires or is dropped.
    fn abort_timeout_callback(&mut self, signal: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        let function_proto = self.function_proto;
        let callback = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_FUNCTION);
            cell.set_proto(token.field(function_proto));
            cell.set_native_id(N_ABORT_TIMEOUT_FIRE);
            cell.set_target(token.field(signal));
            cell
        })?;
        Ok(Val::from_cell(callback))
    }

    /// Runs the queued `AbortSignal.timeout` abort.
    ///
    /// Spec: WHATWG DOM §3.3.5. The reason is a fresh `"TimeoutError"`
    /// `DOMException`, and the signal is already marked aborted before the
    /// timer callback returns.
    pub(crate) fn abort_timeout_fire(&mut self, callee: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(function) = callee.cell else {
            return Err(host("AbortSignal.timeout lost its timer callback"));
        };
        let Some(signal) = self.abort_read_edge(function, |cell| cell.target())? else {
            return Err(host("AbortSignal.timeout lost its signal"));
        };
        let reason = self.dom_exception_value("TimeoutError", "signal timed out")?;
        self.abort_signal_abort(signal, Some(reason))?;
        Ok(Val::undef())
    }

    /// `AbortSignal.any(signals)`.
    ///
    /// Spec: WHATWG DOM §3.3.6, which creates a *dependent* abort signal: an
    /// already-aborted source sets the result's reason immediately, and every
    /// other source links the result into its direct dependent list. Dependent
    /// sources are flattened to their own source signals, so an intermediate
    /// `AbortSignal.any` never orders events ahead of the signal that created
    /// it. The whole sequence is validated before the abort-state scan, because
    /// Web IDL converts `sequence<AbortSignal>` before the method steps run.
    pub(crate) fn abort_signal_any(
        &mut self,
        callee: Val<'gc>,
        signals: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let signal_proto = self.abort_interface_proto(callee, "AbortSignal")?;
        let event_proto = self.abort_event_proto(signal_proto)?;
        let sources = self.abort_signal_sequence(signals)?;
        let result = self.abort_new_signal(signal_proto, event_proto)?;
        for source in &sources {
            if self.abort_state(*source)? {
                let reason = self.abort_read_extra_slot(*source, |extra| extra.promise_result())?;
                self.abort_set_reason(result, reason)?;
                return Ok(Val::from_cell(result));
            }
        }
        self.abort_set_dependent(result)?;
        for source in sources {
            if self.abort_is_dependent(source)? {
                if let Some(originals) = self.abort_read_edge(source, |cell| cell.env())? {
                    let length = self.abort_array_length(Val::from_cell(originals))?;
                    for index in 0..length {
                        let original =
                            self.get_str(Val::from_cell(originals), &index.to_string())?;
                        if let Some(cell) = original.cell {
                            if self.abort_is_signal(cell)? {
                                self.abort_link_source(result, cell)?;
                            }
                        }
                    }
                }
            } else {
                self.abort_link_source(result, source)?;
            }
        }
        Ok(Val::from_cell(result))
    }

    /// Converts the `sequence<AbortSignal>` argument of `AbortSignal.any`.
    fn abort_signal_sequence(
        &mut self,
        signals: Val<'gc>,
    ) -> Result<Vec<Gc<'gc, JsCell>>, Fail<'gc>> {
        let iterator = self.get_iterator(signals)?;
        let next = self.get_str(iterator, "next")?;
        let mut sources = Vec::new();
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
            sources.push(cell);
        }
        Ok(sources)
    }

    /// Appends `source` to the result's source signals and the result to the
    /// source's direct dependent signals, preserving creation order.
    fn abort_link_source(
        &mut self,
        result: Gc<'gc, JsCell>,
        source: Gc<'gc, JsCell>,
    ) -> Result<(), Fail<'gc>> {
        let sources = self.abort_ensure_source_signals(result)?;
        self.array_push_val(sources, Val::from_cell(source))?;
        let dependents = self.abort_ensure_dependents(source)?;
        self.array_push_val(dependents, Val::from_cell(result))
    }

    /// `AbortSignal.prototype.addEventListener(type, callback, options)`.
    ///
    /// Spec: WHATWG DOM §2.7. The duplicate rule compares type, callback, and
    /// capture; a removed record does not block re-adding the listener. The
    /// `signal` option registers an internal listener that removes this record
    /// when the option signal aborts.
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
        let (capture, once, abort_option) = self.abort_add_options(options)?;
        let registry = self.abort_ensure_registry(signal)?;
        let length = self.abort_array_length(registry)?;
        let mut existing = None;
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
                existing = record.cell;
                break;
            }
        }
        // A listener registered through an aborted `signal` option is never
        // added (WHATWG DOM §2.7, "add an event listener" step 2). A duplicate
        // registration still links the existing record to the new option.
        if let Some(option) = abort_option {
            if self.abort_state(option)? {
                return Ok(Val::undef());
            }
            if let Some(record) = existing {
                self.abort_watch_option_signal(option, record)?;
                return Ok(Val::undef());
            }
        } else if existing.is_some() {
            return Ok(Val::undef());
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
        if let Some(option) = abort_option {
            let Some(record_cell) = record.cell else {
                return Err(host("abort listener record is not an object"));
            };
            self.abort_watch_option_signal(option, record_cell)?;
        }
        Ok(Val::undef())
    }

    /// Registers the internal abort listener that clears a record when the
    /// `addEventListener` `signal` option aborts. The callback is a native
    /// function whose hidden `target` edge holds the record, so the option
    /// signal's dependent graph is untouched and the record is only cleared.
    fn abort_watch_option_signal(
        &mut self,
        option: Gc<'gc, JsCell>,
        record: Gc<'gc, JsCell>,
    ) -> Result<(), Fail<'gc>> {
        let function_proto = self.function_proto;
        let callback = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_FUNCTION);
            cell.set_proto(token.field(function_proto));
            cell.set_native_id(N_ABORT_SIGNAL_OPTION_FIRED);
            cell.set_target(token.field(record));
            cell
        })?;
        let algorithms = self.abort_ensure_algorithms(option)?;
        self.array_push_val(algorithms, Val::from_cell(callback))
    }

    /// The internal `signal`-option abort algorithm: marks the watched record
    /// removed. It runs before the option signal's `abort` event, as an abort
    /// algorithm does (WHATWG DOM §2.7 and §3.3.2).
    pub(crate) fn abort_signal_option_fired(
        &mut self,
        callee: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(function) = callee.cell else {
            return Err(host("abort listener option lost its callback"));
        };
        let Some(record) = self.abort_read_edge(function, |cell| cell.target())? else {
            return Err(host("abort listener option lost its record"));
        };
        let record = Val::from_cell(record);
        let flags = self.abort_record_flags(record)?;
        self.abort_set_record_flags(record, flags | LISTENER_REMOVED)?;
        self.abort_write_edge(function, None, |cell| cell.target_mut())?;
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
        let capture = self.abort_capture_option(options)?;
        let Some(registry) = self.abort_read_edge(signal, |cell| cell.target())? else {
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
        let flags = self.abort_event_flags(cell)?;
        if flags & EVENT_FLAG_DISPATCHING != 0 {
            return Err(
                self.dom_exception("InvalidStateError", "The event is already being dispatched")
            );
        }
        if flags & EVENT_FLAG_INITIALIZED == 0 {
            return Err(
                self.dom_exception("InvalidStateError", "The event has not been initialized")
            );
        }
        self.scope
            .mutate_cell(cell, |c, _| {
                c.set_primitive_id(c.primitive_id() & !EVENT_FLAG_TRUSTED)
            })
            .map_err(fail_gc)?;
        let dispatched = self.abort_dispatch(signal, Some(event))?;
        Ok(Val::bool(dispatched))
    }

    fn abort_event_flags(&mut self, event: Gc<'gc, JsCell>) -> Result<u32, Fail<'gc>> {
        Ok(self.scope.get(event).map_err(fail_gc)?.primitive_id())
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
                    cell.set_primitive_id(cell.primitive_id() | EVENT_FLAG_DISPATCHING);
                    cell.set_primitive_id(
                        cell.primitive_id() & !(EVENT_FLAG_STOP | EVENT_FLAG_STOP_IMMEDIATE),
                    );
                } else {
                    cell.set_primitive_id(cell.primitive_id() & !EVENT_FLAG_DISPATCHING);
                }
            })
            .map_err(fail_gc)
    }

    fn abort_state(&mut self, signal: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(signal).map_err(fail_gc)?.iter_done())
    }

    /// The DOMException an `abort()` without an explicit reason installs.
    ///
    /// Spec: WHATWG DOM §3.3.2 step 3 ("AbortError" `DOMException`).
    fn abort_error_reason(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_exception_value("AbortError", "signal is aborted without reason")
    }

    /// Sets the signal's abort reason and marks it aborted.
    ///
    /// Spec: WHATWG DOM §3.3.2 step 2. A signal is aborted exactly while its
    /// abort reason is not undefined, so the flag and the reason move together;
    /// the caller decides whether the abort steps run (they do not for
    /// `AbortSignal.abort` and for dependents collected before a dispatch).
    fn abort_set_reason(
        &mut self,
        signal: Gc<'gc, JsCell>,
        reason: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(signal, |cell, _| cell.set_iter_done(true))
            .map_err(fail_gc)?;
        self.abort_write_extra_slot(signal, reason, |extra| extra.promise_result_mut())
    }

    /// Runs the abort steps for `signal`: the registered abort algorithms run,
    /// then the trusted `abort` event fires (WHATWG DOM §3.3.2, "run the abort
    /// steps"). The algorithm list is emptied before the event, so a listener
    /// cannot observe or repeat an algorithm.
    fn abort_run_steps(&mut self, signal: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let signal_value = vm.root_native(Val::from_cell(signal));
            let fresh_signal = |vm: &Interp<'gc>| {
                signal_value
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("abort signal is not an object"))
            };
            if let Some(algorithms) =
                vm.abort_read_edge(fresh_signal(vm)?, JsCell::captured_this_field)?
            {
                let algorithms = vm.root_native(Val::from_cell(algorithms));
                let length = vm.abort_array_length(algorithms.get(vm))?;
                for index in 0..length {
                    vm.safepoint_poll()?;
                    let algorithm = vm.get_str(algorithms.get(vm), &index.to_string())?;
                    let algorithm = vm.root_native(algorithm);
                    match vm.call_value(
                        algorithm.get(vm),
                        signal_value.get(vm),
                        &[],
                        CallMode::Call,
                    ) {
                        Ok(_) => {}
                        Err(Fail::Throw(value)) => vm.abort_record_error(value)?,
                        Err(fail) => return Err(fail),
                    }
                }
                vm.abort_write_edge(fresh_signal(vm)?, None, |cell| {
                    cell.extra_mut().captured_this_mut()
                })?;
            }
            vm.abort_dispatch(fresh_signal(vm)?, None)?;
            // Spec: WHATWG DOM §3.3.2 abort steps: every listener added with this
            // signal as `AddEventListenerOptions.signal` is removed once the abort
            // event has fired.
            vm.dom_remove_listeners_for_signal(signal_value.get(vm))?;
            Ok(())
        })
    }

    /// Signal abort (WHATWG DOM §3.3.2).
    ///
    /// The reason is installed, every direct dependent that is not yet aborted
    /// receives the same reason *before* any event fires, then the abort steps
    /// run for the source and for each dependent in creation order. That order
    /// is what makes `AbortSignal.any` events fire `0,1,2,…` and what lets a
    /// source listener observe dependents as already aborted.
    fn abort_signal_abort(
        &mut self,
        signal: Gc<'gc, JsCell>,
        reason: Option<Val<'gc>>,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let signal_value = vm.root_native(Val::from_cell(signal));
            let fresh_signal = |vm: &Interp<'gc>| {
                signal_value
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("abort signal is not an object"))
            };
            if vm.abort_state(fresh_signal(vm)?)? {
                return Ok(());
            }
            let reason = match reason {
                Some(value) => value,
                None => vm.abort_error_reason()?,
            };
            let reason = vm.root_native(reason);
            vm.abort_set_reason(fresh_signal(vm)?, reason.get(vm))?;
            let mut dependents_to_abort = Vec::new();
            if let Some(dependents) = vm.abort_read_edge(fresh_signal(vm)?, |cell| cell.parent())? {
                let dependents = vm.root_native(Val::from_cell(dependents));
                let length = vm.abort_array_length(dependents.get(vm))?;
                for index in 0..length {
                    vm.safepoint_poll()?;
                    let dependent = vm.get_str(dependents.get(vm), &index.to_string())?;
                    let Some(cell) = dependent.cell else {
                        continue;
                    };
                    if !vm.abort_is_signal(cell)? || vm.abort_state(cell)? {
                        continue;
                    }
                    vm.abort_set_reason(cell, reason.get(vm))?;
                    dependents_to_abort.push(vm.root_native(dependent));
                }
            }
            vm.abort_run_steps(fresh_signal(vm)?)?;
            for dependent in dependents_to_abort {
                let cell = dependent
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("dependent abort signal is not an object"))?;
                vm.abort_run_steps(cell)?;
            }
            Ok(())
        })
    }

    /// Dispatches `event` at `signal`. A missing event mints the trusted `abort`
    /// event. Returns `!defaultPrevented`.
    fn abort_dispatch(
        &mut self,
        signal: Gc<'gc, JsCell>,
        event: Option<Val<'gc>>,
    ) -> Result<bool, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let event = match event {
                Some(value) => value,
                None => vm.abort_event(signal)?,
            };
            let event = vm.root_native(event);
            let window = vm.window_object()?;
            let window = vm.root_native(window);
            let previous_event = vm.get_str(window.get(vm), "\0currentEvent")?;
            let previous_event = vm.root_native(previous_event);
            if let Some(win_cell) = window.get(vm).cell {
                vm.def_val(
                    win_cell,
                    &PKey::Str("\0currentEvent".into()),
                    event.get(vm),
                    true,
                    false,
                    true,
                )?;
            }
            let outcome = vm.abort_dispatch_inner(signal, event.get(vm));
            if let Some(win_cell) = window.get(vm).cell {
                let _ = vm.def_val(
                    win_cell,
                    &PKey::Str("\0currentEvent".into()),
                    previous_event.get(vm),
                    true,
                    false,
                    true,
                );
            }
            outcome
        })
    }

    fn abort_dispatch_inner(
        &mut self,
        signal: Gc<'gc, JsCell>,
        event: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let event = vm.root_native(event);
            let signal_value = vm.root_native(Val::from_cell(signal));
            let fresh_signal = |vm: &Interp<'gc>| {
                signal_value
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("abort signal is not an object"))
            };
            let fresh_event = |vm: &Interp<'gc>| {
                event
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("abort dispatch lost its event"))
            };
            let type_name = vm
                .scope
                .get(fresh_event(vm)?)
                .map_err(fail_gc)?
                .text()
                .to_owned();
            vm.abort_def_own(fresh_event(vm)?, "target", signal_value.get(vm))?;
            vm.abort_def_own(fresh_event(vm)?, "currentTarget", signal_value.get(vm))?;
            vm.abort_def_own(
                fresh_event(vm)?,
                "eventPhase",
                Val::number(EVENT_PHASE_AT_TARGET),
            )?;
            vm.abort_set_event_dispatching(fresh_event(vm)?, true)?;
            if let Some(registry) = vm.abort_read_edge(fresh_signal(vm)?, |cell| cell.target())? {
                let registry = vm.root_native(Val::from_cell(registry));
                let length = vm.abort_array_length(registry.get(vm))?;
                for capture in [true, false] {
                    for index in 0..length {
                        vm.safepoint_poll()?;
                        if vm.abort_stop_immediate(fresh_event(vm)?)? {
                            break;
                        }
                        let record = vm.get_str(registry.get(vm), &index.to_string())?;
                        if record.cell.is_none() {
                            continue;
                        }
                        let flags = vm.abort_record_flags(record)?;
                        if flags & LISTENER_REMOVED != 0
                            || (flags & LISTENER_CAPTURE != 0) != capture
                            || vm.abort_record_string(record, 0)? != type_name
                        {
                            continue;
                        }
                        if flags & LISTENER_ONCE != 0 {
                            vm.abort_set_record_flags(record, flags | LISTENER_REMOVED)?;
                        }
                        let callback = vm.get_str(record, "1")?;
                        let callback = vm.root_native(callback);
                        let called = if vm.is_callable(callback.get(vm))? {
                            vm.call_value(
                                callback.get(vm),
                                signal_value.get(vm),
                                &[event.get(vm)],
                                CallMode::Call,
                            )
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
                                Ok(_) => Err(vm.type_error("The provided value is not a function")),
                                Err(fail) => Err(fail),
                            }
                        };
                        match called {
                            Ok(_) => {}
                            Err(Fail::Throw(value)) => vm.abort_record_error(value)?,
                            Err(fail) => return Err(fail),
                        }
                    }
                }
            }
            vm.abort_set_event_dispatching(fresh_event(vm)?, false)?;
            vm.abort_def_own(fresh_event(vm)?, "currentTarget", Val::null())?;
            vm.abort_def_own(fresh_event(vm)?, "eventPhase", Val::number(0.0))?;
            let prevented = vm.get_str(event.get(vm), "defaultPrevented")?;
            let prevented = vm.to_boolean(prevented)?;
            Ok(!prevented)
        })
    }

    /// The trusted `abort` event for `signal`.
    fn abort_event(&mut self, signal: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(event_proto) = self.abort_read_edge(signal, |cell| cell.home())? else {
            return Err(host("AbortSignal lost its Event prototype"));
        };
        let time_stamp = (self.performance.now_ms() * 200.0).floor() / 200.0;
        let event = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_EVENT);
            cell.set_proto(token.field(event_proto));
            cell.assign_text("abort");
            cell.set_primitive_id(EVENT_FLAG_INITIALIZED | EVENT_FLAG_TRUSTED);
            cell.set_number(time_stamp);
            cell
        })?;
        let val = Val::from_cell(event);
        self.dom_event_attach_own_is_trusted(val)?;
        Ok(val)
    }

    fn abort_def_own(
        &mut self,
        event: Gc<'gc, JsCell>,
        key: &str,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.def_val(event, &PKey::Str(key.into()), value, false, false, true)
    }

    /// `stopImmediatePropagation` at the target. `stopPropagation` alone does
    /// not stop the remaining listeners on the target node, and a signal has no
    /// other node to reach.
    fn abort_stop_immediate(&mut self, event: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.abort_event_flags(event)? & EVENT_FLAG_STOP_IMMEDIATE != 0)
    }

    /// The signal's listener record array, created on first use.
    fn abort_ensure_registry(&mut self, signal: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        if let Some(registry) = self.abort_read_edge(signal, |cell| cell.target())? {
            return Ok(Val::from_cell(registry));
        }
        let registry = self.new_array()?;
        let Some(cell) = registry.cell else {
            return Err(host("abort listener registry is not an object"));
        };
        self.abort_write_edge(signal, Some(cell), |cell| cell.target_mut())?;
        Ok(registry)
    }

    /// The dependent signal array of an `AbortSignal.any` source.
    fn abort_ensure_dependents(&mut self, signal: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        if let Some(dependents) = self.abort_read_edge(signal, |cell| cell.parent())? {
            return Ok(Val::from_cell(dependents));
        }
        let dependents = self.new_array()?;
        let Some(cell) = dependents.cell else {
            return Err(host("abort dependent list is not an object"));
        };
        self.abort_write_edge(signal, Some(cell), |cell| cell.parent_mut())?;
        Ok(dependents)
    }

    /// The source signal array of a dependent signal. It stays empty on a
    /// signal that no `AbortSignal.any` call made dependent.
    fn abort_ensure_source_signals(
        &mut self,
        signal: Gc<'gc, JsCell>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if let Some(sources) = self.abort_read_edge(signal, |cell| cell.env())? {
            return Ok(Val::from_cell(sources));
        }
        let sources = self.new_array()?;
        let Some(cell) = sources.cell else {
            return Err(host("abort source list is not an object"));
        };
        self.abort_write_edge(signal, Some(cell), |cell| cell.env_mut())?;
        Ok(sources)
    }

    /// The abort algorithms of a signal, created on first use.
    ///
    /// Spec: WHATWG DOM §3.3.2, "abort algorithms". They run before the signal's
    /// `abort` event and are emptied once run. This tier's only producer is the
    /// `addEventListener` `signal` option, whose algorithm clears the watched
    /// listener record.
    fn abort_ensure_algorithms(&mut self, signal: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        if let Some(algorithms) = self.abort_read_edge(signal, JsCell::captured_this_field)? {
            return Ok(Val::from_cell(algorithms));
        }
        let algorithms = self.new_array()?;
        let Some(cell) = algorithms.cell else {
            return Err(host("abort algorithm list is not an object"));
        };
        self.abort_write_edge(signal, Some(cell), |cell| {
            cell.extra_mut().captured_this_mut()
        })?;
        Ok(algorithms)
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
    /// `(capture, once, signal)` from a boolean or `AddEventListenerOptions`
    /// dictionary. `removeEventListener` takes `EventListenerOptions` instead,
    /// so it reads only `capture` through [`Self::abort_capture_option`].
    ///
    /// Spec: WHATWG DOM §2.7.
    fn abort_add_options(
        &mut self,
        options: Val<'gc>,
    ) -> Result<(bool, bool, Option<Gc<'gc, JsCell>>), Fail<'gc>> {
        if self.is_nullish(options) {
            return Ok((false, false, None));
        }
        if let Some(capture) = self.as_bool(options) {
            return Ok((capture, false, None));
        }
        if self.is_object(options)? {
            let capture = self.get_str(options, "capture")?;
            let capture = self.to_boolean(capture)?;
            let once = self.get_str(options, "once")?;
            let once = self.to_boolean(once)?;
            let signal = self.get_str(options, "signal")?;
            let signal = if self.is_nullish(signal) {
                None
            } else {
                let Some(cell) = signal.cell else {
                    return Err(self.type_error("member signal is not of type 'AbortSignal'"));
                };
                if !self.abort_is_signal(cell)? {
                    return Err(self.type_error("member signal is not of type 'AbortSignal'"));
                }
                Some(cell)
            };
            return Ok((capture, once, signal));
        }
        Ok((self.to_boolean(options)?, false, None))
    }

    /// `capture` from `EventListenerOptions`.
    fn abort_capture_option(&mut self, options: Val<'gc>) -> Result<bool, Fail<'gc>> {
        if self.is_nullish(options) {
            return Ok(false);
        }
        if let Some(capture) = self.as_bool(options) {
            return Ok(capture);
        }
        if self.is_object(options)? {
            let capture = self.get_str(options, "capture")?;
            return self.to_boolean(capture);
        }
        self.to_boolean(options)
    }

    /// Mints a fresh `AbortSignal` optionally following `source` as a dependent
    /// signal (WHATWG Fetch §5.4 `new Request` & `Request.prototype.clone`).
    pub(crate) fn abort_mint_dependent_signal(
        &mut self,
        source: Option<Val<'gc>>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let win = self.window_object()?;
        let ctor = self.get_str(win, "AbortController")?;
        if !self.is_callable(ctor)? {
            return Ok(Val::null());
        }
        let controller_proto = self.abort_interface_proto(ctor, "AbortController")?;
        let Some(signal_proto) = self.abort_read_edge(controller_proto, |cell| cell.target())?
        else {
            return Ok(Val::null());
        };
        let event_proto = self.abort_event_proto(signal_proto)?;
        let result = self.abort_new_signal(signal_proto, event_proto)?;
        if let Some(src_val) = source
            && !self.is_nullish(src_val)
        {
            let src_cell = self.abort_signal_cell(src_val)?;
            if self.abort_state(src_cell)? {
                let reason =
                    self.abort_read_extra_slot(src_cell, |extra| extra.promise_result())?;
                self.abort_set_reason(result, reason)?;
                return Ok(Val::from_cell(result));
            }
            self.abort_set_dependent(result)?;
            if self.abort_is_dependent(src_cell)? {
                if let Some(originals) = self.abort_read_edge(src_cell, |cell| cell.env())? {
                    let length = self.abort_array_length(Val::from_cell(originals))?;
                    for index in 0..length {
                        let original =
                            self.get_str(Val::from_cell(originals), &index.to_string())?;
                        if let Some(cell) = original.cell
                            && self.abort_is_signal(cell)?
                        {
                            self.abort_link_source(result, cell)?;
                        }
                    }
                }
            } else {
                self.abort_link_source(result, src_cell)?;
            }
        }
        Ok(Val::from_cell(result))
    }

    /// Registers an internal abort algorithm callback on `signal` (WHATWG DOM
    /// §3.3.2), invoking it immediately if `signal` is already aborted.
    pub(crate) fn abort_register_algorithm(
        &mut self,
        signal: Val<'gc>,
        callback: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        if self.is_nullish(signal) {
            return Ok(());
        }
        let sig_cell = self.abort_signal_cell(signal)?;
        if self.abort_state(sig_cell)? {
            let _ = self.call_value(callback, signal, &[], CallMode::Call)?;
            return Ok(());
        }
        let algorithms = self.abort_ensure_algorithms(sig_cell)?;
        self.array_push_val(algorithms, callback)
    }
}
