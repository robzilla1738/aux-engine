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
use super::{CallMode, Fail, Interp, Val};
use crate::cell::JsCell;
use crate::native::TIMER_REGISTRY_ROOT;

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

/// Web IDL `long` conversion for a timer delay, clamped to a non-negative
/// millisecond count. `NaN` and the infinities become 0, as `ToInt32` requires
/// (ECMA-262 §7.1.6).
fn delay_ms(number: f64) -> i64 {
    if !number.is_finite() || number <= 0.0 {
        return 0;
    }
    // `f64 as i64` saturates, but a deadline that far out is never due on a
    // host clock, so keep the value far from the overflow edge.
    if number >= 9_007_199_254_740_992.0 {
        return i64::MAX / 2;
    }
    #[allow(clippy::cast_possible_truncation)]
    let truncated = number.trunc() as i64;
    truncated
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
        if !self.is_callable(callback)? {
            return Err(self.type_error("parameter 1 is not of type 'Function'"));
        }
        let number = self.to_number(delay)?;
        let requested = delay_ms(number);
        let registry = self.timer_registry()?;
        let now = ms(self.timer_number(registry, "now")?);
        let next = self.timer_number(registry, "next")?;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let id = if next.is_finite() && next >= 1.0 {
            next as u64
        } else {
            1
        };
        let deadline = now.saturating_add(requested);
        // A repeating timer's interval never drops below 1 ms: a zero-delay
        // interval would otherwise be due again inside the same pump.
        let interval = if repeat { requested.max(1) } else { 0 };
        let args = self.new_array()?;
        for (index, value) in extra.iter().enumerate() {
            self.set_str(args, &index.to_string(), *value, true)?;
        }
        let record = self.new_object()?;
        #[allow(clippy::cast_precision_loss)]
        self.timer_set_number(record, "id", id as f64)?;
        self.set_str(record, "callback", callback, true)?;
        self.set_str(record, "args", args, true)?;
        #[allow(clippy::cast_precision_loss)]
        self.timer_set_number(record, "deadline", deadline as f64)?;
        #[allow(clippy::cast_precision_loss)]
        self.timer_set_number(record, "interval", interval as f64)?;
        let index = self.timer_len(registry)?;
        self.set_str(registry, &index.to_string(), record, true)?;
        #[allow(clippy::cast_precision_loss)]
        self.timer_set_number(registry, "next", (id + 1) as f64)?;
        #[allow(clippy::cast_precision_loss)]
        Ok(Val::number(id as f64))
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

    /// The earliest pending deadline, if any.
    pub(crate) fn timers_next_deadline(&mut self) -> Result<Option<i64>, Fail<'gc>> {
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
    pub(crate) fn timer_pump(&mut self, now_ms: i64) -> Result<TimerOutcome, Fail<'gc>> {
        let registry = self.timer_registry()?;
        let now = now_ms.max(ms(self.timer_number(registry, "now")?));
        #[allow(clippy::cast_precision_loss)]
        self.timer_set_number(registry, "now", now as f64)?;
        let mut outcome = TimerOutcome::default();
        while outcome.fired < TIMER_PUMP_LIMIT {
            let Some(index) = self.timer_due_index(registry, now)? else {
                break;
            };
            let record = self.get_str(registry, &index.to_string())?;
            if record.cell.is_none() {
                // Defensive: a slot removed between the scan and the read.
                continue;
            }
            let interval = self.timer_number(record, "interval")?;
            let callback = self.get_str(record, "callback")?;
            let args = self.get_str(record, "args")?;
            let repeating = interval >= 1.0;
            if !repeating {
                // Spec §8.6.1: a one-shot timer is removed before its steps run.
                self.set_str(registry, &index.to_string(), Val::undef(), true)?;
            }
            let mut call_args = Vec::new();
            let arg_len = self.timer_len(args)?;
            for arg_index in 0..arg_len {
                call_args.push(self.get_str(args, &arg_index.to_string())?);
            }
            let this = Val::from_cell(self.global);
            match self.call_value(callback, this, &call_args, CallMode::Call) {
                Ok(_) => {}
                Err(Fail::Throw(reason)) => {
                    let reported = self.fail_to_vm(Fail::Throw(reason));
                    outcome.errors.push(reported.to_string());
                }
                Err(fail @ Fail::Host(_)) => return Err(fail),
            }
            if repeating {
                // The callback may have cleared its own timer; only reschedule
                // while the same record still occupies the slot.
                let current = self.get_str(registry, &index.to_string())?;
                if current.same_object(record) {
                    #[allow(clippy::cast_precision_loss)]
                    self.timer_set_number(
                        record,
                        "deadline",
                        now.saturating_add(ms(interval)) as f64,
                    )?;
                }
            }
            outcome.fired += 1;
            // One task, one microtask checkpoint (WHATWG HTML §8.4).
            self.drain_microtasks()?;
        }
        if outcome.fired >= TIMER_PUMP_LIMIT {
            outcome.errors.push(format!(
                "timer queue exceeded {TIMER_PUMP_LIMIT} callbacks in one pump and the rest were dropped"
            ));
        }
        Ok(outcome)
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
