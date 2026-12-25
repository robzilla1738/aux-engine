//! `setTimeout`/`setInterval` and the deterministic timer queue.
//!
//! Spec: WHATWG HTML §8.6 (`WindowOrWorkerGlobalScope` timers) and §8.6.1
//! ("run steps after a timeout"), with §8.4 (event loop) task ordering. The
//! host owns the clock and calls [`crate::Realm::run_due_timers`]; nothing in
//! this module reads the wall clock, so a pump with a fixed `now_ms` is
//! reproducible.
//!
//! The queue is one rooted array on the heap (`web.timers`), so it survives the
//! per-evaluation interpreter epoch and a realm snapshot exactly as the event
//! listener registry does. Element `i` is a timer record object with the fields
//! `id`, `callback`, `args`, `deadline`, and `interval`; the array also carries
//! the named properties `now` (the last clock value the host pumped) and `next`
//! (the next id to hand out). Ids start at 1 and are never reused.
//!
//! Deadlines are absolute host milliseconds. A one-shot timer is removed
//! before its callback runs; a repeating timer keeps its index and its deadline
//! moves forward by its interval, which is clamped to at least 1 ms so a
//! zero-delay interval cannot fire forever inside one pump. A callback that
//! calls `clearTimeout`/`clearInterval` on its own id removes the record, and
//! the reschedule step checks the record is still at its index.
//!
//! A callback's uncaught exception is data, not an abort: the pump records it
//! in [`TimerOutcome::errors`] and continues with the rest of the due queue,
//! matching a browser reporting the exception without unwinding the event
//! loop. A host failure (a GC error) still aborts the pump.
//!
//! String timer handlers (the Web IDL legacy `TimerHandler` union) are not
//! supported because this VM has no global-handler compilation path; a
//! non-callable handler is a `TypeError` exactly as the union's callable
//! branch requires.

use super::exec_run::fail_gc;
use super::{CallMode, Fail, Interp, PKey, Val, host};
use crate::cell::{JsCell, KIND_ORDINARY};
use crate::native::TIMER_REGISTRY_ROOT;
use crate::value;

/// Property on the hidden timer registry holding the `requestIdleCallback` queue.
pub(crate) const IDLE_QUEUE_KEY: &str = "idle";
/// Property on the hidden timer registry holding `IdleDeadline.prototype`.
pub(crate) const IDLE_PROTO_KEY: &str = "idleProto";
/// Hidden internal slot on `IdleDeadline` instances (`didTimeout`).
const IDLE_DEADLINE_DID_TIMEOUT: &str = "\0idle.didTimeout";
/// Hidden internal slot on `IdleDeadline` instances (monotonic end time in ms).
const IDLE_DEADLINE_END_MS: &str = "\0idle.endMs";
/// Spec: W3C Cooperative Scheduling of Background Tasks §5.2 — cap idle period
/// `timeRemaining()` at 50 ms so background work stays responsive.
const IDLE_PERIOD_MAX_MS: f64 = 50.0;

/// Timer callbacks one clock pump may run before it stops. A chain of
/// zero-delay timers that keeps scheduling more is a test bug; the bound makes
/// it one visible outcome instead of a hang.
pub(crate) const TIMER_PUMP_LIMIT: usize = 10_000;

/// Outcome of one clock pump.
///
/// `fired` counts callbacks that were invoked, including repeating timers. Each
/// entry of `errors` is the display text of an uncaught callback exception
/// (`"TypeError: boom"`), in firing order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TimerOutcome {
    /// Timer callbacks invoked by this pump.
    pub fired: usize,
    /// Uncaught callback exceptions, in firing order.
    pub errors: Vec<String>,
}

/// Whether an idle callback record's optional timeout has expired on either the
/// virtual timer clock (`now`) or the high-resolution clock (`perf_now`).
#[allow(clippy::cast_precision_loss)]
fn idle_timeout_expired(timeout_deadline: f64, timeout_perf: f64, now: i64, perf_now: f64) -> bool {
    (timeout_deadline >= 0.0 && (now as f64) >= timeout_deadline)
        || (timeout_perf.is_finite() && timeout_perf >= 0.0 && perf_now >= timeout_perf)
}

/// Web IDL signed 32-bit `long` conversion for a timer delay, clamped to a
/// non-negative millisecond count (WHATWG HTML §8.6.1, ECMA-262 §7.1.6).
fn delay_ms(number: f64) -> i64 {
    i64::from(value::to_int32(number)).max(0)
}

/// A stored millisecond value as a host integer, saturated at both ends.
fn ms(number: f64) -> i64 {
    if number.is_nan() {
        return 0;
    }
    #[allow(clippy::cast_possible_truncation)]
    let value = number as i64;
    value
}

/// The timer id argument of `clearTimeout`/`clearInterval`: any numeric value
/// is compared by identity against the stored ids, so a non-numeric argument
/// simply matches nothing.
fn id_arg(number: f64) -> f64 {
    if number.is_finite() {
        number.trunc()
    } else {
        f64::NAN
    }
}

impl<'gc> Interp<'gc> {
    /// The rooted timer queue.
    fn timer_registry(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self
            .scope
            .handle_from_named_root::<JsCell>(TIMER_REGISTRY_ROOT)
            .map_err(fail_gc)?;
        Ok(Val::from_cell(cell))
    }

    fn timer_number(&mut self, record: Val<'gc>, name: &str) -> Result<f64, Fail<'gc>> {
        let value = self.get_str(record, name)?;
        self.number_of(value)
    }

    fn timer_set_number(
        &mut self,
        record: Val<'gc>,
        name: &str,
        number: f64,
    ) -> Result<(), Fail<'gc>> {
        self.set_str(record, name, Val::number(number), true)
    }

    /// Number of record slots in the queue, read from the array `length`.
    fn timer_len(&mut self, registry: Val<'gc>) -> Result<usize, Fail<'gc>> {
        let value = self.get_str(registry, "length")?;
        let length = self.to_index(value)?;
        Ok(usize::try_from(length).unwrap_or(usize::MAX))
    }

    /// `setTimeout(handler, timeout, ...arguments)` and
    /// `setInterval(...)`. Returns the new id as a number.
    ///
    /// Spec: WHATWG HTML §8.6.2. The `timeout` is a Web IDL `long`; the handler
    /// runs with the realm's global object as `this` and the extra arguments as
    /// its arguments.
    pub(crate) fn timer_schedule(
        &mut self,
        callback: Val<'gc>,
        delay: Val<'gc>,
        extra: &[Val<'gc>],
        repeat: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let callback = if self.is_callable(callback)? {
            callback
        } else if !self.code_policy.eval {
            // Spec: WHATWG HTML §8.6.2 step 9.6: a blocked string handler
            // schedules nothing and does not throw.
            return Ok(Val::number(0.0));
        } else {
            // TimerHandler is `(DOMString or Function)`: a string is compiled
            // as a classic script body (WHATWG HTML §8.6.2).
            let source = self.to_string(callback)?;
            let source_val = self.new_string(&source)?;
            self.create_dynamic_function(
                &[source_val],
                false,
                false,
                Val::undef(),
                Val::undef(),
                false,
            )?
        };
        // `ToNumber(delay)` runs page script when `delay` is an object with a
        // `valueOf`/`toString`, and a safepoint inside it relocates the nursery.
        // The native argument slice the dispatcher handed us is a copy, so every
        // value still needed after the conversion is published as a native root
        // first and read back through the pin.
        self.with_native_roots(|vm| {
            let callback = vm.root_native(callback);
            let extra: Vec<_> = extra.iter().map(|value| vm.root_native(*value)).collect();
            let number = vm.to_number(delay)?;
            let requested = delay_ms(number);
            // Spec: WHATWG HTML §8.6.1 steps 10–11 ("timer initialization steps"):
            // increment the nesting level from the currently executing timer; if
            // the resulting nesting level is greater than 5 and timeout is less
            // than 4 ms, clamp timeout to 4 ms so recursive zero-delay timers
            // yield instead of starving the event loop at a single timestamp.
            let nesting = vm.timer_nesting.saturating_add(1);
            let effective_delay = if nesting > 5 && requested < 4 {
                4
            } else {
                requested
            };
            // A repeating timer's interval never drops below 1 ms (or 4 ms once
            // nested past 5): a zero-delay interval would otherwise fire forever
            // inside one pump.
            let interval = if repeat { effective_delay.max(1) } else { 0 };
            let extra_vals: Vec<Val<'gc>> = extra.iter().map(|root| root.get(vm)).collect();
            vm.enqueue_task_record(
                callback.get(vm),
                &extra_vals,
                effective_delay,
                interval,
                nesting,
            )
        })
    }

    /// Queues a non-timer event-loop task (e.g. `MessagePort.postMessage`,
    /// `window.postMessage`, async `XMLHttpRequest` delivery) at the current
    /// host timestamp without incrementing `timer_nesting` or applying the
    /// WHATWG HTML §8.6.1 4 ms nested-timer clamp.
    ///
    /// Spec: WHATWG HTML §8.1.7.2 ("queue a task"), §9.3.3 (`MessagePort`),
    /// §9.4.3 (`window.postMessage`). The 4 ms clamp applies solely to timer
    /// initialization steps (§8.6.1 step 11), not to message-port or
    /// networking task sources.
    pub(crate) fn queue_event_loop_task(
        &mut self,
        callback: Val<'gc>,
        extra: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_callable(callback)? {
            return Err(self.type_error("parameter 1 is not of type 'Function'"));
        }
        self.enqueue_task_record(callback, extra, 0, 0, 0)
    }

    /// [`Self::queue_event_loop_task`] that becomes due `delay_ms` from now,
    /// so that other tasks and rendering run first.
    pub(crate) fn queue_event_loop_task_after(
        &mut self,
        callback: Val<'gc>,
        delay_ms: i64,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let queued = self.script_tasks;
        let id = self.enqueue_task_record(callback, &[], delay_ms, 0, 0);
        self.script_tasks = queued;
        id
    }

    fn enqueue_task_record(
        &mut self,
        callback: Val<'gc>,
        extra: &[Val<'gc>],
        effective_delay: i64,
        interval: i64,
        nesting: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.script_tasks += 1;
        self.with_native_roots(|vm| {
            let callback = vm.root_native(callback);
            let extra: Vec<_> = extra.iter().map(|value| vm.root_native(*value)).collect();
            let registry = vm.timer_registry()?;
            let registry = vm.root_native(registry);
            let now = ms(vm.timer_number(registry.get(vm), "now")?);
            let next = vm.timer_number(registry.get(vm), "next")?;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let id = if next.is_finite() && next >= 1.0 {
                next as u64
            } else {
                1
            };
            let deadline = now.saturating_add(effective_delay);
            let args = vm.new_array()?;
            let args = vm.root_native(args);
            for (index, value) in extra.iter().enumerate() {
                vm.set_str(args.get(vm), &index.to_string(), value.get(vm), true)?;
            }
            let record = vm.new_object()?;
            let record = vm.root_native(record);
            #[allow(clippy::cast_precision_loss)]
            vm.timer_set_number(record.get(vm), "id", id as f64)?;
            vm.set_str(record.get(vm), "callback", callback.get(vm), true)?;
            vm.set_str(record.get(vm), "args", args.get(vm), true)?;
            #[allow(clippy::cast_precision_loss)]
            vm.timer_set_number(record.get(vm), "deadline", deadline as f64)?;
            #[allow(clippy::cast_precision_loss)]
            vm.timer_set_number(record.get(vm), "interval", interval as f64)?;
            vm.timer_set_number(record.get(vm), "nesting", f64::from(nesting))?;
            // Reuse the first cleared slot so long-lived timer queues stay O(live).
            let length = vm.timer_len(registry.get(vm))?;
            let mut target_index = length;
            for slot in 0..length {
                let existing = vm.get_str(registry.get(vm), &slot.to_string())?;
                if existing.cell.is_none() {
                    target_index = slot;
                    break;
                }
            }
            vm.set_str(
                registry.get(vm),
                &target_index.to_string(),
                record.get(vm),
                true,
            )?;
            #[allow(clippy::cast_precision_loss)]
            vm.timer_set_number(registry.get(vm), "next", (id + 1) as f64)?;
            #[allow(clippy::cast_precision_loss)]
            Ok(Val::number(id as f64))
        })
    }

    /// `clearTimeout(id)` / `clearInterval(id)`.
    ///
    /// Spec: WHATWG HTML §8.6.3: both clear the same timer map, so this is one
    /// implementation for both globals. Clearing an unknown or already fired id
    /// is a no-op.
    pub(crate) fn timer_clear(
        &mut self,
        id: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let number = self.to_number(id)?;
        let wanted = id_arg(number);
        let registry = self.timer_registry()?;
        let length = self.timer_len(registry)?;
        for index in 0..length {
            let record = self.get_str(registry, &index.to_string())?;
            if record.cell.is_none() {
                continue;
            }
            let stored = self.timer_number(record, "id")?;
            if stored == wanted {
                self.set_str(registry, &index.to_string(), Val::undef(), true)?;
                break;
            }
        }
        Ok(Val::undef())
    }

    /// `Window.requestIdleCallback(callback, options?)`.
    ///
    /// Spec: W3C Cooperative Scheduling of Background Tasks §4.1.
    /// Queues `callback` to run when the event loop finishes due timers for the
    /// current turn (or when `options.timeout` expires), returning a positive
    /// monotonic `unsigned long` handle.
    pub(crate) fn idle_request(
        &mut self,
        callback: Val<'gc>,
        options: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !self.is_callable(callback)? {
            return Err(self.type_error("parameter 1 is not of type 'IdleRequestCallback'"));
        }
        self.with_native_roots(|vm| {
            let callback = vm.root_native(callback);
            let options = vm.root_native(options);
            let mut timeout_ms: Option<u32> = None;
            if arg_count >= 2 && !vm.is_undefined(options.get(vm)) && !vm.is_null(options.get(vm)) {
                if !vm.is_object(options.get(vm))? {
                    return Err(vm.type_error("parameter 2 is not of type 'IdleRequestOptions'"));
                }
                let raw_timeout = vm.get_str(options.get(vm), "timeout")?;
                if !vm.is_undefined(raw_timeout) {
                    let converted = value::to_uint32(vm.to_number(raw_timeout)?);
                    if converted > 0 {
                        timeout_ms = Some(converted);
                    }
                }
            }
            let registry = vm.timer_registry()?;
            let registry = vm.root_native(registry);
            let idle_queue = vm.get_str(registry.get(vm), IDLE_QUEUE_KEY)?;
            let idle_queue = vm.root_native(idle_queue);
            let now = ms(vm.timer_number(registry.get(vm), "now")?);
            let next = vm.timer_number(idle_queue.get(vm), "next")?;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let id = if next.is_finite() && next >= 1.0 {
                next as u64
            } else {
                1
            };
            #[allow(clippy::cast_precision_loss)]
            let (timeout_deadline, timeout_perf) = match timeout_ms {
                Some(t) => (
                    now.saturating_add(i64::from(t)) as f64,
                    vm.performance.now_ms() + f64::from(t),
                ),
                None => (-1.0, -1.0),
            };
            let record = vm.new_object()?;
            let record = vm.root_native(record);
            #[allow(clippy::cast_precision_loss)]
            vm.timer_set_number(record.get(vm), "id", id as f64)?;
            vm.set_str(record.get(vm), "callback", callback.get(vm), true)?;
            vm.timer_set_number(record.get(vm), "timeout", timeout_deadline)?;
            vm.timer_set_number(record.get(vm), "timeoutPerf", timeout_perf)?;
            let length = vm.timer_len(idle_queue.get(vm))?;
            let mut target_index = length;
            for slot in 0..length {
                let existing = vm.get_str(idle_queue.get(vm), &slot.to_string())?;
                if existing.cell.is_none() {
                    target_index = slot;
                    break;
                }
            }
            vm.set_str(
                idle_queue.get(vm),
                &target_index.to_string(),
                record.get(vm),
                true,
            )?;
            #[allow(clippy::cast_precision_loss)]
            vm.timer_set_number(idle_queue.get(vm), "next", (id + 1) as f64)?;
            #[allow(clippy::cast_precision_loss)]
            Ok(Val::number(id as f64))
        })
    }

    /// `Window.cancelIdleCallback(handle)`.
    ///
    /// Spec: W3C Cooperative Scheduling of Background Tasks §4.2.
    pub(crate) fn idle_cancel(
        &mut self,
        handle: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let wanted = f64::from(value::to_uint32(self.to_number(handle)?));
        let registry = self.timer_registry()?;
        let idle_queue = self.get_str(registry, IDLE_QUEUE_KEY)?;
        if idle_queue.cell.is_none() {
            return Ok(Val::undef());
        }
        let length = self.timer_len(idle_queue)?;
        for index in 0..length {
            let record = self.get_str(idle_queue, &index.to_string())?;
            if record.cell.is_none() {
                continue;
            }
            if self.timer_number(record, "id")? == wanted {
                self.set_str(idle_queue, &index.to_string(), Val::undef(), true)?;
                break;
            }
        }
        Ok(Val::undef())
    }

    /// `IdleDeadline.prototype.didTimeout` getter.
    ///
    /// Spec: W3C Cooperative Scheduling of Background Tasks §5.1.
    pub(crate) fn idle_deadline_did_timeout(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if this.cell.is_none() {
            return Err(self.type_error("Illegal invocation"));
        }
        let flag = self.get_str(this, IDLE_DEADLINE_DID_TIMEOUT)?;
        if self.is_undefined(flag) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(Val::bool(self.to_boolean(flag)?))
    }

    /// `IdleDeadline.prototype.timeRemaining()`.
    ///
    /// Spec: W3C Cooperative Scheduling of Background Tasks §5.2.
    /// Returns `0` when `didTimeout` is true or the idle period deadline has
    /// passed; otherwise returns the remaining milliseconds clamped to `50`.
    pub(crate) fn idle_deadline_time_remaining(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if this.cell.is_none() {
            return Err(self.type_error("Illegal invocation"));
        }
        let flag = self.get_str(this, IDLE_DEADLINE_DID_TIMEOUT)?;
        if self.is_undefined(flag) {
            return Err(self.type_error("Illegal invocation"));
        }
        if self.to_boolean(flag)? {
            return Ok(Val::number(0.0));
        }
        let end_ms = self.timer_number(this, IDLE_DEADLINE_END_MS)?;
        let mut remaining = (end_ms - self.performance.now_ms()).clamp(0.0, IDLE_PERIOD_MAX_MS);
        if self.has_pending_animation_frames_inner() {
            remaining = remaining.min(1_000.0 / 60.0);
        }
        if let Some(earliest_timer) = self.timers_only_next_deadline()? {
            let registry = self.timer_registry()?;
            #[allow(clippy::cast_precision_loss)]
            let registry_now = ms(self.timer_number(registry, "now")?) as f64;
            #[allow(clippy::cast_precision_loss)]
            let delta = (earliest_timer as f64 - registry_now).max(0.0);
            remaining = remaining.min(delta);
        }
        Ok(Val::number(remaining))
    }

    /// Allocates an `IdleDeadline` instance for one idle callback invocation.
    fn new_idle_deadline(
        &mut self,
        registry: Val<'gc>,
        did_timeout: bool,
        end_ms: f64,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.get_str(registry, IDLE_PROTO_KEY)?;
        let proto_cell = proto
            .cell
            .ok_or_else(|| host("IdleDeadline.prototype is not installed"))?;
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_ORDINARY);
            object.set_proto(token.field(proto_cell));
            object
        })?;
        self.def_val(
            cell,
            &PKey::Str(IDLE_DEADLINE_DID_TIMEOUT.into()),
            Val::bool(did_timeout),
            false,
            false,
            false,
        )?;
        self.def_val(
            cell,
            &PKey::Str(IDLE_DEADLINE_END_MS.into()),
            Val::number(if did_timeout { 0.0 } else { end_ms }),
            false,
            false,
            false,
        )?;
        Ok(Val::from_cell(cell))
    }

    /// Index of the pending idle callback with the smallest `id <= max_id`.
    /// When `expired_only` is `Some((now, perf_now))`, only callbacks whose
    /// timeout option has already expired are eligible.
    fn idle_next_index(
        &mut self,
        idle_queue: Val<'gc>,
        max_id: f64,
        expired_only: Option<(i64, f64)>,
    ) -> Result<Option<usize>, Fail<'gc>> {
        let length = self.timer_len(idle_queue)?;
        let mut best: Option<(usize, f64)> = None;
        for index in 0..length {
            let record = self.get_str(idle_queue, &index.to_string())?;
            if record.cell.is_none() {
                continue;
            }
            let id = self.timer_number(record, "id")?;
            if id > max_id {
                continue;
            }
            if let Some((now, perf_now)) = expired_only {
                let timeout_deadline = self.timer_number(record, "timeout")?;
                let timeout_perf = self.timer_number(record, "timeoutPerf")?;
                if !idle_timeout_expired(timeout_deadline, timeout_perf, now, perf_now) {
                    continue;
                }
            }
            match best {
                Some((_, best_id)) if id >= best_id => {}
                _ => best = Some((index, id)),
            }
        }
        Ok(best.map(|(index, _)| index))
    }

    /// The earliest pending non-idle timer deadline, if any.
    fn timers_only_next_deadline(&mut self) -> Result<Option<i64>, Fail<'gc>> {
        let registry = self.timer_registry()?;
        let length = self.timer_len(registry)?;
        let mut earliest: Option<i64> = None;
        for index in 0..length {
            let record = self.get_str(registry, &index.to_string())?;
            if record.cell.is_none() {
                continue;
            }
            let deadline = ms(self.timer_number(record, "deadline")?);
            earliest = Some(match earliest {
                Some(current) => current.min(deadline),
                None => deadline,
            });
        }
        Ok(earliest)
    }

    /// Whether any queued idle callback's timeout option has already expired.
    fn idle_has_expired_timeout(
        &mut self,
        registry: Val<'gc>,
        now: i64,
    ) -> Result<bool, Fail<'gc>> {
        let idle_queue = self.get_str(registry, IDLE_QUEUE_KEY)?;
        if idle_queue.cell.is_none() {
            return Ok(false);
        }
        let perf_now = self.performance.now_ms();
        let idle_len = self.timer_len(idle_queue)?;
        for index in 0..idle_len {
            let record = self.get_str(idle_queue, &index.to_string())?;
            if record.cell.is_none() {
                continue;
            }
            let timeout_deadline = self.timer_number(record, "timeout")?;
            let timeout_perf = self.timer_number(record, "timeoutPerf")?;
            if idle_timeout_expired(timeout_deadline, timeout_perf, now, perf_now) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Reports a timer or idle callback exception to `Window`'s error handler
    /// and appends its formatted description to `outcome.errors`.
    fn report_callback_error(
        &mut self,
        reason: Val<'gc>,
        outcome: &mut TimerOutcome,
    ) -> Result<(), Fail<'gc>> {
        let rooted = self.root_native(reason);
        let stack_overflow = self.is_stack_overflow_value(rooted.get(self));
        let _ = self.dom_report_error(rooted.get(self))?;
        if stack_overflow {
            self.idb.cut = true;
        }
        let reported = self.fail_to_vm(Fail::Throw(rooted.get(self)));
        outcome.errors.push(reported.to_string());
        Ok(())
    }

    /// The earliest pending deadline, if any.
    pub(crate) fn timers_next_deadline(&mut self) -> Result<Option<i64>, Fail<'gc>> {
        let _ = self.idb_poll();
        let registry = self.timer_registry()?;
        let mut earliest = self.timers_only_next_deadline()?;
        let idle_queue = self.get_str(registry, IDLE_QUEUE_KEY)?;
        if idle_queue.cell.is_some() {
            let now = ms(self.timer_number(registry, "now")?);
            let idle_len = self.timer_len(idle_queue)?;
            for index in 0..idle_len {
                let record = self.get_str(idle_queue, &index.to_string())?;
                if record.cell.is_none() {
                    continue;
                }
                earliest = Some(match earliest {
                    Some(current) => current.min(now),
                    None => now,
                });
                break;
            }
        }
        Ok(earliest)
    }

    /// Runs every timer due at or before `now_ms`, in `(deadline, id)` order.
    ///
    /// The host clock is monotonic for this purpose: a `now_ms` behind the last
    /// pumped value is clamped forward, so the same pump cannot run a timer
    /// twice. A pump at one instant runs each due timer at most once; a late
    /// clock does not replay the ticks a repeating timer skipped, because the
    /// next deadline is derived from the pumped instant. Each callback is
    /// followed by a microtask checkpoint, as one turn of the event loop
    /// requires, and timers that a callback schedules at a deadline the pump
    /// already passed run in the same pump.
    ///
    /// The queue and the record being fired are native locals, and a callback (or
    /// a microtask it queues) can reach a safepoint that relocates the nursery
    /// while the queue is still young. Both are therefore published as native
    /// roots for the whole pump and re-read through the pin after every call.
    pub(crate) fn timer_pump(&mut self, now_ms: i64) -> Result<TimerOutcome, Fail<'gc>> {
        self.idb_poll()?;
        self.with_native_roots(|vm| {
            let registry = vm.timer_registry()?;
            let registry = vm.root_native(registry);
            // One mutable pin for the record under fire: a fresh pin per
            // iteration would leak a resume slot per timer.
            let mut record = vm.native_slot(Val::undef());
            let now = now_ms.max(ms(vm.timer_number(registry.get(vm), "now")?));
            #[allow(clippy::cast_precision_loss)]
            vm.timer_set_number(registry.get(vm), "now", now as f64)?;
            let mut outcome = TimerOutcome::default();
            // Spec: WHATWG HTML §8.1.7.2 — each timer or MessageChannel
            // callback is an independent macrotask. Give each task its own
            // `task_fuel` budget while bounding cumulative instructions across
            // one pump so an infinite zero-delay chain still terminates.
            let task_fuel = vm.fuel;
            let mut pump_fuel_remaining = task_fuel.saturating_mul(4);
            while outcome.fired < TIMER_PUMP_LIMIT {
                if outcome.fired > 0
                    && (vm
                        .task_deadline
                        .is_some_and(|deadline| std::time::Instant::now() >= deadline)
                        || (task_fuel != u64::MAX && pump_fuel_remaining < task_fuel)
                        || vm.idle_has_expired_timeout(registry.get(vm), now)?)
                {
                    break;
                }
                let Some(index) = vm.timer_due_index(registry.get(vm), now)? else {
                    break;
                };
                let current = vm.get_str(registry.get(vm), &index.to_string())?;
                if current.cell.is_none() {
                    // Defensive: a slot removed between the scan and the read.
                    continue;
                }
                record.set(vm, current);
                let interval = vm.timer_number(record.get(vm), "interval")?;
                let nesting_val = vm.timer_number(record.get(vm), "nesting")?;
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let record_nesting = if nesting_val.is_finite() && nesting_val >= 0.0 {
                    nesting_val as u32
                } else {
                    1
                };
                let repeating = interval >= 1.0;
                if !repeating {
                    // Spec §8.6.1: a one-shot timer is removed before its steps run.
                    vm.set_str(registry.get(vm), &index.to_string(), Val::undef(), true)?;
                }
                let callback = vm.get_str(record.get(vm), "callback")?;
                let args = vm.get_str(record.get(vm), "args")?;
                let mut call_args = Vec::new();
                let arg_len = vm.timer_len(args)?;
                for arg_index in 0..arg_len {
                    call_args.push(vm.get_str(args, &arg_index.to_string())?);
                }
                let step_budget = task_fuel.min(pump_fuel_remaining);
                vm.fuel = step_budget;
                let this = Val::from_cell(vm.global);
                let prev_nesting = vm.timer_nesting;
                vm.timer_nesting = record_nesting;
                let call_outcome = vm.call_value(callback, this, &call_args, CallMode::Call);
                vm.timer_nesting = prev_nesting;
                match call_outcome {
                    Ok(_) => {}
                    Err(Fail::Throw(reason)) => vm.report_callback_error(reason, &mut outcome)?,
                    Err(fail @ Fail::Host(_)) => {
                        vm.idb_release_pump();
                        return Err(fail);
                    }
                }
                if repeating {
                    // The callback may have cleared its own timer; only reschedule
                    // while the same record still occupies the slot.
                    let current = vm.get_str(registry.get(vm), &index.to_string())?;
                    if current.same_object(record.get(vm)) {
                        // Spec: WHATWG HTML §8.6.1 step 11 — once a repeating
                        // timer exceeds nesting level 5, clamp interval < 4 ms to 4 ms.
                        let next_nesting = record_nesting.saturating_add(1);
                        let effective_interval = if next_nesting > 5 && ms(interval) < 4 {
                            4
                        } else {
                            ms(interval)
                        };
                        vm.timer_set_number(record.get(vm), "nesting", f64::from(next_nesting))?;
                        #[allow(clippy::cast_precision_loss)]
                        vm.timer_set_number(
                            record.get(vm),
                            "deadline",
                            now.saturating_add(effective_interval) as f64,
                        )?;
                    }
                }
                outcome.fired += 1;
                // One task, one microtask checkpoint (WHATWG HTML §8.4).
                vm.drain_microtasks()?;
                // Everything this loop holds is published as a native root.
                vm.idb_collect_after_burst()?;
                if task_fuel != u64::MAX {
                    let spent = step_budget.saturating_sub(vm.fuel);
                    pump_fuel_remaining = pump_fuel_remaining.saturating_sub(spent);
                }
            }
            // Spec: W3C Cooperative Scheduling of Background Tasks §6 — invoke
            // idle callbacks queued before this idle period once higher-priority
            // timer/MessageChannel tasks for `now` have drained. Callbacks
            // scheduled during this idle period have `id > max_idle_id` and run
            // on a subsequent pump.
            let idle_queue = vm.get_str(registry.get(vm), IDLE_QUEUE_KEY)?;
            if idle_queue.cell.is_some() {
                let idle_queue = vm.root_native(idle_queue);
                let max_idle_id = vm.timer_number(idle_queue.get(vm), "next")? - 1.0;
                let idle_end_ms = vm.performance.now_ms() + IDLE_PERIOD_MAX_MS;
                let mut deadline_slot = vm.native_slot(Val::undef());
                let has_due_timer = vm.timers_only_next_deadline()?.is_some_and(|d| d <= now);
                while outcome.fired < TIMER_PUMP_LIMIT {
                    if outcome.fired > 0
                        && (vm
                            .task_deadline
                            .is_some_and(|deadline| std::time::Instant::now() >= deadline)
                            || (task_fuel != u64::MAX && pump_fuel_remaining < task_fuel))
                    {
                        break;
                    }
                    let perf_now = vm.performance.now_ms();
                    let expired_only = has_due_timer.then_some((now, perf_now));
                    let Some(index) =
                        vm.idle_next_index(idle_queue.get(vm), max_idle_id, expired_only)?
                    else {
                        break;
                    };
                    let current = vm.get_str(idle_queue.get(vm), &index.to_string())?;
                    if current.cell.is_none() {
                        continue;
                    }
                    record.set(vm, current);
                    vm.set_str(idle_queue.get(vm), &index.to_string(), Val::undef(), true)?;
                    let timeout_deadline = vm.timer_number(record.get(vm), "timeout")?;
                    let timeout_perf = vm.timer_number(record.get(vm), "timeoutPerf")?;
                    let did_timeout =
                        idle_timeout_expired(timeout_deadline, timeout_perf, now, perf_now);
                    let deadline_val =
                        vm.new_idle_deadline(registry.get(vm), did_timeout, idle_end_ms)?;
                    deadline_slot.set(vm, deadline_val);
                    let callback = vm.get_str(record.get(vm), "callback")?;
                    let step_budget = task_fuel.min(pump_fuel_remaining);
                    vm.fuel = step_budget;
                    let call_outcome = vm.call_value(
                        callback,
                        Val::undef(),
                        &[deadline_slot.get(vm)],
                        CallMode::Call,
                    );
                    match call_outcome {
                        Ok(_) => {}
                        Err(Fail::Throw(reason)) => {
                            vm.report_callback_error(reason, &mut outcome)?;
                        }
                        Err(fail @ Fail::Host(_)) => {
                            vm.idb_release_pump();
                            return Err(fail);
                        }
                    }
                    outcome.fired += 1;
                    vm.drain_microtasks()?;
                    if task_fuel != u64::MAX {
                        let spent = step_budget.saturating_sub(vm.fuel);
                        pump_fuel_remaining = pump_fuel_remaining.saturating_sub(spent);
                    }
                }
            }
            if outcome.fired >= TIMER_PUMP_LIMIT {
                outcome.errors.push(format!(
                    "timer queue exceeded {TIMER_PUMP_LIMIT} callbacks in one pump and the rest were dropped"
                ));
            }
            Ok(outcome)
        })
    }

    /// Index of the due record with the smallest `(deadline, id)` pair.
    ///
    /// Ids are monotonic, so index order is also scheduling order for timers
    /// that share a deadline; the id tie-break keeps the order deterministic
    /// even if a record was cleared in between.
    fn timer_due_index(
        &mut self,
        registry: Val<'gc>,
        now: i64,
    ) -> Result<Option<usize>, Fail<'gc>> {
        let length = self.timer_len(registry)?;
        let mut best: Option<(usize, i64, f64)> = None;
        for index in 0..length {
            let record = self.get_str(registry, &index.to_string())?;
            if record.cell.is_none() {
                continue;
            }
            let deadline = ms(self.timer_number(record, "deadline")?);
            if deadline > now {
                continue;
            }
            let id = self.timer_number(record, "id")?;
            match best {
                Some((_, current_deadline, current_id))
                    if (deadline, id) >= (current_deadline, current_id) => {}
                _ => best = Some((index, deadline, id)),
            }
        }
        Ok(best.map(|(index, _, _)| index))
    }
}
