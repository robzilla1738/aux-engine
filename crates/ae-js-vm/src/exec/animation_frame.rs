//! `requestAnimationFrame`/`cancelAnimationFrame` inside the interpreter.
//!
//! Spec: WHATWG HTML, "Animation frames" (`Window.requestAnimationFrame`,
//! `Window.cancelAnimationFrame`) and the event loop processing model, "update
//! the rendering" step 1, "run the animation frame callbacks". A callback is
//! invoked with a `DOMHighResTimeStamp` and `undefined` as its `this` value, in
//! registration order; callbacks registered while the list runs are placed in
//! the next frame's list.
//!
//! The render callback registry is one hidden rooted array of record arrays
//! `[id, callback, flags]`, so it survives the per-evaluation interpreter
//! epoch. Non-index properties carry the per-`Window` state: `next` is the next
//! handle to hand out (never reused, so a stale `cancelAnimationFrame` cannot
//! cancel a later callback), `taken` roots the list of one frame while its
//! callbacks run, and `error` is the most recent callback exception, recorded
//! as data exactly like `web.dom.lastError` ([`crate::exec::dom_event`]): the
//! realm has no global error handler in this tier, so a throwing callback is
//! reported, not rethrown into the frame pump, and the remaining callbacks
//! still run.
//!
//! The host owns the clock. [`Realm::run_animation_frames`] takes the timestamp
//! the caller's virtual clock produced, so a frame pump is deterministic and an
//! embedding event loop runs it before it dequeues a timer task.

use ae_gc::{Gc, GcError, GcScope};

use super::exec_run::fail_gc;
use super::{CallMode, Fail, Interp, Realm, Val, VmError};
use crate::cell::{JsCell, KIND_ARRAY};
use crate::native::{ANIMATION_FRAME_ROOT, def_num};
use crate::value;

/// Record flag: `cancelAnimationFrame` removed this callback.
const FRAME_CANCELLED: u32 = 1 << 0;

/// Registry property holding the next callback handle.
const NEXT_KEY: &str = "next";
/// Registry property holding the frame's taken callback list while it runs.
const TAKEN_KEY: &str = "taken";
/// Registry property holding the most recent callback exception.
const ERROR_KEY: &str = "error";

/// Creates the hidden animation-frame registry and returns its cell.
///
/// Spec: WHATWG HTML, "Animation frames": the callback list belongs to the
/// `Window`, so it is created with the realm and lives as long as it does.
/// `array_proto` is the realm's `%Array.prototype%`, which has no named root
/// yet while the realm bootstrap runs.
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    array_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let registry = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.set_proto(token.field(array_proto));
        cell
    })?;
    def_num(
        scope,
        registry,
        NEXT_KEY,
        super::number_bits(1.0),
        true,
        false,
        true,
    )?;
    Ok(registry)
}

impl<'gc> Interp<'gc> {
    fn animation_frame_registry(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self
            .scope
            .handle_from_named_root::<JsCell>(ANIMATION_FRAME_ROOT)
            .map_err(fail_gc)?;
        Ok(Val::from_cell(root))
    }

    fn animation_frame_count(&mut self, registry: Val<'gc>) -> Result<usize, Fail<'gc>> {
        let raw = self.get_str(registry, "length")?;
        let length = self.to_number(raw)?;
        Ok(usize::try_from(value::to_uint32(length)).unwrap_or(0))
    }

    fn animation_frame_record_flags(&mut self, record: Val<'gc>) -> Result<u32, Fail<'gc>> {
        let value = self.get_str(record, "2")?;
        let number = self.to_number(value)?;
        Ok(value::to_uint32(number))
    }

    /// Records a callback exception as data on the hidden registry and reports
    /// it via `ErrorEvent("error")` on `Window`.
    fn animation_frame_report_error(&mut self, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let rooted = vm.root_native(value);
            let registry = vm.animation_frame_registry()?;
            vm.set_str(registry, ERROR_KEY, rooted.get(vm), true)?;
            let _ = vm.dom_report_error(rooted.get(vm))?;
            Ok(())
        })
    }

    /// `Window.requestAnimationFrame(callback)`, returning the callback handle.
    ///
    /// Spec: WHATWG HTML, "Animation frames". The argument is a Web IDL
    /// `FrameRequestCallback`, so a missing or non-callable argument is a
    /// `TypeError`; the handle is an integer greater than zero and is never
    /// reused while it could name a queued callback.
    pub(crate) fn animation_frame_request(
        &mut self,
        callback: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !self.is_callable(callback)? {
            return Err(self.type_error("parameter 1 is not of type 'FrameRequestCallback'"));
        }
        let registry = self.animation_frame_registry()?;
        let next = self.get_str(registry, NEXT_KEY)?;
        let mut id = value::to_uint32(self.to_number(next)?);
        if id == 0 {
            id = 1;
        }
        let following = id.wrapping_add(1);
        let following = if following == 0 { 1 } else { following };
        self.set_str(registry, NEXT_KEY, Val::number(f64::from(following)), true)?;
        let record = self.new_array()?;
        self.set_str(record, "0", Val::number(f64::from(id)), true)?;
        self.set_str(record, "1", callback, true)?;
        self.set_str(record, "2", Val::number(0.0), true)?;
        let index = self.animation_frame_count(registry)?;
        self.set_str(registry, &index.to_string(), record, true)?;
        Ok(Val::number(f64::from(id)))
    }

    /// `Window.cancelAnimationFrame(handle)`. An unknown or already-run handle
    /// does nothing.
    ///
    /// Spec: WHATWG HTML, "Animation frames". The handle is a Web IDL
    /// `unsigned long`; the queued record is marked cancelled rather than
    /// removed, so the queue keeps registration order and the frame pump skips
    /// the marked record without renumbering the rest.
    pub(crate) fn animation_frame_cancel(
        &mut self,
        handle: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let wanted = value::to_uint32(self.to_number(handle)?);
        let registry = self.animation_frame_registry()?;
        if !self.cancel_animation_frame_in_list(registry, wanted)? {
            let taken = self.get_str(registry, TAKEN_KEY)?;
            if taken.cell.is_some() {
                let _ = self.cancel_animation_frame_in_list(taken, wanted)?;
            }
        }
        Ok(Val::undef())
    }

    fn cancel_animation_frame_in_list(
        &mut self,
        list: Val<'gc>,
        wanted: u32,
    ) -> Result<bool, Fail<'gc>> {
        let length = self.animation_frame_count(list)?;
        for index in 0..length {
            let record = self.get_str(list, &index.to_string())?;
            if record.cell.is_none() {
                continue;
            }
            let stored = self.get_str(record, "0")?;
            let stored = value::to_uint32(self.to_number(stored)?);
            if stored != wanted {
                continue;
            }
            let flags = self.animation_frame_record_flags(record)?;
            self.set_str(
                record,
                "2",
                Val::number(f64::from(flags | FRAME_CANCELLED)),
                true,
            )?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Runs the queued animation frame callbacks at `now_ms`.
    ///
    /// Spec: WHATWG HTML, "update the rendering" step 1. The list is taken and
    /// cleared before the first callback runs, so a callback that requests
    /// another frame lands in the next frame; cancellation marks already in the
    /// list skip their callback. A callback exception is recorded on the
    /// registry and does not stop the frame. The promise jobs the callback
    /// queued run before the next callback ("clean up after running script").
    ///
    /// Returns the number of callbacks invoked, cancelled entries excluded.
    pub(crate) fn run_animation_frame_callbacks(
        &mut self,
        now_ms: f64,
    ) -> Result<usize, Fail<'gc>> {
        let registry = self.animation_frame_registry()?;
        let length = self.animation_frame_count(registry)?;
        // WHATWG HTML, "run the animation frame callbacks" step 2: take the
        // list, then empty it, so registrations made by a callback are next
        // frame's work rather than part of this one. The taken list stays
        // rooted on the registry for the whole frame: a callback value stored
        // only in a Rust local is not a collector root, and a callback may run
        // one (test262's `$262.gc`, for example).
        let taken = self.new_array()?;
        let mut queued = 0usize;
        for index in 0..length {
            let record = self.get_str(registry, &index.to_string())?;
            if record.cell.is_none() {
                continue;
            }
            if self.animation_frame_record_flags(record)? & FRAME_CANCELLED != 0 {
                continue;
            }
            self.set_str(taken, &queued.to_string(), record, true)?;
            queued += 1;
        }
        self.set_str(registry, TAKEN_KEY, taken, true)?;
        self.set_str(registry, "length", Val::number(0.0), true)?;
        let timestamp = Val::number(now_ms);
        let callback_fuel = self.fuel;
        let mut frame_fuel_remaining = callback_fuel.saturating_mul(4);
        let mut ran = 0;
        for index in 0..queued {
            if ran > 0
                && (self
                    .task_deadline
                    .is_some_and(|deadline| std::time::Instant::now() >= deadline)
                    || (callback_fuel != u64::MAX && frame_fuel_remaining < callback_fuel))
            {
                break;
            }
            // Re-read through the roots: the callback may have moved the heap.
            let registry = self.animation_frame_registry()?;
            let taken = self.get_str(registry, TAKEN_KEY)?;
            let record = self.get_str(taken, &index.to_string())?;
            if self.animation_frame_record_flags(record)? & FRAME_CANCELLED != 0 {
                continue;
            }
            let callback = self.get_str(record, "1")?;
            if !self.is_callable(callback)? {
                continue;
            }
            let step_budget = callback_fuel.min(frame_fuel_remaining);
            self.fuel = step_budget;
            match self.call_value(callback, Val::undef(), &[timestamp], CallMode::Call) {
                Ok(_) => {}
                Err(Fail::Throw(value)) => self.animation_frame_report_error(value)?,
                Err(fail) => return Err(fail),
            }
            match self.drain_microtasks() {
                Ok(()) => {}
                Err(Fail::Throw(value)) => self.animation_frame_report_error(value)?,
                Err(fail) => return Err(fail),
            }
            if callback_fuel != u64::MAX {
                let spent = step_budget.saturating_sub(self.fuel);
                frame_fuel_remaining = frame_fuel_remaining.saturating_sub(spent);
            }
            ran += 1;
        }
        // Drop the strong references the taken list held for this frame.
        let registry = self.animation_frame_registry()?;
        let taken = self.get_str(registry, TAKEN_KEY)?;
        self.set_str(taken, "length", Val::number(0.0), true)?;
        Ok(ran)
    }
}

impl Realm {
    /// Runs the animation frame callbacks this `Window` has queued.
    ///
    /// Spec: WHATWG HTML, "update the rendering" step 1, "run the animation
    /// frame callbacks". The host owns the rendering clock and supplies
    /// `now_ms`, which is passed to every callback as its
    /// `DOMHighResTimeStamp` argument; callbacks share one timestamp because
    /// one rendering opportunity is one frame. This is a separate host-driven
    /// step, not part of [`Realm::eval`], and update the rendering runs before
    /// the event loop dequeues a timer task, so an embedder pumps frames first.
    ///
    /// Returns the number of callbacks invoked.
    ///
    /// # Errors
    /// Returns [`VmError::Host`] when the heap or the interpreter cannot run.
    /// A callback exception is reported as data, not as an error, because the
    /// frame continues with the remaining callbacks.
    pub fn run_animation_frames(&mut self, now_ms: f64) -> Result<usize, VmError> {
        self.run_rendering_update(now_ms).map(|(frames, _)| frames)
    }

    /// Run frame callbacks, then settle any requested document font layout.
    /// The second result signals a promise checkpoint that can queue another frame.
    ///
    /// # Errors
    /// Returns the host layout or interpreter failure.
    pub fn run_rendering_update(&mut self, now_ms: f64) -> Result<(usize, bool), VmError> {
        self.with_interp(|vm| {
            let frames = vm
                .run_animation_frame_callbacks(now_ms)
                .map_err(|fail| vm.fail_to_vm(fail))?;
            vm.deliver_layout_observers()
                .map_err(|fail| vm.fail_to_vm(fail))?;
            let ready = vm
                .settle_document_fonts()
                .map_err(|fail| vm.fail_to_vm(fail))?;
            Ok((frames, ready))
        })
    }

    /// Whether any non-cancelled `requestAnimationFrame` callback is queued.
    #[must_use]
    pub fn has_pending_animation_frames(&mut self) -> bool {
        self.with_interp(|vm| -> Result<bool, crate::VmError> {
            Ok(vm.has_pending_animation_frames_inner())
        })
        .unwrap_or(false)
    }
}

impl Interp<'_> {
    pub(crate) fn has_pending_animation_frames_inner(&mut self) -> bool {
        let Ok(registry) = self.animation_frame_registry() else {
            return false;
        };
        let Ok(length) = self.animation_frame_count(registry) else {
            return false;
        };
        for index in 0..length {
            let Ok(record) = self.get_str(registry, &index.to_string()) else {
                continue;
            };
            if record.cell.is_none() {
                continue;
            }
            if self
                .animation_frame_record_flags(record)
                .is_ok_and(|flags| flags & FRAME_CANCELLED == 0)
            {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use crate::{Realm, VmError};

    type TestResult<T = ()> = Result<T, VmError>;

    fn realm() -> Result<Realm, VmError> {
        Realm::with_config(crate::test_config())
    }

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    fn type_error(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        match realm.eval(source) {
            Err(VmError::Exception { name, .. }) => Ok(name),
            other => Err(VmError::Host(format!(
                "expected a TypeError, got {other:?}"
            ))),
        }
    }

    #[test]
    fn callbacks_run_at_the_host_timestamp_in_registration_order() -> TestResult {
        let mut realm = realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var seen = [];
                 var first = requestAnimationFrame(function (now) { seen.push('a:' + now); });
                 typeof first === 'number' && first > 0",
            )?,
            "true"
        );
        assert_eq!(realm.run_animation_frames(10.5)?, 1);
        assert_eq!(eval(&mut realm, "seen.join(',')")?, "a:10.5");
        // The queue drained: the next frame has nothing to run.
        assert_eq!(realm.run_animation_frames(26.5)?, 0);
        assert_eq!(eval(&mut realm, "seen.length")?, "1");
        Ok(())
    }

    #[test]
    fn every_callback_of_one_frame_shares_the_timestamp_and_undefined_this() -> TestResult {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var stamps = [];
             var receiver = 'unset';
             requestAnimationFrame(function (now) {
               'use strict';
               stamps.push(now);
               receiver = this;
             });
             requestAnimationFrame(function (now) { stamps.push(now); });",
        )?;
        assert_eq!(realm.run_animation_frames(4.25)?, 2);
        assert_eq!(eval(&mut realm, "stamps[0] === stamps[1]")?, "true");
        assert_eq!(eval(&mut realm, "stamps[0]")?, "4.25");
        // Spec: the callback is invoked with `undefined` as `this`; strict code
        // observes it, sloppy code substitutes the global only if it reads it.
        assert_eq!(eval(&mut realm, "receiver === undefined")?, "true");
        Ok(())
    }

    #[test]
    fn callbacks_registered_inside_a_frame_run_in_the_next_frame() -> TestResult {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var order = [];
             requestAnimationFrame(function () {
               order.push('a');
               requestAnimationFrame(function () { order.push('b'); });
             });
             requestAnimationFrame(function () { order.push('c'); });",
        )?;
        assert_eq!(realm.run_animation_frames(1.0)?, 2);
        assert_eq!(eval(&mut realm, "order.join('')")?, "ac");
        assert_eq!(realm.run_animation_frames(2.0)?, 1);
        assert_eq!(eval(&mut realm, "order.join('')")?, "acb");
        Ok(())
    }

    #[test]
    fn cancel_removes_only_the_named_callback_and_handles_are_never_reused() -> TestResult {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var ran = 0;
             var skipped = requestAnimationFrame(function () { ran += 1; });
             var kept = requestAnimationFrame(function () { ran += 10; });
             cancelAnimationFrame(skipped);
             cancelAnimationFrame(987654);",
        )?;
        assert_eq!(realm.run_animation_frames(1.0)?, 1);
        assert_eq!(eval(&mut realm, "ran")?, "10");
        // A handle whose callback already ran does not cancel a later callback,
        // because handles are never reused.
        eval(
            &mut realm,
            "var later = requestAnimationFrame(function () { ran += 100; });
             cancelAnimationFrame(skipped);
             later > kept",
        )?;
        assert_eq!(eval(&mut realm, "later > kept")?, "true");
        assert_eq!(realm.run_animation_frames(2.0)?, 1);
        assert_eq!(eval(&mut realm, "ran")?, "110");
        Ok(())
    }

    #[test]
    fn a_throwing_callback_is_reported_and_the_frame_continues() -> TestResult {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var after = 0;
             requestAnimationFrame(function () { throw new Error('boom'); });
             requestAnimationFrame(function () { after = 1; });",
        )?;
        assert_eq!(realm.run_animation_frames(1.0)?, 2);
        assert_eq!(eval(&mut realm, "after")?, "1");
        Ok(())
    }

    #[test]
    fn promise_jobs_from_a_callback_run_before_the_next_callback() -> TestResult {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var order = [];
             requestAnimationFrame(function () {
               order.push('frame');
               Promise.resolve().then(function () { order.push('job'); });
             });
             requestAnimationFrame(function () { order.push('frame2'); });",
        )?;
        assert_eq!(realm.run_animation_frames(1.0)?, 2);
        assert_eq!(eval(&mut realm, "order.join(',')")?, "frame,job,frame2");
        Ok(())
    }

    #[test]
    fn the_callback_registry_survives_collection_between_evaluations() -> TestResult {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var called = 0;
             requestAnimationFrame(function () { called += 1; });",
        )?;
        realm.collect_major()?;
        realm.collect_minor()?;
        assert_eq!(realm.run_animation_frames(1.0)?, 1);
        assert_eq!(eval(&mut realm, "called")?, "1");
        Ok(())
    }

    #[test]
    fn the_callback_registry_survives_a_snapshot_round_trip() -> TestResult {
        let mut saved = realm()?;
        eval(
            &mut saved,
            "var called = 0;
             requestAnimationFrame(function () { called += 1; });",
        )?;
        let snapshot = saved.snapshot()?;
        let mut fresh = realm()?;
        fresh.restore(&snapshot)?;
        assert_eq!(fresh.run_animation_frames(1.0)?, 1);
        assert_eq!(eval(&mut fresh, "called")?, "1");
        Ok(())
    }

    #[test]
    fn request_and_cancel_enforce_the_web_idl_arguments() -> TestResult {
        let mut realm = realm()?;
        assert_eq!(
            type_error(&mut realm, "requestAnimationFrame()")?,
            "TypeError"
        );
        assert_eq!(
            type_error(&mut realm, "requestAnimationFrame(1)")?,
            "TypeError"
        );
        assert_eq!(
            type_error(&mut realm, "requestAnimationFrame({})")?,
            "TypeError"
        );
        assert_eq!(
            type_error(&mut realm, "cancelAnimationFrame()")?,
            "TypeError"
        );
        // A missing global is not the shape of this failure: the surface exists
        // before a document is installed.
        assert_eq!(
            eval(&mut realm, "typeof requestAnimationFrame")?,
            "function"
        );
        assert_eq!(eval(&mut realm, "typeof cancelAnimationFrame")?, "function");
        Ok(())
    }
}
