//! Deterministic driver for the HTML event loop: timers, animation frames, and
//! task queues on one virtual clock.
//!
//! Spec: WHATWG HTML §8.4 (event loop processing model), §8.6 (`setTimeout` and
//! `setInterval`, "run steps after a timeout"), and "update the rendering".
//! [`EventLoop::run_one`] runs one queued task; it deliberately does not
//! interleave the window's timer queue or its animation-frame callbacks.
//! [`EventLoop::pump`] is that driver: every step runs update the rendering
//! before it dequeues the task due at the earliest pending deadline, which is
//! the order a browser observes for a callback and a timer that are ready in
//! the same turn.
//!
//! Nothing here reads a wall clock or sleeps. The timer instants come from the
//! window's timer queue ([`ae_js_vm::Realm::next_timer_deadline`]) and the
//! animation timestamps from the window's own virtual frame clock, so the same
//! schedule always produces the same turns.

use ae_js_vm::TimerOutcome;

use crate::{EventLoop, RuntimeError, Turn};

/// One ordered turn of [`EventLoop::pump`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PumpTurn {
    /// Update the rendering, step 1: this many `requestAnimationFrame`
    /// callbacks ran.
    ///
    /// Spec: WHATWG HTML, "update the rendering". A frame pump that invoked no
    /// callback produces no turn; the virtual clock still advances, as
    /// [`crate::WindowProxy::pump_animation_frames`] documents.
    Frame(usize),
    /// Every timer due at the earliest pending deadline, in `(deadline, id)`
    /// order.
    ///
    /// Spec: WHATWG HTML §8.6.1. `fired` counts the callbacks that ran and
    /// `errors` holds the uncaught callback exceptions, which are data: the
    /// remaining due timers still run.
    Timer(TimerOutcome),
    /// One queued task and the microtask checkpoint that followed it.
    Task(Turn),
}

/// What one [`EventLoop::pump`] run did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PumpReport {
    /// Turns in the order the driver produced them.
    pub turns: Vec<PumpTurn>,
    /// The step budget ran out before a step observed an idle loop, so work may
    /// still be pending.
    pub exhausted: bool,
}

impl EventLoop {
    /// Runs every timer due at or before `now_ms`, then the loop's microtask
    /// checkpoint.
    ///
    /// Spec: WHATWG HTML §8.4 and §8.6.1. The window's timer clock is the
    /// caller's: a fixed cascade of instants never sleeps and is reproducible.
    /// `now_ms` is monotonic for timer purposes and a value behind the last pump
    /// is clamped forward. A callback exception is [`TimerOutcome::errors`] data
    /// and does not stop the pump.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Realm`] when the interpreter cannot run.
    pub fn run_due_timers(&mut self, now_ms: i64) -> Result<TimerOutcome, RuntimeError> {
        let outcome = self
            .window
            .run_due_timers(now_ms)
            .map_err(RuntimeError::Realm)?;
        // A timer callback is one task, so its microtask checkpoint follows it.
        self.checkpoint();
        Ok(outcome)
    }

    /// The earliest pending timer deadline, or `None` when no timer is queued.
    ///
    /// Spec: WHATWG HTML §8.6.1. This is the instant [`EventLoop::pump`]
    /// advances to, so an embedder never has to guess a delay.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Realm`] when the interpreter cannot run.
    pub fn next_timer_deadline(&mut self) -> Result<Option<i64>, RuntimeError> {
        self.window
            .next_timer_deadline()
            .map_err(RuntimeError::Realm)
    }

    /// Runs the loop on its virtual clocks until a step has nothing to do.
    ///
    /// Spec: WHATWG HTML §8.4. One step is one iteration of the loop:
    ///
    /// 1. update the rendering — one animation-frame pump, so a
    ///    `requestAnimationFrame` callback runs before the task this iteration
    ///    dequeues;
    /// 2. the timer task due at the earliest pending deadline;
    /// 3. one queued task, with the microtask checkpoint that follows it.
    ///
    /// The driver advances to [`EventLoop::next_timer_deadline`] instead of
    /// sleeping, so the same schedule always yields the same turns. A step that
    /// invoked no frame callback, fired no timer, and dequeued no task ends the
    /// run; an otherwise idle pump still runs one update-the-rendering step, so
    /// the virtual animation clock advances by one interval past the last
    /// callback. A timer callback exception is [`TimerOutcome::errors`] data and
    /// a task exception is [`Turn::Threw`]; neither stops the driver.
    ///
    /// `max_steps` bounds a runaway chain — a `setInterval` that never clears
    /// itself or a `requestAnimationFrame` that always re-requests. When the
    /// bound is reached the run stops and [`PumpReport::exhausted`] is set.
    ///
    /// # Errors
    /// Returns [`RuntimeError`] when the interpreter or the document host fails.
    pub fn pump(&mut self, max_steps: usize) -> Result<PumpReport, RuntimeError> {
        let mut report = PumpReport::default();
        let mut idle = false;
        for _ in 0..max_steps {
            // The second result is the host's more-work signal (settled fonts,
            // running transitions, dispatched transitionend events): like a
            // frame callback, it keeps an otherwise idle pump advancing.
            let (frames, more_work) = self.window.update_rendering()?;
            let mut worked = frames > 0 || more_work;
            if frames > 0 {
                report.turns.push(PumpTurn::Frame(frames));
            }
            if let Some(deadline) = self.next_timer_deadline()? {
                let outcome = self.run_due_timers(deadline)?;
                if outcome.fired > 0 {
                    report.turns.push(PumpTurn::Timer(outcome));
                    worked = true;
                }
            }
            let turn = self.run_one();
            if !matches!(turn, Turn::Checkpoint) {
                report.turns.push(PumpTurn::Task(turn));
                worked = true;
            }
            if !worked {
                idle = true;
                break;
            }
        }
        report.exhausted = !idle;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::{PumpReport, PumpTurn};
    use crate::{EventLoop, RuntimeError, Task, TaskSource, Turn};

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    fn loop_with_dom() -> Result<EventLoop, RuntimeError> {
        let mut event_loop = EventLoop::new()?;
        event_loop.window().install_dom()?;
        Ok(event_loop)
    }

    fn timer_turns(report: &PumpReport) -> Vec<usize> {
        report
            .turns
            .iter()
            .filter_map(|turn| match turn {
                PumpTurn::Timer(outcome) => Some(outcome.fired),
                PumpTurn::Frame(_) | PumpTurn::Task(_) => None,
            })
            .collect()
    }

    /// Spec: WHATWG HTML §8.6.1. A timer runs at the earliest pending deadline,
    /// and timers that share a deadline run in scheduling order.
    #[test]
    fn timers_run_in_deadline_then_id_order() -> TestResult {
        let mut event_loop = EventLoop::new()?;
        event_loop.window().eval(
            "var order = [];
             setTimeout(function () { order.push('late'); }, 30);
             setTimeout(function () { order.push('early'); }, 10);
             setTimeout(function () { order.push('tie'); }, 10);",
        )?;
        let report = event_loop.pump(16)?;
        assert_eq!(
            event_loop.window().eval("order.join(',')")?.value,
            "early,tie,late"
        );
        // One turn per instant: the two 10 ms timers share a turn (id order),
        // and the 30 ms timer is a later turn because the driver advanced to
        // the earliest deadline first.
        assert_eq!(timer_turns(&report), vec![2, 1], "{report:?}");
        assert!(!report.exhausted);
        assert_eq!(event_loop.next_timer_deadline()?, None);
        Ok(())
    }

    /// Spec: WHATWG HTML §8.6.1 and §8.6.3. A repeating timer reschedules from
    /// the pumped instant and stops for good once it is cleared, and one timer
    /// can clear another.
    #[test]
    fn intervals_repeat_and_stop_when_cleared() -> TestResult {
        let mut event_loop = EventLoop::new()?;
        event_loop.window().eval(
            "var ticks = [];
             var count = 0;
             var repeats = setInterval(function () {
               count += 1;
               ticks.push('tick' + count);
               if (count === 3) { clearInterval(repeats); }
             }, 10);
             var bystander = setInterval(function () {
               ticks.push('bystander');
             }, 15);
             setTimeout(function () { clearInterval(bystander); }, 16);",
        )?;
        let report = event_loop.pump(32)?;
        assert_eq!(
            event_loop.window().eval("ticks.join(',')")?.value,
            "tick1,bystander,tick2,tick3"
        );
        assert_eq!(event_loop.window().eval("count")?.value, "3");
        assert_eq!(timer_turns(&report), vec![1, 1, 1, 1, 1], "{report:?}");
        // Every timer is gone: the cleared one, the self-clearing one, and the
        // 16 ms one-shot that did the clearing.
        assert_eq!(event_loop.next_timer_deadline()?, None);
        Ok(())
    }

    /// Spec: WHATWG HTML, "update the rendering" step 1. Update the rendering
    /// precedes the dequeue of a task, so a frame callback scheduled before a
    /// zero-delay timer runs first even though the timer is already due.
    #[test]
    fn animation_frames_run_before_a_timer_due_now() -> TestResult {
        let mut event_loop = EventLoop::new()?;
        event_loop.window().eval(
            "var order = [];
             requestAnimationFrame(function (stamp) {
               order.push('frame:' + (stamp > 0));
             });
             setTimeout(function () { order.push('timer'); }, 0);
             order.push('sync');",
        )?;
        let report = event_loop.pump(8)?;
        assert_eq!(
            event_loop.window().eval("order.join(',')")?.value,
            "sync,frame:true,timer"
        );
        assert!(
            matches!(report.turns.first(), Some(PumpTurn::Frame(1))),
            "{report:?}"
        );
        assert!(
            matches!(report.turns.get(1), Some(PumpTurn::Timer(outcome)) if outcome.fired == 1),
            "{report:?}"
        );
        Ok(())
    }

    /// Spec: WHATWG HTML §8.4 and WHATWG DOM §4.3. A promise job and a mutation
    /// observer record queued by one task are delivered before the next task
    /// runs, and the loop's own queued microtask runs in the same checkpoint.
    #[test]
    fn microtasks_and_mutation_observers_run_between_tasks() -> TestResult {
        let mut event_loop = loop_with_dom()?;
        event_loop.queue_task(
            TaskSource::DomManipulation,
            Task {
                script: "var order = [];
                         var host = document.createElement('div');
                         document.body.appendChild(host);
                         Promise.resolve().then(function () { order.push('promise'); });
                         var observer = new MutationObserver(function () {
                           order.push('observer');
                         });
                         observer.observe(host, { attributes: true });
                         host.setAttribute('data-stage', 'one');
                         order.push('task');
                         var staged = order.join(',');"
                    .to_owned(),
                microtasks: vec!["order.push('microtask')".to_owned()],
            },
        );
        event_loop.queue_task(
            TaskSource::DomManipulation,
            Task {
                script: "order.join(',')".to_owned(),
                microtasks: Vec::new(),
            },
        );

        let first = event_loop.run_one();
        assert!(matches!(first, Turn::Completed(_)), "{first:?}");
        // The task script ran before its checkpoint: `staged` holds the order it
        // observed, while the live queue already has every queued microtask.
        assert_eq!(event_loop.window().eval("staged")?.value, "task");
        assert_eq!(
            event_loop.window().eval("order.join(',')")?.value,
            "task,promise,observer,microtask"
        );
        assert!(event_loop.last_exception().is_none());

        // The second task observes the checkpoint's deliveries, in queue order.
        let second = event_loop.run_one();
        assert!(
            matches!(
                second,
                Turn::Completed(ref outcome)
                    if outcome.value == "task,promise,observer,microtask"
            ),
            "{second:?}"
        );
        Ok(())
    }

    /// Spec: WHATWG HTML §6.5 and WHATWG DOM §2.9. A `click()` dispatched by a
    /// timer listener runs its snapshot of the listener list, so a listener
    /// added during dispatch waits for the next dispatch and one removed during
    /// dispatch never runs; the tree edit is visible to the listeners after it.
    #[test]
    fn click_dispatch_honors_listener_mutation_inside_the_loop() -> TestResult {
        let mut event_loop = loop_with_dom()?;
        event_loop.window().eval(
            "var order = [];
             var host = document.createElement('div');
             document.body.appendChild(host);
             var late = function () { order.push('late'); };
             var removed = function () { order.push('removed'); };
             host.addEventListener('click', function (event) {
               order.push('first:' + event.type + ':' + event.isTrusted);
               host.addEventListener('click', late);
               host.removeEventListener('click', removed);
               var child = document.createElement('span');
               child.setAttribute('data-from', 'click');
               host.appendChild(child);
             });
             host.addEventListener('click', removed);
             host.addEventListener('click', function () {
               order.push('second:' + host.childNodes.length);
             });
             setTimeout(function () { host.click(); }, 5);
             setTimeout(function () { order.push('after:' + order.length); }, 6);
             setTimeout(function () { host.click(); }, 7);",
        )?;
        event_loop.pump(16)?;
        assert_eq!(
            event_loop.window().eval("order.join(',')")?.value,
            "first:click:false,second:1,after:2,first:click:false,second:2,late"
        );
        assert_eq!(
            event_loop
                .window()
                .eval("host.childNodes.length + ':' + host.firstChild.getAttribute('data-from')")?
                .value,
            "2:click"
        );
        assert_eq!(event_loop.next_timer_deadline()?, None);
        Ok(())
    }

    /// Spec: WHATWG HTML §6.6.4 and §6.6.6. The focus update steps run as timer
    /// tasks: `blur`/`focusout` see the losing element as `activeElement`,
    /// `focus`/`focusin` see the winner, and a microtask queued by the focus
    /// task observes the settled `activeElement` before the next task runs.
    #[test]
    fn focus_and_blur_move_active_element_across_loop_turns() -> TestResult {
        let mut event_loop = loop_with_dom()?;
        event_loop.window().eval(
            "var log = [];
             var first = document.createElement('button');
             var second = document.createElement('button');
             document.body.appendChild(first);
             document.body.appendChild(second);
             function active() {
               if (document.activeElement === first) { return 'first'; }
               if (document.activeElement === second) { return 'second'; }
               return 'body';
             }
             function note(element, label) {
               ['focus', 'blur', 'focusin', 'focusout'].forEach(function (type) {
                 element.addEventListener(type, function () {
                   log.push(label + ':' + type + ':' + active());
                 });
               });
             }
             note(first, 'first');
             note(second, 'second');
             setTimeout(function () {
               log.push('t1:' + active());
               first.focus();
             }, 10);
             setTimeout(function () {
               log.push('t2:' + active());
               second.focus();
               Promise.resolve().then(function () { log.push('micro:' + active()); });
             }, 20);
             setTimeout(function () {
               log.push('t3:' + active());
               second.blur();
             }, 30);
             setTimeout(function () { log.push('t4:' + active()); }, 40);",
        )?;
        event_loop.pump(32)?;
        assert_eq!(
            event_loop.window().eval("log.join('|')")?.value,
            "t1:body|first:focus:first|first:focusin:first|\
             t2:first|first:blur:first|first:focusout:first|\
             second:focus:second|second:focusin:second|micro:second|\
             t3:second|second:blur:second|second:focusout:second|t4:body"
        );
        assert_eq!(event_loop.next_timer_deadline()?, None);
        Ok(())
    }

    /// Spec: CSS Transitions 2 §§2.3–2.5 and §4 (update the rendering; transitionend
    /// at the end of the active phase). A transition started inside the second
    /// frame callback completes on the virtual frame clock — past the frames
    /// that carry callbacks — and its `transitionend` fires exactly once with
    /// the active duration as `elapsedTime`.
    #[test]
    fn opacity_transition_end_fires_when_frames_elapse() -> TestResult {
        let mut event_loop = loop_with_dom()?;
        event_loop.window().eval(
            "var order = [];
             var host = document.createElement('div');
             host.setAttribute('style', 'transition: opacity 50ms step-start; opacity: 1');
             document.body.appendChild(host);
             host.addEventListener('transitionend', function (e) {
               order.push('end:' + e.propertyName + ':' + e.elapsedTime + ':' + e.pseudoElement);
             });
             requestAnimationFrame(function () {
               requestAnimationFrame(function () {
                 host.setAttribute('style', 'transition: opacity 50ms step-start; opacity: 0.2');
                 document.elementFromPoint(10, 10);
                 order.push('started');
               });
             });",
        )?;
        let report = event_loop.pump(32)?;
        assert_eq!(
            event_loop.window().eval("order.join(',')")?.value,
            "started,end:opacity:0.05:"
        );
        assert!(!report.exhausted, "{report:?}");
        Ok(())
    }

    /// Spec: WHATWG HTML §8.4 and §8.6.1. An uncaught callback exception is
    /// reported and the loop keeps running: the later due timer and the later
    /// queued task both still run.
    #[test]
    fn a_throwing_callback_does_not_stall_the_loop() -> TestResult {
        let mut event_loop = EventLoop::new()?;
        event_loop.window().eval(
            "var order = [];
             setTimeout(function () { order.push('before'); }, 5);
             setTimeout(function () { throw new Error('boom'); }, 5);
             setTimeout(function () { order.push('after'); }, 5);",
        )?;
        let report = event_loop.pump(16)?;
        assert_eq!(
            event_loop.window().eval("order.join(',')")?.value,
            "before,after"
        );
        let errors: Vec<&str> = report
            .turns
            .iter()
            .filter_map(|turn| match turn {
                PumpTurn::Timer(outcome) => Some(outcome.errors.iter().map(String::as_str)),
                PumpTurn::Frame(_) | PumpTurn::Task(_) => None,
            })
            .flatten()
            .collect();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("boom"), "{errors:?}");
        assert_eq!(timer_turns(&report), vec![3], "{report:?}");
        assert_eq!(event_loop.next_timer_deadline()?, None);

        // A throwing task is a turn too, and the next task still runs.
        event_loop.queue_task(
            TaskSource::Timer,
            Task {
                script: "throw new Error('task boom')".to_owned(),
                microtasks: Vec::new(),
            },
        );
        event_loop.queue_task(
            TaskSource::Timer,
            Task {
                script: "order.push('task after')".to_owned(),
                microtasks: Vec::new(),
            },
        );
        let report = event_loop.pump(8)?;
        assert!(
            matches!(report.turns.first(), Some(PumpTurn::Task(Turn::Threw(_)))),
            "{report:?}"
        );
        assert!(
            matches!(
                report.turns.get(1),
                Some(PumpTurn::Task(Turn::Completed(outcome))) if outcome.value == "3"
            ),
            "{report:?}"
        );
        assert_eq!(
            event_loop.window().eval("order.join(',')")?.value,
            "before,after,task after"
        );
        Ok(())
    }

    /// Spec: WHATWG HTML §8.4. The step bound stops a runaway chain instead of
    /// hanging, and reports it instead of truncating silently.
    #[test]
    fn pump_reports_an_exhausted_step_budget() -> TestResult {
        let mut event_loop = EventLoop::new()?;
        event_loop.window().eval(
            "var order = [];
             setTimeout(function () { order.push('one'); }, 10);
             setTimeout(function () { order.push('two'); }, 20);",
        )?;
        let report = event_loop.pump(1)?;
        assert!(report.exhausted, "{report:?}");
        assert_eq!(event_loop.window().eval("order.join(',')")?.value, "one");

        let rest = event_loop.pump(8)?;
        assert!(!rest.exhausted, "{rest:?}");
        assert_eq!(
            event_loop.window().eval("order.join(',')")?.value,
            "one,two"
        );
        assert_eq!(event_loop.next_timer_deadline()?, None);
        Ok(())
    }
}
