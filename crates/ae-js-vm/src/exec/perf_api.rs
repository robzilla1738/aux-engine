//! `queueMicrotask` and the `performance` interface.
//!
//! Spec: WHATWG HTML §8.1.5.3 (microtask queuing — `queueMicrotask(callback)`)
//! and §8.6 (`Performance`, `Performance.now()`, `Performance.timeOrigin`).
//!
//! The realm already owns one FIFO microtask checkpoint (ECMA-262 §27.2 jobs);
//! a `queueMicrotask` callback is a third [`Microtask`] shape in that same
//! queue, so ordering against promise reactions is the specified one. The clock
//! is host state that never enters the heap: [`PerformanceClock`] pairs the
//! wall-clock `timeOrigin` with a monotonic millisecond source, and an embedder
//! can replace both through `Realm::set_performance_clock` so elapsed time is
//! reproducible in conformance runs.

use std::sync::Arc;

use super::{Fail, Interp, Microtask, Val, fail_gc};
use crate::cell::JsCell;
use crate::native::{PERF_LAST_ERROR_ROOT, PERF_OBJECT_ROOT, PERF_TIMING_ROOT};

/// First native id owned by this module. Ids stay stable across snapshots, so
/// the base is append-only and far away from every other subsystem's range.
/// The 30_000 block is reserved for the WebAssembly JS API, so this module
/// sits in the 2600 block of the DOM/platform range.
pub(crate) const N_PERF_BASE: u32 = 2600;
/// `queueMicrotask(callback)` (HTML §8.1.5.3).
pub(crate) const N_QUEUE_MICROTASK: u32 = N_PERF_BASE;
/// `Performance` interface object (HTML §8.6): it has no constructor.
pub(crate) const N_PERF_CONSTRUCT: u32 = N_PERF_BASE + 1;
/// `Performance.prototype.now()` (HTML §8.6).
pub(crate) const N_PERF_NOW: u32 = N_PERF_BASE + 2;
/// `get Performance.prototype.timeOrigin` (HTML §8.6).
pub(crate) const N_PERF_TIME_ORIGIN: u32 = N_PERF_BASE + 3;
/// `reportError(e)` (HTML §8.1.7.3).
pub(crate) const N_REPORT_ERROR: u32 = N_PERF_BASE + 4;
/// `get Performance.prototype.timing` (Navigation Timing 1 §4.2, legacy).
pub(crate) const N_PERF_TIMING: u32 = N_PERF_BASE + 5;
/// `PerformanceTiming` interface object (no constructor).
pub(crate) const N_PERF_TIMING_CONSTRUCT: u32 = N_PERF_BASE + 6;
/// `PerformanceTiming.prototype.toJSON()`.
pub(crate) const N_PERF_TIMING_TO_JSON: u32 = N_PERF_BASE + 7;
/// `Performance.prototype.getEntries` / `getEntriesByType` / `getEntriesByName`.
pub(crate) const N_PERF_GET_ENTRIES: u32 = N_PERF_BASE + 8;
/// `Performance.prototype.mark` / `measure` / `clearMarks` / `clearMeasures`.
pub(crate) const N_PERF_NOOP: u32 = N_PERF_BASE + 9;
const N_PERF_END: u32 = N_PERF_BASE + 10;

pub(crate) const TIMING_FIELDS: &[&str] = &[
    "navigationStart",
    "unloadEventStart",
    "unloadEventEnd",
    "redirectStart",
    "redirectEnd",
    "fetchStart",
    "domainLookupStart",
    "domainLookupEnd",
    "connectStart",
    "connectEnd",
    "secureConnectionStart",
    "requestStart",
    "responseStart",
    "responseEnd",
    "domLoading",
    "domInteractive",
    "domContentLoadedEventStart",
    "domContentLoadedEventEnd",
    "domComplete",
    "loadEventStart",
    "loadEventEnd",
];

/// Whether `id` is dispatched by [`call`].
pub(crate) fn owns(id: u32) -> bool {
    (N_PERF_BASE..N_PERF_END).contains(&id)
}

/// Dispatches a `queueMicrotask`/`performance`/`reportError` native.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    _construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_QUEUE_MICROTASK => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            queue_microtask(vm, arg(0))
        }
        N_REPORT_ERROR => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            report_error(vm, args)
        }
        // HTML §8.6: `Performance` exposes no constructor, so both the call
        // and the construct form are the Web IDL "Illegal constructor" throw.
        N_PERF_CONSTRUCT | N_PERF_TIMING_CONSTRUCT => Err(vm.type_error("Illegal constructor")),
        N_PERF_NOW => {
            performance_receiver(vm, this)?;
            Ok(Val::number(vm.performance.now_ms()))
        }
        N_PERF_TIME_ORIGIN => {
            performance_receiver(vm, this)?;
            Ok(Val::number(vm.performance.time_origin_ms()))
        }
        N_PERF_TIMING => {
            performance_receiver(vm, this)?;
            performance_timing_object(vm)
        }
        N_PERF_TIMING_TO_JSON => {
            let timing = performance_timing_receiver(vm, this)?;
            let out = vm.new_object()?;
            for &field in TIMING_FIELDS {
                let value = vm.get_str(timing, field)?;
                vm.set_str(out, field, value, false)?;
            }
            Ok(out)
        }
        N_PERF_GET_ENTRIES => {
            performance_receiver(vm, this)?;
            vm.new_array()
        }
        N_PERF_NOOP => {
            performance_receiver(vm, this)?;
            Ok(Val::undef())
        }
        _ => Err(super::host("unknown queueMicrotask/performance native id")),
    }
}

fn performance_timing_object<'gc>(vm: &mut Interp<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let timing = vm
        .scope
        .handle_from_named_root::<JsCell>(PERF_TIMING_ROOT)
        .map_err(fail_gc)?;
    let timing_val = Val::from_cell(timing);
    let origin = vm.performance.time_origin_ms().round().max(0.0);
    for &field in TIMING_FIELDS {
        vm.set_str(timing_val, field, Val::number(origin), false)?;
    }
    Ok(timing_val)
}

fn performance_timing_receiver<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let timing = vm
        .scope
        .handle_from_named_root::<JsCell>(PERF_TIMING_ROOT)
        .map_err(fail_gc)?;
    if this.same_object(Val::from_cell(timing)) {
        return Ok(this);
    }
    Err(vm.type_error("Illegal invocation"))
}

/// `reportError(e)` (HTML §8.1.7.3).
fn report_error<'gc>(vm: &mut Interp<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(&error) = args.first() else {
        return Err(vm.type_error("1 argument required, but only 0 present"));
    };
    vm.with_native_roots(|vm| {
        let error_root = vm.root_native(error);
        let uncanceled = vm.dom_report_error(error_root.get(vm))?;
        if uncanceled {
            let text = vm.console_format(&[error_root.get(vm)])?;
            vm.console_emit(super::ConsoleLevel::Error, text);
        }
        Ok(Val::undef())
    })
}

/// `queueMicrotask(callback)` (HTML §8.1.5.3).
///
/// Step 1 is the only synchronous failure: a non-callable callback throws a
/// `TypeError`. The callback itself runs at the next microtask checkpoint with
/// no arguments, through [`Microtask::Callback`].
fn queue_microtask<'gc>(vm: &mut Interp<'gc>, callback: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_callable(callback)? {
        return Err(vm.type_error("The callback provided as parameter 1 is not a function."));
    }
    vm.microtasks.push_back(Microtask::Callback { callback });
    Ok(Val::undef())
}

/// Web IDL §3.7 brand check: `now`/`timeOrigin` exist only on the realm's one
/// `performance` object. The VM has no separate internal slot for the object,
/// so identity with the hidden root is the brand.
fn performance_receiver<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<(), Fail<'gc>> {
    let object = vm
        .scope
        .handle_from_named_root::<JsCell>(PERF_OBJECT_ROOT)
        .map_err(fail_gc)?;
    if this.same_object(Val::from_cell(object)) {
        return Ok(());
    }
    Err(vm.type_error("Illegal invocation"))
}

impl<'gc> Interp<'gc> {
    /// Retains a `queueMicrotask` callback exception as data, so the rest of
    /// the checkpoint still runs.
    ///
    /// The realm has no global `error` event handler in this tier, so the most
    /// recent value is kept at `web.perf.lastError[0]` — the same choice DOM
    /// listener dispatch makes for its own uncaught values (see
    /// `dom_record_listener_error`).
    pub(super) fn perf_record_microtask_error(&mut self, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let rooted = vm.root_native(value);
            let root = vm
                .scope
                .handle_from_named_root::<JsCell>(PERF_LAST_ERROR_ROOT)
                .map_err(fail_gc)?;
            vm.set_str(Val::from_cell(root), "0", rooted.get(vm), true)?;
            let _ = vm.dom_report_error(rooted.get(vm))?;
            Ok(())
        })
    }
}

/// The host clock behind `performance.now()` and `performance.timeOrigin`.
///
/// `timeOrigin` is a wall-clock Unix epoch millisecond instant fixed when the
/// browsing context starts; `now()` is monotonic milliseconds elapsed since
/// that instant (HTML §8.6). Cloning shares the source, so the realm's clock
/// survives the per-eval interpreter rebuild unchanged.
#[derive(Clone)]
pub(crate) struct PerformanceClock {
    time_origin_ms: f64,
    source: ClockSource,
}

#[derive(Clone)]
enum ClockSource {
    /// Milliseconds on the process monotonic clock captured at realm creation.
    Process { started: std::time::Instant },
    /// Host-supplied monotonic millisecond source.
    Host(Arc<dyn Fn() -> f64 + Send + Sync>),
}

impl PerformanceClock {
    /// The default clock: the process clock, with `timeOrigin` at realm
    /// creation. `timeOrigin + now()` therefore tracks the wall clock, as it
    /// does in a browser.
    pub(crate) fn process() -> Self {
        let time_origin_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_secs_f64() * 1_000.0);
        Self {
            time_origin_ms,
            source: ClockSource::Process {
                started: std::time::Instant::now(),
            },
        }
    }

    /// A host clock. `now_ms` must be monotonic; the realm clamps nothing and
    /// reports the source verbatim so a virtual clock stays exact.
    pub(crate) fn host(time_origin_ms: f64, now_ms: Arc<dyn Fn() -> f64 + Send + Sync>) -> Self {
        Self {
            time_origin_ms,
            source: ClockSource::Host(now_ms),
        }
    }

    fn time_origin_ms(&self) -> f64 {
        self.time_origin_ms
    }

    pub(crate) fn now_ms(&self) -> f64 {
        match &self.source {
            ClockSource::Process { started } => started.elapsed().as_secs_f64() * 1_000.0,
            ClockSource::Host(now_ms) => now_ms(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use crate::{Realm, VmError, test_config};

    fn realm() -> Result<Realm, VmError> {
        Realm::with_config(test_config())
    }

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    #[test]
    fn queue_microtask_runs_in_the_realm_checkpoint_in_fifo_order() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: HTML §8.1.5.3 and ECMA-262 §27.2.2. Jobs queued while a job
        // runs join the same checkpoint, behind everything already queued.
        assert_eq!(
            eval(
                &mut realm,
                "typeof queueMicrotask === 'function' && queueMicrotask.length === 1",
            )?,
            "true"
        );
        eval(
            &mut realm,
            "var log = []; \
             queueMicrotask(function () { log.push('m1'); queueMicrotask(function () { log.push('m4'); }); }); \
             Promise.resolve().then(function () { log.push('p2'); }); \
             queueMicrotask(function () { log.push('m3'); });",
        )?;
        // The eval's own checkpoint has drained by the time it returns, and
        // the callback queued inside `m1` ran behind everything queued before it.
        assert_eq!(eval(&mut realm, "log.join(',')")?, "m1,p2,m3,m4");
        Ok(())
    }

    #[test]
    fn queue_microtask_invokes_the_callback_with_no_arguments() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: HTML §8.1.5.3 step 2 — invoke with no arguments and an
        // undefined this, which a strict callback observes unevaluated.
        eval(
            &mut realm,
            "var seen = ''; \
             queueMicrotask(function () { 'use strict'; seen = arguments.length + ':' + String(this); });",
        )?;
        assert_eq!(eval(&mut realm, "seen")?, "0:undefined");
        Ok(())
    }

    #[test]
    fn queue_microtask_rejects_a_non_callable_callback() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: HTML §8.1.5.3 step 1 — the TypeError is synchronous.
        assert_eq!(
            eval(
                &mut realm,
                "var failure = ''; \
                 try { queueMicrotask(1); } catch (error) { failure = error.name; } \
                 failure",
            )?,
            "TypeError"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var objectFailure = ''; \
                 try { queueMicrotask({ handleEvent: function () {} }); } catch (error) { objectFailure = error.name; } \
                 objectFailure",
            )?,
            "TypeError"
        );
        Ok(())
    }

    #[test]
    fn a_throwing_microtask_does_not_stop_the_checkpoint() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: HTML §8.1.5.3 report-the-exception step. The tier has no global
        // error handler, so the value is retained at web.perf.lastError[0] and
        // the remaining jobs still run.
        eval(
            &mut realm,
            "var ran = []; \
             queueMicrotask(function () { throw new Error('boom'); }); \
             queueMicrotask(function () { ran.push('after'); });",
        )?;
        assert_eq!(eval(&mut realm, "ran.join(',')")?, "after");
        Ok(())
    }

    #[test]
    fn performance_exposes_now_and_time_origin() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: HTML §8.6 — `performance` is a single `Performance` object.
        assert_eq!(
            eval(
                &mut realm,
                "typeof performance === 'object' && \
                 performance instanceof Performance && \
                 Object.getPrototypeOf(performance) === Performance.prototype && \
                 typeof performance.now === 'function' && \
                 performance.now.length === 0 && \
                 typeof Performance === 'function' && \
                 Performance.length === 0 && \
                 Object.prototype.toString.call(performance) === '[object Performance]'",
            )?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "typeof performance.timeOrigin === 'number' && \
                 isFinite(performance.timeOrigin) && \
                 performance.timeOrigin > 0 && \
                 typeof performance.now() === 'number' && \
                 performance.now() >= 0",
            )?,
            "true"
        );
        // Monotonic: a later read cannot be smaller than an earlier one.
        assert_eq!(
            eval(
                &mut realm,
                "var first = performance.now(); \
                 var second = performance.now(); \
                 second >= first",
            )?,
            "true"
        );
        // `[SameObject]`: every eval sees the one rooted object.
        eval(&mut realm, "var held = performance;")?;
        assert_eq!(
            eval(
                &mut realm,
                "held === performance && held.now === performance.now",
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn performance_has_no_constructor_and_rejects_foreign_receivers() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: HTML §8.6 defines an interface with no constructor.
        assert_eq!(
            eval(
                &mut realm,
                "var constructed = ''; \
                 try { new Performance(); } catch (error) { constructed = error.name; } \
                 var called = ''; \
                 try { Performance(); } catch (error) { called = error.name; } \
                 constructed + ',' + called",
            )?,
            "TypeError,TypeError"
        );
        // Web IDL §3.7 brand check: the methods belong to the one object.
        assert_eq!(
            eval(
                &mut realm,
                "var brand = ''; \
                 try { Performance.prototype.now.call({}); } catch (error) { brand = error.name; } \
                 var origin = ''; \
                 try { Object.getOwnPropertyDescriptor(Performance.prototype, 'timeOrigin').get.call({}); } \
                 catch (error) { origin = error.name; } \
                 brand + ',' + origin",
            )?,
            "TypeError,TypeError"
        );
        Ok(())
    }

    #[test]
    fn performance_reads_the_host_clock_exactly() -> Result<(), VmError> {
        let mut realm = realm()?;
        // A virtual clock keeps DOMHighResTimeStamps reproducible for
        // conformance runs; each read advances it by a fixed 5 ms step.
        let ticks = Arc::new(AtomicU32::new(0));
        let source = Arc::clone(&ticks);
        realm.set_performance_clock(1_700_000_000_000.0, move || {
            // The first read reports 5, then 10, … in whole milliseconds.
            f64::from(source.fetch_add(5, Ordering::SeqCst) + 5)
        });
        assert_eq!(eval(&mut realm, "performance.timeOrigin")?, "1700000000000");
        assert_eq!(eval(&mut realm, "performance.now()")?, "5");
        assert_eq!(eval(&mut realm, "performance.now()")?, "10");
        // The host clock survives the per-eval interpreter rebuild.
        assert_eq!(eval(&mut realm, "performance.timeOrigin")?, "1700000000000");
        assert_eq!(eval(&mut realm, "performance.now()")?, "15");
        Ok(())
    }

    #[test]
    fn report_error_logs_value_when_not_canceled() -> Result<(), VmError> {
        use std::cell::RefCell;
        use std::rc::Rc;

        struct ErrorSink(Rc<RefCell<Vec<String>>>);
        impl crate::ConsoleHost for ErrorSink {
            fn write(&mut self, record: crate::ConsoleRecord) {
                self.0.borrow_mut().push(record.text);
            }
            fn now_ms(&mut self) -> f64 {
                0.0
            }
        }

        let mut realm = realm()?;
        let captured = Rc::new(RefCell::new(Vec::new()));
        realm.install_console(Box::new(ErrorSink(Rc::clone(&captured))));
        let res = eval(
            &mut realm,
            "reportError(new TypeError('boom')); typeof reportError",
        )?;
        assert_eq!(res, "function");
        let errors = captured.borrow();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("boom"), "{errors:?}");
        Ok(())
    }

    #[test]
    fn performance_timing_and_entries_match_spec_shape() -> Result<(), VmError> {
        let mut realm = realm()?;
        realm.set_performance_clock(1_700_000_000_000.0, || 5.0);
        assert_eq!(
            eval(
                &mut realm,
                "typeof performance.timing === 'object' && \
                 performance.timing === performance.timing && \
                 performance.timing instanceof PerformanceTiming && \
                 performance.timing.navigationStart === 1700000000000 && \
                 performance.timing.responseStart === 1700000000000 && \
                 performance.timing.toJSON().responseStart === 1700000000000 && \
                 Array.isArray(performance.getEntries()) && \
                 performance.getEntriesByType('navigation').length === 0",
            )?,
            "true"
        );
        // Script completion value must survive microtask checkpoint execution.
        assert_eq!(
            eval(
                &mut realm,
                "(function () { queueMicrotask(function () { return Promise.resolve(99); }); return 'kept'; })()",
            )?,
            "kept"
        );
        Ok(())
    }
}
