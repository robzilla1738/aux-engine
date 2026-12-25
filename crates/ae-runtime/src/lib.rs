#![forbid(unsafe_code)]

//! HTML event loop for one `Window`.
//!
//! Spec: WHATWG HTML, event loop processing model and perform a microtask checkpoint.
//! Choosing which task queue to run is implementation-defined. This loop runs the
//! oldest task from the highest-priority source: user interaction, DOM manipulation,
//! networking, history traversal, timers, then idle.
//!
//! A task is a JavaScript source string. Microtasks are source strings too. Both run
//! through [`ae_js_vm::Realm::eval`]. This is the VM's embedder API. There is no
//! second engine and no `queueMicrotask` builtin. Web Storage is the first web-facing
//! host object family: [`WindowProxy::install_web_storage`] connects the VM's legacy
//! platform objects to the browsing-context storage service in [`storage`]. The DOM
//! is the second: [`WindowProxy::install_dom`] connects host-installed `document`
//! and node wrappers to an owned [`ae_dom::Document`]; this lane has no
//! `innerHTML`, layout, or HTML parser. Selector queries (`querySelector(All)`,
//! `getElementsByTagName`, `getElementsByClassName`, `matches`, `closest`) run the
//! `ae-css` parser and the `ae-style` matcher through the private `dom::selectors` module. `Event`/`CustomEvent`,
//! `addEventListener`, and `dispatchEvent` are implemented by the VM on top of
//! the wrappers, so listener callbacks run in the same realm and see the real
//! tree. A task's `microtasks` field is the embedder's record of jobs the task
//! queued; they are
//! appended only when the task script completes, then the checkpoint drains the live
//! queue. Jobs enqueued during the checkpoint run in that same checkpoint.
//!
//! [`WindowProxy`] is one realm. There is no cross-origin wrapper, no HTML parser,
//! and update the rendering runs its animation-frame step plus a *conditional*
//! style pass: [`WindowProxy::pump_animation_frames`] advances a virtual clock
//! and invokes the `requestAnimationFrame` callbacks that step 1 of the
//! rendering update would take. The cascade runs at that boundary only when a
//! mutation marked the document stale or a CSS transition is running, which is
//! what detects/starts transitions and lets `transitionend` fire on the right
//! frame. An idle frame, or a frame whose only changes are layout (a text run,
//! a scroll), does no style work: every style consumer rebuilds from the live
//! tree and samples the document clock itself. [`WindowProxy::flush_styles`] is
//! the same pass exposed for an embedder that presents a frame directly.
//! Rejected-promise notification and mutation-observer delivery are
//! empty because no environment is registered.
//! DOM `EventTarget` dispatch is real for script-dispatched events, but storage
//! events are still delivered as standards-shaped records: the task source has
//! no `StorageEvent` constructor or event target hook yet. `console` output is
//! captured per window ([`WindowProxy::console_records`]) on a virtual clock;
//! the runtime never writes to a standard stream.

use std::cell::{Cell, Ref, RefCell};
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;

use ae_dom::Document;
use ae_gc::GcConfig;
use ae_js_vm::{
    ConsoleHost, ConsoleRecord, EvalOutcome, Realm, TimerOutcome, VmError, WebStorageHost,
    WebStorageHostError, WebStorageType,
};
use ae_storage::StorageError;

/// Embedder DOM host over one [`ae_dom::Document`].
///
/// Public so a host that installs the realm's `document` can keep the shared
/// [`dom::DocumentRef`] for devtools and embedder inspection.
pub mod dom;
mod event_loop;
mod scripts;
mod storage;

pub use ae_jit::{ScriptTier, host_can_publish_native};
pub use ae_js_vm::{
    FetchEvent, FetchHost, FetchId, HostFetchHead, HostFetchRequest, HostFetchResponse,
    PendingLocationNavigation, ResponseType,
};
pub use event_loop::{EventLoopPolicy, EventLoopTrace, FrameTrace, PumpReport, PumpTurn};

/// Fires the window `load` event (plus any uncompiled `<body onload>` source).
///
/// Spec: WHATWG HTML §8.1.7.3 (the `load` event fires after the document and
/// its blocking subresources settle). `window.onload` is registered as an IDL
/// event handler listener on `Window`, so `window.dispatchEvent(new Event('load'))`
/// invokes it once with the `Event` argument in registration order.
pub const WINDOW_LOAD_SCRIPT: &str = "\
(function () {\
  var body = document.body;\
  var code = body && body.getAttribute && body.getAttribute('onload');\
  if (typeof window.onload !== 'function' && code) (0, eval)(code);\
  try {\
    if (typeof window.dispatchEvent === 'function' && typeof Event === 'function') {\
      window.dispatchEvent(new Event('load'));\
    }\
  } catch (e) {}\
})()";

/// Legacy loop that copied element ids onto `window` as own properties.
///
/// Spec: WHATWG HTML §7.3.3 (named access on the `Window` object). The realm
/// global resolves live document ids directly for both string and canonical
/// numeric property keys, so evaluating this loop no longer publishes anything
/// for elements in the current document. It remains available for embedders
/// that still evaluate it; an own or inherited property of the same name is
/// left alone.
pub const WINDOW_NAMED_ELEMENTS: &str = "\
(function () {\
  try {\
    var list = document.querySelectorAll('[id]');\
    for (var i = 0; i < list.length; i++) {\
      var el = list[i];\
      var id = el.id;\
      if (id && !(id in window)) window[id] = el;\
    }\
  } catch (e) {}\
})()";
pub use ae_js_vm::CodePolicy;
pub use scripts::{
    ClassicScriptLoad, ClassicScriptReport, SCRIPT_ELEMENT_REFLECTION, ScriptPolicy,
};
pub use storage::{
    DEFAULT_STORAGE_QUOTA, DatabaseTransport, LocalStorageBackend, StorageContext, StorageEstimate,
    TraversableId, WEB_STORAGE_BOTTLE_QUOTA, WebStorage, WebStorageContextId, WebStorageError,
    WebStorageEvent, WebStorageKind, WebStorageRuntime,
};

/// One `WindowProxy` and its task queues.
#[derive(Debug)]
pub struct EventLoop {
    window: WindowProxy,
    queues: [VecDeque<QueuedWork>; SOURCE_COUNT],
    microtasks: VecDeque<String>,
    storage_context: Option<StorageContext>,
    performing_checkpoint: bool,
    last_exception: Option<String>,
    policy: EventLoopPolicy,
    last_trace: EventLoopTrace,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum QueuedWork {
    Task(Task),
    Storage(WebStorageEvent),
}

/// Initial live-cell high-water mark before an automatic major GC starts.
/// Ratchets to `max(live_after * 2, this)` after each completed cycle so small
/// pages pay zero overhead and long-lived pages reclaim dead promoted objects.
const MAJOR_GC_INITIAL_CELLS: usize = 32_768;

/// Initial external-byte high-water mark (16 MiB) before an automatic major GC
/// starts for out-of-cage strings, `ArrayBuffer` backing stores, and host image/canvas bytes.
const MAJOR_GC_INITIAL_EXTERNAL_BYTES: usize = 16 * 1024 * 1024;

/// Maximum `!Sync` cells traced cooperatively per timer, animation-frame, event, or task turn.
const MAJOR_GC_MARK_BATCH: usize = 4_096;

/// Maximum dead cells swept lazily per timer, animation-frame, event, or task turn.
const MAJOR_GC_SWEEP_BATCH: usize = 8_192;

/// Single-realm `WindowProxy`.
///
/// Spec: WHATWG HTML, `WindowProxy`. Cross-origin access is not implemented.
#[derive(Debug)]
pub struct WindowProxy {
    realm: Realm,
    /// The document shared with the realm's DOM host. `None` until
    /// [`WindowProxy::install_dom`] runs, and no `document` global exists then.
    dom: Option<dom::DocumentRef>,
    /// Shared multi-document and nested browsing context table.
    shared_dom: Option<dom::SharedDocumentsRef>,
    /// The installed document's style/layout view, retained so update the
    /// rendering can force a style computation without going through script
    /// (the transition flush). `None` until a DOM is installed.
    dom_view: Option<Rc<dyn dom::DocumentView>>,
    /// Shared eager-restyle hint with the realm's DOM host, `None` until a DOM
    /// is installed.
    ///
    /// Spec: WHATWG HTML, "update the rendering" and CSSOM §5.2 (the
    /// style-recalculation boundary). Every mutating host method sets it; a
    /// successful full style pass clears it. See [`dom::StyleInvalidation`] for
    /// the model and its limits.
    style: Option<dom::StyleInvalidation>,
    /// `true` while the last style pass patched a running CSS transition.
    ///
    /// Spec: CSS Transitions 2 §2.4. Transitions carry per-element state and
    /// queue `transitionend`, so the rendering update samples them every frame
    /// until they finish. CSS animations need no such sample: their clock is the
    /// only state, and it advances whether or not the cascade runs.
    transitions_running: bool,
    /// Capture buffer behind this window's `console` output.
    console: ConsoleBuffer,
    /// Classic script elements already prepared or executed for the installed
    /// document. Parser-driven execution marks an element before source is
    /// evaluated, so the later post-parse walk cannot execute it a second time.
    ///
    /// Spec: WHATWG HTML §4.12.1, the script element's "already started" and
    /// preparation-time semantics.
    classic_scripts_prepared: HashSet<ae_base::NodeSlot>,
    /// What the document's policy lets its scripts do.
    script_policy: Option<Rc<dyn ScriptPolicy>>,
    /// `true` while the window is draining dynamic script elements. The host
    /// queues during a mutation, so the drain is the only re-entry point; the
    /// flag keeps a nested evaluation from starting a second drain.
    draining_scripts: bool,
    /// `true` once `document.currentScript` has been installed for the
    /// installed document.
    current_script_bridge: bool,
    /// Document base URL supplied by [`WindowProxy::set_url_base`], used to resolve
    /// `<script type="module">` URLs and assign synthetic inline module IDs.
    url_base: String,
    /// Sequence counter for unique inline module identifiers.
    inline_module_seq: usize,
    /// Evaluations performed by an implicit drain (after `eval`, a `load`
    /// handler, a timer, or a frame) that no explicit report has seen yet.
    ///
    /// The next report-producing script call absorbs this so a page's
    /// diagnostics count every classic script exactly once.
    implicit_scripts: ClassicScriptReport,
    /// The virtual rendering clock in milliseconds since the time origin.
    ///
    /// Spec: WHATWG HTML, "Animation frames". The host owns the clock, so a
    /// frame pump is deterministic: no wall-clock reading, no sleep, and the
    /// same pump sequence produces the same timestamps.
    animation_clock_ms: f64,
    /// Timeline instant of the previous SMIL event tick, in milliseconds.
    smil_last_tick_ms: f64,
    /// SMIL timing events left at the tick's event cap, carrying their exact
    /// instant forward so same-timestamp events are not dropped when a tick
    /// truncates.
    smil_pending_events: Vec<SmilEvent>,
    /// Cached `(DOM mutation epoch, document has SMIL animations)` so an idle
    /// frame on a page without SMIL does not walk the document.
    smil_scan: Option<(u64, bool)>,
    /// Adaptive live-cell threshold for automatic major GC cycles.
    next_major_gc_cells: usize,
    /// Adaptive external-byte threshold (strings, buffers, images) for automatic major GC cycles.
    next_major_gc_external_bytes: usize,
    /// Forced page-script execution tier. Tier 0 is the interpreter reference;
    /// higher tiers configure the realm's loop compiler and evaluate page
    /// scripts through `ae-jit`'s guarded regions.
    script_tier: ScriptTier,
}

/// Captured `console` output for one [`WindowProxy`].
///
/// Spec: Console Standard §2.1 `Logger`. The runtime never prints: records are
/// stored here in call order and read back through
/// [`WindowProxy::console_records`]. The clock behind `console.time` is virtual
/// and settable, so timing records are reproducible.
#[derive(Debug, Clone, Default)]
struct ConsoleBuffer {
    records: Rc<RefCell<Vec<ConsoleRecord>>>,
    clock_ms: Rc<Cell<f64>>,
}

impl ConsoleHost for ConsoleBuffer {
    fn write(&mut self, record: ConsoleRecord) {
        self.records.borrow_mut().push(record);
    }

    fn now_ms(&mut self) -> f64 {
        self.clock_ms.get()
    }
}

/// Nominal interval between two rendering opportunities at 60 Hz.
///
/// Spec: WHATWG HTML, "update the rendering". The specification leaves the
/// frame rate to the user agent; this host advances the virtual clock by one
/// 60 Hz interval per [`WindowProxy::pump_animation_frames`] call.
pub const ANIMATION_FRAME_INTERVAL_MS: f64 = 1000.0 / 60.0;

/// Most SMIL timing events one rendering update dispatches before leaving the
/// rest of the crossed instants for the next update, bounding memory on a
/// large timeline jump while keeping every event eventually delivered.
const MAX_SMIL_EVENTS_PER_TICK: usize = 256;

/// Task source used to pick a queue.
///
/// Spec: WHATWG HTML, task source. The priority among sources is this engine's choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskSource {
    /// Input and user-agent interaction.
    UserInteraction,
    /// DOM mutation tasks.
    DomManipulation,
    /// Fetch and network completion.
    Networking,
    /// Session history traversal.
    HistoryTraversal,
    /// Timers.
    Timer,
    /// Idle work.
    Idle,
}

/// One task. `microtasks` are queued only if `script` evaluates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    /// Script source evaluated as the task.
    pub script: String,
    /// Microtask sources associated with this task.
    pub microtasks: Vec<String>,
}

/// One turn of the loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Turn {
    /// No task was queued. The microtask checkpoint still ran.
    Checkpoint,
    /// The task script completed. Its value is the script's completion.
    Completed(EvalOutcome),
    /// The task script failed. Its microtasks were not queued.
    Threw(String),
    /// A cross-context `storage` event reached the DOM-manipulation task queue.
    ///
    /// The event remains data because this runtime tier's DOM listener model is
    /// deterministic data rather than JavaScript callbacks. Delivery through the
    /// event loop is real: mutation in another context never observes synchronous
    /// delivery and the event is consumed in task order.
    StorageEvent(WebStorageEvent),
}

/// Failure while constructing the realm.
#[derive(Debug)]
pub enum RuntimeError {
    /// The JavaScript realm could not be created.
    Realm(VmError),
    /// The embedder document could not be created or mutated.
    Dom(ae_dom::DomError),
}

impl From<ae_dom::DomError> for RuntimeError {
    fn from(error: ae_dom::DomError) -> Self {
        Self::Dom(error)
    }
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Realm(error) => write!(formatter, "realm error: {error}"),
            Self::Dom(error) => write!(formatter, "document error: {error}"),
        }
    }
}

impl std::error::Error for RuntimeError {}

const SOURCE_COUNT: usize = 6;

#[derive(Debug, Clone, Copy)]
enum SmilEventKind {
    Begin,
    Repeat,
    End,
}

impl SmilEventKind {
    fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::Begin => ("beginEvent", "begin"),
            Self::Repeat => ("repeatEvent", "repeat"),
            Self::End => ("endEvent", "end"),
        }
    }
}

/// One queued SMIL timing event ready to dispatch.
#[derive(Debug, Clone, Copy)]
struct SmilEvent {
    node: ae_base::NodeSlot,
    kind: SmilEventKind,
    /// 1-based repeat iteration for `repeatEvent`; 0 for begin/end.
    detail: f64,
    /// Elapsed animation time in seconds.
    elapsed_time_s: f64,
}

/// Crossed-event iterator state for one SMIL boundary in one tick.
struct SmilCursor<'a> {
    node: ae_base::NodeSlot,
    boundary: &'a dom::svg::smil::SmilBoundary,
    begin: Option<f64>,
    end: Option<f64>,
    next_repeat: Option<f64>,
    now: f64,
}

impl SmilCursor<'_> {
    fn event_at(&self, at: f64, kind: SmilEventKind) -> SmilEvent {
        let elapsed_ms = (at - self.boundary.begin_ms).max(0.0);
        let detail = match kind {
            SmilEventKind::Repeat => self
                .boundary
                .repeat_every_ms
                .filter(|every| every.is_finite() && *every > 0.0)
                .map_or(1.0, |every| (elapsed_ms / every).round().max(1.0)),
            SmilEventKind::Begin | SmilEventKind::End => 0.0,
        };
        SmilEvent {
            node: self.node,
            kind,
            detail,
            elapsed_time_s: elapsed_ms / 1000.0,
        }
    }
}

/// Earliest pending event across the tick's SMIL cursors.
fn peek_best_smil(cursors: &[SmilCursor<'_>]) -> Option<(f64, usize, SmilEventKind)> {
    let mut best: Option<(f64, u8, usize, SmilEventKind)> = None;
    for (index, cursor) in cursors.iter().enumerate() {
        let Some((time, order, kind)) = cursor.peek() else {
            continue;
        };
        let better = match best {
            None => true,
            Some((current_time, current_order, _, _)) => match time.total_cmp(&current_time) {
                std::cmp::Ordering::Less => true,
                std::cmp::Ordering::Equal => order < current_order,
                std::cmp::Ordering::Greater => false,
            },
        };
        if better {
            best = Some((time, order, index, kind));
        }
    }
    best.map(|(time, _, index, kind)| (time, index, kind))
}

impl<'a> SmilCursor<'a> {
    fn new(boundary: &'a dom::svg::smil::SmilBoundary, prev: f64, now: f64) -> Self {
        Self {
            node: boundary.node,
            boundary,
            begin: (prev < boundary.begin_ms && boundary.begin_ms <= now)
                .then_some(boundary.begin_ms),
            end: boundary.end_ms.filter(|&end| prev < end && end <= now),
            next_repeat: first_repeat_after(boundary, prev).filter(|&time| time <= now),
            now,
        }
    }

    fn peek(&self) -> Option<(f64, u8, SmilEventKind)> {
        let mut best: Option<(f64, u8, SmilEventKind)> = None;
        let mut consider = |time: f64, order: u8, kind: SmilEventKind| {
            let better = match best {
                None => true,
                Some((current_time, current_order, _)) => match time.total_cmp(&current_time) {
                    std::cmp::Ordering::Less => true,
                    std::cmp::Ordering::Equal => order < current_order,
                    std::cmp::Ordering::Greater => false,
                },
            };
            if better {
                best = Some((time, order, kind));
            }
        };
        if let Some(time) = self.begin {
            consider(time, 0, SmilEventKind::Begin);
        }
        if let Some(time) = self.next_repeat {
            consider(time, 1, SmilEventKind::Repeat);
        }
        if let Some(time) = self.end {
            consider(time, 2, SmilEventKind::End);
        }
        best
    }

    fn take(&mut self, kind: SmilEventKind) -> Option<f64> {
        match kind {
            SmilEventKind::Begin => self.begin.take(),
            SmilEventKind::End => self.end.take(),
            SmilEventKind::Repeat => {
                let time = self.next_repeat.take()?;
                self.next_repeat =
                    first_repeat_after(self.boundary, time).filter(|&next| next <= self.now);
                Some(time)
            }
        }
    }
}

/// The first repeat instant strictly after `after` that lies inside the active
/// interval, or `None` when repeats have ended.
fn first_repeat_after(boundary: &dom::svg::smil::SmilBoundary, after: f64) -> Option<f64> {
    let every = boundary.repeat_every_ms?;
    if !(every.is_finite() && every > 0.0) {
        return None;
    }
    let begin = boundary.begin_ms;
    let mut index = if after < begin + every {
        1.0
    } else {
        ((after - begin) / every).floor() + 1.0
    };
    if !index.is_finite() || index < 1.0 {
        index = 1.0;
    }
    let mut instant = begin + index * every;
    let mut adjust = 0;
    while instant.is_finite() && instant <= after && adjust < 4 {
        index += 1.0;
        instant = begin + index * every;
        adjust += 1;
    }
    if !instant.is_finite() || instant <= after {
        return None;
    }
    if boundary.end_ms.is_some_and(|end| instant >= end) {
        return None;
    }
    Some(instant)
}

impl WindowProxy {
    /// Proxy around a realm in the small embedder cage.
    ///
    /// # Errors
    /// Returns [`RuntimeError`] when the realm cannot be constructed.
    pub fn new() -> Result<Self, RuntimeError> {
        Self::with_config(embedder_cage())
    }

    /// Proxy around a realm with `config`. [`GcConfig::default`] is the production cage.
    ///
    /// # Errors
    /// Returns [`RuntimeError`] when the realm cannot be constructed.
    pub fn with_config(config: GcConfig) -> Result<Self, RuntimeError> {
        let tier = ScriptTier::default();
        let mut realm = Realm::with_config(config).map_err(RuntimeError::Realm)?;
        ae_jit::configure_script_tier(&mut realm, tier);
        ae_base::phase_trace::record_script_tier(tier.label());
        let console = ConsoleBuffer::default();
        let mut window = Self {
            realm,
            dom: None,
            shared_dom: None,
            dom_view: None,
            style: None,
            transitions_running: false,
            console,
            classic_scripts_prepared: HashSet::new(),
            script_policy: None,
            draining_scripts: false,
            current_script_bridge: false,
            url_base: String::new(),
            inline_module_seq: 0,
            implicit_scripts: ClassicScriptReport::default(),
            animation_clock_ms: 0.0,
            smil_last_tick_ms: -1.0,
            smil_pending_events: Vec::new(),
            smil_scan: None,
            next_major_gc_cells: MAJOR_GC_INITIAL_CELLS,
            next_major_gc_external_bytes: MAJOR_GC_INITIAL_EXTERNAL_BYTES,
            script_tier: tier,
        };
        // Every window captures its own console output; nothing is printed.
        window
            .realm
            .install_console(Box::new(window.console.clone()));
        Ok(window)
    }

    fn major_gc_needed(&self, stats: &ae_gc::GcHeapStats) -> bool {
        stats.live_cells >= self.next_major_gc_cells
            || stats.external_bytes >= self.next_major_gc_external_bytes
    }

    fn ratchet_major_gc_thresholds(&mut self) {
        let after = self.realm.heap_stats();
        self.next_major_gc_cells = after
            .live_cells
            .saturating_mul(2)
            .max(MAJOR_GC_INITIAL_CELLS);
        self.next_major_gc_external_bytes = after
            .external_bytes
            .saturating_mul(2)
            .max(MAJOR_GC_INITIAL_EXTERNAL_BYTES);
    }

    /// Triggers a full major GC synchronously when live cells or external bytes
    /// have crossed their adaptive high-water thresholds, then ratchets both
    /// thresholds to `max(after * 2, initial)`.
    pub fn maybe_collect_major(&mut self) {
        self.compact_after_script();
        let stats = self.realm.heap_stats();
        if !self.major_gc_needed(&stats) {
            return;
        }
        if self.realm.begin_major_collection_incremental().is_ok() {
            let _ = self.realm.process_main_thread_marking_budget(usize::MAX);
            if self.realm.finish_major_remark().is_ok()
                && let Ok((true, _)) = self.realm.sweep_major_step(usize::MAX)
            {
                self.ratchet_major_gc_thresholds();
            }
        }
    }

    /// Compacts what a scavenge inside a script had to leave in place. It is not a
    /// sweep step: the major GC pacing does not change with it.
    fn compact_after_script(&mut self) {
        if self.realm.is_compaction_pending() {
            let _ = self.realm.compact_old_space();
        }
    }

    fn is_major_gc_urgent(&self, stats: &ae_gc::GcHeapStats) -> bool {
        // Bound urgent headroom above the trigger to fixed slack so allocations
        // marked black during an active cycle (or while draining a lazy sweep)
        // cannot exponentially ratchet the adaptive thresholds when a tight
        // mutator outruns the background SATB marker.
        let urgent_cells_limit = self
            .next_major_gc_cells
            .saturating_add(MAJOR_GC_INITIAL_CELLS / 2);
        let urgent_external_limit = self
            .next_major_gc_external_bytes
            .saturating_add(MAJOR_GC_INITIAL_EXTERNAL_BYTES / 4);
        stats.live_cells >= urgent_cells_limit || stats.external_bytes >= urgent_external_limit
    }

    /// Advances split major GC phases incrementally during timers, animation frames,
    /// events, and event-loop turns without stalling the page on a full sweep.
    pub fn step_major_gc(&mut self) {
        self.compact_after_script();
        if self.realm.is_major_sweep_pending() {
            let stats = self.realm.heap_stats();
            let batch = if self.is_major_gc_urgent(&stats) {
                usize::MAX
            } else {
                MAJOR_GC_SWEEP_BATCH
            };
            if let Ok((true, _)) = self.realm.sweep_major_step(batch) {
                self.ratchet_major_gc_thresholds();
            }
            return;
        }

        if self.realm.is_marking_active() {
            let has_more = match self
                .realm
                .process_main_thread_marking_budget(MAJOR_GC_MARK_BATCH)
            {
                Ok((_, more)) => more,
                Err(_) => true,
            };
            if !has_more && self.realm.is_concurrent_marking_idle() {
                if self.realm.finish_major_remark().is_ok() {
                    let _ = self.realm.sweep_major_step(MAJOR_GC_SWEEP_BATCH);
                    if !self.realm.is_major_sweep_pending() {
                        self.ratchet_major_gc_thresholds();
                    }
                }
                return;
            }
            let stats = self.realm.heap_stats();
            if self.is_major_gc_urgent(&stats) {
                self.realm.wait_for_concurrent_marking();
                let _ = self.realm.process_main_thread_marking_budget(usize::MAX);
                if self.realm.finish_major_remark().is_ok() {
                    let _ = self.realm.sweep_major_step(MAJOR_GC_SWEEP_BATCH);
                    if !self.realm.is_major_sweep_pending() {
                        self.ratchet_major_gc_thresholds();
                    }
                }
            }
            return;
        }

        let stats = self.realm.heap_stats();
        if self.major_gc_needed(&stats) {
            let _ = self.realm.begin_major_collection_incremental();
        }
    }

    /// Uses idle time to finish any active major GC cycle or lazy sweep, or start
    /// a cycle when heap occupancy or external bytes crossed threshold.
    pub fn run_idle_gc(&mut self) {
        self.compact_after_script();
        if self.realm.is_major_sweep_pending() {
            if let Ok((true, _)) = self.realm.sweep_major_step(usize::MAX) {
                self.ratchet_major_gc_thresholds();
            }
            return;
        }
        if self.realm.is_marking_active() {
            self.realm.wait_for_concurrent_marking();
            let _ = self.realm.process_main_thread_marking_budget(usize::MAX);
            if self.realm.finish_major_remark().is_ok()
                && let Ok((true, _)) = self.realm.sweep_major_step(usize::MAX)
            {
                self.ratchet_major_gc_thresholds();
            }
            return;
        }
        self.maybe_collect_major();
    }

    /// Charges embedder-owned external bytes (such as decoded images or canvas
    /// surfaces outside the JS External Pointer Table) to the GC heap budget.
    pub const fn set_host_external_bytes(&mut self, bytes: usize) {
        self.realm.set_host_external_bytes(bytes);
    }

    /// Point-in-time JS GC heap telemetry for diagnostics and tests.
    #[must_use]
    pub fn gc_stats(&self) -> ae_gc::GcHeapStats {
        self.realm.heap_stats()
    }

    /// `console` records delivered so far, oldest first.
    ///
    /// Spec: Console Standard §2.1 `Logger`. The returned vector is a snapshot;
    /// later output does not change it.
    #[must_use]
    pub fn console_records(&self) -> Vec<ConsoleRecord> {
        self.console.records.borrow().clone()
    }

    /// Sets the clock `console.time`/`timeLog`/`timeEnd` read, in milliseconds.
    ///
    /// Spec: Console Standard §2.7 leaves the timer implementation defined. The
    /// virtual clock makes durations deterministic: set the value before
    /// `console.time`, advance it, then read the formatted record.
    pub fn set_console_time_ms(&self, ms: f64) {
        self.console.clock_ms.set(ms);
    }

    /// The virtual animation-frame clock, in milliseconds since the time origin.
    ///
    /// Spec: WHATWG HTML, "Animation frames". This is the value the next
    /// frame pump passes to every callback as its `DOMHighResTimeStamp`.
    #[must_use]
    pub fn animation_frame_time(&self) -> f64 {
        self.animation_clock_ms
    }

    /// Advances the virtual clock by one frame and runs the queued
    /// `requestAnimationFrame` callbacks.
    ///
    /// Spec: WHATWG HTML, "update the rendering", step 1, "run the animation
    /// frame callbacks". The clock advances whether or not a callback is
    /// queued, so a timestamp measures rendering opportunities rather than
    /// wall time; every callback of one pump receives the same timestamp and
    /// its `this` value is `undefined`. Update the rendering precedes timer
    /// tasks, so an embedder that also runs timers pumps frames first.
    ///
    /// The cascade is not part of the per-frame contract: this step runs one
    /// style pass only when the host marked the document stale (a DOM mutation,
    /// a CSSOM edit, input state) or a CSS transition is running. An idle frame
    /// therefore does O(1) work, and a frame that only changes text or geometry
    /// defers its restyle to the next style consumer. See
    /// [`dom::StyleInvalidation`].
    ///
    /// Returns the number of callbacks invoked.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Realm`] when the interpreter cannot run.
    pub fn pump_animation_frames(&mut self) -> Result<usize, RuntimeError> {
        self.update_rendering().map(|(frames, _)| frames)
    }

    fn update_rendering(&mut self) -> Result<(usize, bool), RuntimeError> {
        self.animation_clock_ms += ANIMATION_FRAME_INTERVAL_MS;
        // CSS Transitions 2 §2.3: transitions run on the document timeline.
        // Drive it from the frame clock before callbacks, so a transition
        // started by a callback (e.g. followed by an elementFromPoint flush)
        // samples the same instant the callback observed. CSS animations read
        // this same field, so their sampled values advance even on a frame that
        // rebuilds no cascade: the clock is the animation's only state.
        if let Some(document) = &self.dom {
            let document = document
                .try_borrow()
                .map_err(|_| RuntimeError::Dom(ae_dom::DomError::InvalidState))?;
            document.set_transition_time_ms(self.animation_clock_ms);
        }
        let (frames, fonts_ready) = self
            .realm
            .run_rendering_update(self.animation_clock_ms)
            .map_err(RuntimeError::Realm)?;
        // Spec: WHATWG HTML, "update the rendering", step 8 and CSSOM §5.2.
        // The document has no retained computed-style table, so rebuilding the
        // cascade during the update is only needed for work the update itself
        // owns: stepping running CSS transitions (per-element state and
        // `transitionend` completions) and noticing transitions that a
        // style-affecting mutation just started. A page whose frames only
        // change layout (a text run, a scroll) does not restyle here at all;
        // the next real style consumer (paint, layout, a CSSOM read) rebuilds
        // from the live tree and samples the same document clock.
        let toggles = self.flush_details_toggles()? > 0;
        let mut more_work = fonts_ready || toggles;
        if self.style_pass_needed() {
            let (pending_lifecycle, pending_trans) = self.run_style_pass()?;
            more_work |= !pending_lifecycle.is_empty()
                || !pending_trans.is_empty()
                || self.transitions_running;
            self.dispatch_transition_lifecycle(pending_lifecycle)?;
            self.dispatch_transition_ends(pending_trans)?;
        }
        more_work |= self.dispatch_animation_events()?;
        more_work |= self.tick_smil_timeline()?;
        // A transition listener or any earlier callback can have connected a
        // script element; prepare the inline ones now, at this rendering
        // boundary.
        self.drain_inline_pending_scripts()?;
        self.step_major_gc();
        Ok((frames, more_work))
    }

    /// Whether the rendering update owes the document a cascade.
    fn style_pass_needed(&self) -> bool {
        let Some(style) = &self.style else {
            return false;
        };
        if style.is_dirty() || self.transitions_running {
            return true;
        }
        self.dom
            .as_ref()
            .and_then(|document| document.try_borrow().ok())
            .is_some_and(|document| {
                document.has_active_transitions()
                    || document.has_pending_transition_or_animation_events()
            })
    }

    /// Whether the window has queued `requestAnimationFrame` callbacks, active
    /// CSS transitions/animations, active or waiting SMIL animations, or
    /// dirty styles.
    pub fn has_pending_rendering_work(&mut self) -> bool {
        if self.style_pass_needed() || self.realm.has_pending_animation_frames() {
            return true;
        }
        let css_active = self
            .dom
            .as_ref()
            .and_then(|d| d.try_borrow().ok())
            .is_some_and(|d| d.has_active_css_animations());
        css_active || self.smil_work_pending().unwrap_or(false)
    }

    /// Fires trusted `DOMContentLoaded` on `document`, the SVG `load` event
    /// on outermost SVG roots, and trusted `load` on `window`.
    ///
    /// # Errors
    /// Returns [`VmError`] when the realm cannot dispatch.
    pub fn fire_trusted_dom_content_loaded_and_load(&mut self) -> Result<(), VmError> {
        let outcome = self.realm.fire_dom_content_loaded();
        let content_loaded = reconcile_script_drain(outcome, self.drain_inline_pending_scripts());
        self.step_major_gc();
        let svg_load = self.fire_svg_load_events();
        let outcome = self.realm.fire_window_load();
        let window_load = reconcile_script_drain(outcome, self.drain_inline_pending_scripts());
        self.step_major_gc();
        content_loaded?;
        svg_load?;
        window_load
    }

    /// Fires the SVG `load` event at each outermost connected `svg` element
    /// between `DOMContentLoaded` and window `load` (SVG 2, the `SVGElement`
    /// load event; SMIL begins the document timeline at load). One throwing
    /// listener does not stop the others or window `load`, and the first
    /// listener/dispatch error is reported after every event has fired.
    fn fire_svg_load_events(&mut self) -> Result<(), VmError> {
        let Some(document) = &self.dom else {
            return Ok(());
        };
        let roots = {
            let Ok(document) = document.try_borrow() else {
                return Ok(());
            };
            let mut roots = Vec::new();
            let collect = document.visit_shadow_including_elements(|node, _| {
                if document.element_namespace_uri(node)? == Some("http://www.w3.org/2000/svg")
                    && document.element_local_name(node)? == "svg"
                {
                    let nested_svg = document.parent(node)?.is_some_and(|parent| {
                        document.node_type(parent).is_ok_and(|kind| kind == 1)
                            && document.element_namespace_uri(parent).ok().flatten()
                                == Some("http://www.w3.org/2000/svg")
                    });
                    if !nested_svg {
                        roots.push(node);
                    }
                }
                Ok(())
            });
            if collect.is_err() {
                return Ok(());
            }
            roots
        };
        let mut first_error = None;
        for slot in roots {
            if let Err(error) = self.realm.fire_dom_load(dom::pack_primary(slot))
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn flush_details_toggles(&mut self) -> Result<usize, RuntimeError> {
        if self.dom.is_none() {
            return Ok(0);
        }
        self.realm
            .flush_details_toggles()
            .map_err(RuntimeError::Realm)
    }

    /// Runs one full style pass and returns its transition events.
    #[allow(clippy::type_complexity)]
    fn run_style_pass(
        &mut self,
    ) -> Result<
        (
            Vec<(ae_base::NodeSlot, ae_dom::PendingTransitionLifecycle)>,
            Vec<(ae_base::NodeSlot, ae_dom::PendingTransitionEnd)>,
        ),
        RuntimeError,
    > {
        let (Some(view), Some(document_ref), Some(style)) =
            (&self.dom_view, &self.dom, &self.style)
        else {
            return Ok((Vec::new(), Vec::new()));
        };
        let (overrides, adopted) = dom::primary_cssom_state(self.shared_dom.as_ref());
        let (styles, pending_lifecycle, pending_trans, document_active) = {
            let document = document_ref
                .try_borrow()
                .map_err(|_| RuntimeError::Dom(ae_dom::DomError::InvalidState))?;
            let styles = view
                .styles_with_cssom(&document, &overrides, &adopted)
                .map_err(|error| {
                    RuntimeError::Realm(VmError::Host(format!(
                        "rendering style pass failed: {error}"
                    )))
                })?;
            let mut pending_lifecycle = document.drain_pending_transition_lifecycle_events();
            pending_lifecycle.retain(|(slot, _)| document.is_connected(*slot).unwrap_or(false));
            let mut pending_trans = document.drain_pending_transition_events();
            pending_trans.retain(|(slot, _)| document.is_connected(*slot).unwrap_or(false));
            (
                styles,
                pending_lifecycle,
                pending_trans,
                document.has_active_transitions(),
            )
        };
        style.note_build();
        self.transitions_running = styles.transitions_active() || document_active;
        Ok((pending_lifecycle, pending_trans))
    }

    fn dispatch_transition_lifecycle(
        &mut self,
        pending: Vec<(ae_base::NodeSlot, ae_dom::PendingTransitionLifecycle)>,
    ) -> Result<(), RuntimeError> {
        for (slot, event) in pending {
            self.realm
                .fire_transition_event(
                    dom::pack_primary(slot),
                    event.kind.type_name(),
                    &event.property,
                    event.elapsed_seconds,
                    &event.pseudo_element,
                )
                .map_err(RuntimeError::Realm)?;
        }
        self.step_major_gc();
        Ok(())
    }

    /// Fires the queued `transitionend` completions after a style pass.
    fn dispatch_transition_ends(
        &mut self,
        pending: Vec<(ae_base::NodeSlot, ae_dom::PendingTransitionEnd)>,
    ) -> Result<(), RuntimeError> {
        for (slot, event) in pending {
            self.realm
                .fire_transition_end(
                    dom::pack_primary(slot),
                    &event.property,
                    event.elapsed_seconds,
                    &event.pseudo_element,
                )
                .map_err(RuntimeError::Realm)?;
        }
        self.step_major_gc();
        Ok(())
    }

    /// Whether the primary document currently has SMIL animation elements;
    /// cached per DOM mutation epoch so idle pages avoid tree walks.
    fn smil_animations_present(&mut self) -> Result<bool, RuntimeError> {
        let Some(document) = &self.dom else {
            return Ok(false);
        };
        let epoch = self.realm.dom_mutation_epoch();
        if let Some((cached, present)) = self.smil_scan
            && cached == epoch
        {
            return Ok(present);
        }
        let present = {
            let document = document
                .try_borrow()
                .map_err(|_| RuntimeError::Dom(ae_dom::DomError::InvalidState))?;
            dom::svg::smil::document_has_animations(&document).map_err(RuntimeError::Dom)?
        };
        self.smil_scan = Some((epoch, present));
        Ok(present)
    }

    /// Whether SMIL boundaries are still active or ahead, or a truncated tick
    /// left pending timing events.
    fn smil_work_pending(&mut self) -> Result<bool, RuntimeError> {
        if !self.smil_pending_events.is_empty() {
            return Ok(true);
        }
        if !self.smil_animations_present()? {
            return Ok(false);
        }
        let Some(document) = &self.dom else {
            return Ok(false);
        };
        let document = document
            .try_borrow()
            .map_err(|_| RuntimeError::Dom(ae_dom::DomError::InvalidState))?;
        let now = document.smil_time_ms();
        let boundaries = dom::svg::smil::boundaries(&document).map_err(RuntimeError::Dom)?;
        Ok(dom::svg::smil::has_pending_work(
            &boundaries,
            self.smil_last_tick_ms,
            now,
        ))
    }

    /// Dispatches SMIL timing events whose instants were crossed since the
    /// previous rendering update, and reports whether boundaries remain ahead
    /// so the loop keeps producing frames.
    ///
    /// Spec: SMIL Animation §3.6.8 (`beginEvent`, `endEvent`, `repeatEvent`),
    /// sampled on the same document timeline CSS animations use. Each tick
    /// computes crossed repeats directly rather than walking from `begin`; a
    /// large jump dispatches a bounded batch and leaves the remaining crossed
    /// instants for the next frame.
    fn tick_smil_timeline(&mut self) -> Result<bool, RuntimeError> {
        let has_animations = self.smil_animations_present()?;
        if !has_animations && self.smil_pending_events.is_empty() {
            return Ok(false);
        }
        let Some(document) = &self.dom else {
            return Ok(false);
        };
        let prev = self.smil_last_tick_ms;
        let pending_before = std::mem::take(&mut self.smil_pending_events);
        let (events, new_prev, pending_after, pending) = {
            let document = document
                .try_borrow()
                .map_err(|_| RuntimeError::Dom(ae_dom::DomError::InvalidState))?;
            let now = document.smil_time_ms();
            let boundaries = if has_animations {
                dom::svg::smil::boundaries(&document).map_err(RuntimeError::Dom)?
            } else {
                Vec::new()
            };
            let mut events: Vec<SmilEvent> = Vec::with_capacity(MAX_SMIL_EVENTS_PER_TICK);
            let mut pending_iter = pending_before.into_iter();
            while events.len() < MAX_SMIL_EVENTS_PER_TICK {
                let Some(event) = pending_iter.next() else {
                    break;
                };
                events.push(event);
            }
            let mut pending_after: Vec<SmilEvent> = pending_iter.collect();
            let mut truncated = !pending_after.is_empty();
            let mut last_time = prev;
            if !truncated {
                let mut cursors: Vec<SmilCursor<'_>> = boundaries
                    .iter()
                    .filter_map(|boundary| {
                        let cursor = SmilCursor::new(boundary, prev, now);
                        cursor.peek().is_some().then_some(cursor)
                    })
                    .collect();
                while let Some((time, index, kind)) = peek_best_smil(&cursors) {
                    if events.len() >= MAX_SMIL_EVENTS_PER_TICK {
                        truncated = true;
                        // Events sharing the last dispatched instant cannot be
                        // regenerated from `prev` on the next tick, so drain
                        // that instant into the pending queue instead of
                        // exceeding the per-tick cap.
                        if time.total_cmp(&last_time).is_eq() {
                            let mut next = Some((time, index, kind));
                            while let Some((t, idx, k)) = next {
                                if !t.total_cmp(&last_time).is_eq() {
                                    break;
                                }
                                if let Some(at) = cursors[idx].take(k) {
                                    pending_after.push(cursors[idx].event_at(at, k));
                                }
                                next = peek_best_smil(&cursors);
                            }
                        }
                        break;
                    }
                    let Some(at) = cursors[index].take(kind) else {
                        continue;
                    };
                    last_time = at;
                    events.push(cursors[index].event_at(at, kind));
                }
            }
            let new_prev = if truncated { last_time } else { now };
            let pending_work = truncated
                || !pending_after.is_empty()
                || dom::svg::smil::has_pending_work(&boundaries, new_prev, now);
            (events, new_prev, pending_after, pending_work)
        };
        self.smil_last_tick_ms = new_prev;
        self.smil_pending_events = pending_after;
        let fired = !events.is_empty();
        for event in events {
            let (type_name, alias) = event.kind.names();
            self.realm
                .fire_svg_animation_timing_event(
                    dom::pack_primary(event.node),
                    type_name,
                    alias,
                    event.detail,
                    event.elapsed_time_s,
                )
                .map_err(RuntimeError::Realm)?;
        }
        if fired {
            self.step_major_gc();
        }
        Ok(pending || fired)
    }

    fn dispatch_animation_events(&mut self) -> Result<bool, RuntimeError> {
        let Some(document) = &self.dom else {
            return Ok(false);
        };
        let (pending, more_work) = {
            let document = document
                .try_borrow()
                .map_err(|_| RuntimeError::Dom(ae_dom::DomError::InvalidState))?;
            let mut pending = document.drain_pending_animation_events();
            pending.retain(|(slot, _)| document.is_connected(*slot).unwrap_or(false));
            let more_work = !pending.is_empty() || document.has_active_css_animations();
            (pending, more_work)
        };
        if !pending.is_empty() {
            let batch: Vec<(u64, &str, &str, f64, &str)> = pending
                .iter()
                .map(|(slot, event)| {
                    (
                        dom::pack_primary(*slot),
                        event.kind.type_name(),
                        event.animation_name.as_str(),
                        event.elapsed_seconds,
                        event.pseudo_element.as_str(),
                    )
                })
                .collect();
            self.realm
                .fire_animation_events_batch(&batch)
                .map_err(RuntimeError::Realm)?;
            self.step_major_gc();
        }
        Ok(more_work)
    }

    /// Runs one eager style pass when a restyle is pending.
    ///
    /// This is CSSOM's style-recalculation boundary for embedders that present a
    /// frame without going through [`WindowProxy::pump_animation_frames`]: after
    /// mutating the document, a host that keeps a style/layout snapshot asks for
    /// one pass instead of restyling on every mutation. Returns whether a pass
    /// ran.
    ///
    /// Spec: CSSOM §5.2 and WHATWG HTML, "update the rendering".
    ///
    /// # Errors
    /// Returns [`RuntimeError`] when the document borrow or the view's cascade
    /// fails.
    pub fn flush_styles(&mut self) -> Result<bool, RuntimeError> {
        let _ = self.flush_details_toggles()?;
        if !self.style_pass_needed() {
            return Ok(false);
        }
        let (pending_lifecycle, pending_trans) = self.run_style_pass()?;
        self.dispatch_transition_lifecycle(pending_lifecycle)?;
        self.dispatch_transition_ends(pending_trans)?;
        self.dispatch_animation_events()?;
        self.drain_inline_pending_scripts()?;
        Ok(true)
    }

    /// Full style passes this window's rendering-update seam has performed.
    ///
    /// CSSOM and geometry reads rebuild the cascade on their own; they are not
    /// counted here. The counter exists so an embedder (and the tests below) can
    /// prove that an idle rendering update does no style work.
    #[must_use]
    pub fn style_builds(&self) -> u64 {
        self.style
            .as_ref()
            .map_or(0, dom::StyleInvalidation::builds)
    }

    /// Active CSSOM stylesheet overrides (`style.sheet.insertRule` / `deleteRule`)
    /// and `adoptedStyleSheets` for the primary document.
    ///
    /// Spec: CSSOM §6.4.3 & Constructable Stylesheets (`adoptedStyleSheets`).
    #[must_use]
    pub fn cssom_state(
        &self,
    ) -> (
        std::collections::HashMap<ae_base::NodeSlot, String>,
        dom::AdoptedSheetMap,
    ) {
        dom::primary_cssom_state(self.shared_dom.as_ref())
    }

    /// Whether the document's computed style is marked stale.
    ///
    /// Spec: WHATWG HTML, "update the rendering" and CSSOM §5.2. A mutation, a
    /// CSSOM edit, an input state change, or an embedder signal (viewport resize,
    /// a newly settled stylesheet) sets this; a successful style pass clears it.
    #[must_use]
    pub fn style_is_dirty(&self) -> bool {
        self.style
            .as_ref()
            .is_some_and(dom::StyleInvalidation::is_dirty)
    }

    /// Marks the document's computed style stale.
    ///
    /// The runtime's DOM host already does this for every mutation it performs.
    /// An embedder calls it for changes the host cannot see: a viewport or
    /// container size change, a media feature change, or a stylesheet that
    /// arrived outside the document.
    pub fn mark_style_dirty(&self) {
        if let Some(style) = &self.style {
            style.mark_dirty();
        }
    }

    /// Evaluates `source` in this realm.
    ///
    /// The selected [`ScriptTier`] controls whether page scripts run in the
    /// Tier 0 interpreter or through `ae-jit`'s real loop OSR and guarded
    /// regions. Tier 0 is the reference interpreter; scripting results are
    /// identical across tiers because unsupported shapes fall back to Tier 0
    /// and guard failures deopt with exact frame reconstruction.
    ///
    /// Script elements the evaluation connected through the host are prepared
    /// after it returns. Inline elements run; an external source waits for a
    /// caller with a loader ([`WindowProxy::run_pending_scripts_with`]).
    ///
    /// # Errors
    /// Returns the VM error for a syntax error, exception, or host failure. A
    /// dynamic-script preparation failure is reported as
    /// [`VmError::Host`] only when the evaluated source itself succeeded.
    pub fn eval(&mut self, source: &str) -> Result<EvalOutcome, VmError> {
        ae_base::phase_trace::record_script_tier(self.script_tier.label());
        let outcome = ae_jit::eval_script(&mut self.realm, source, self.script_tier);
        reconcile_script_drain(outcome, self.drain_inline_pending_scripts())
    }

    /// Forced page-script execution tier for this window.
    #[must_use]
    pub const fn script_tier(&self) -> ScriptTier {
        self.script_tier
    }

    /// Forces the page-script execution tier for later script evaluations.
    ///
    /// Installs or clears the persistent loop-OSR compiler immediately and
    /// records the selected tier on the active page trace. Guarded regions are
    /// planned for each later classic script evaluation. Use [`ScriptTier`]
    /// `Tier0Interpreter` as the interpreter reference.
    pub fn set_script_tier(&mut self, tier: ScriptTier) {
        self.script_tier = tier;
        ae_jit::configure_script_tier(&mut self.realm, tier);
        ae_base::phase_trace::record_script_tier(tier.label());
    }

    /// Runs every `setTimeout`/`setInterval` callback due at or before
    /// `now_ms`.
    ///
    /// Spec: WHATWG HTML §8.6.1 and §8.4. The clock belongs to the embedder:
    /// the realm never reads the wall clock, so an event loop or conformance
    /// harness that pumps fixed instants is reproducible. `now_ms` is
    /// monotonic for timer purposes; a value behind the last pump is clamped
    /// forward. Callback exceptions are reported in [`TimerOutcome::errors`]
    /// and do not stop the pump.
    ///
    /// Script elements a callback connected are prepared at the end of this
    /// call.
    ///
    /// # Errors
    /// Returns the VM error for a host failure while the interpreter runs.
    pub fn run_due_timers(&mut self, now_ms: i64) -> Result<TimerOutcome, VmError> {
        let outcome = self.realm.run_due_timers(now_ms);
        let res = reconcile_script_drain(outcome, self.drain_inline_pending_scripts());
        self.step_major_gc();
        res
    }

    /// The earliest pending timer deadline, or `None` when no timer is queued.
    ///
    /// A deterministic pump advances its clock to this instant and calls
    /// [`WindowProxy::run_due_timers`]; nothing has to sleep.
    ///
    /// # Errors
    /// Returns the VM error for a host failure while the queue is read.
    pub fn next_timer_deadline(&mut self) -> Result<Option<i64>, VmError> {
        self.realm.next_timer_deadline()
    }

    /// See [`ae_js_vm::Realm::set_remembered_set_verification`].
    pub const fn set_remembered_set_verification(&mut self, enabled: bool) {
        self.realm.set_remembered_set_verification(enabled);
    }

    /// Heap usage and collection counts of this window's realm.
    #[must_use]
    pub fn heap_stats(&self) -> ae_gc::GcHeapStats {
        self.realm.heap_stats()
    }

    /// Monotonic DOM/CSSOM/scroll/canvas mutation epoch reported by the active
    /// DOM host (`0` when no DOM is installed).
    #[must_use]
    pub fn dom_mutation_epoch(&self) -> u64 {
        self.realm.dom_mutation_epoch()
    }

    /// Drains all typed primary-document [`ae_dom::DomDelta`] entries recorded
    /// since the previous drain for incremental style, layout, and accessibility consumers.
    #[must_use]
    pub fn take_dom_deltas(&self) -> Vec<ae_dom::DomDelta> {
        let Some(shared) = &self.shared_dom else {
            return Vec::new();
        };
        shared
            .try_borrow_mut()
            .map(|mut s| s.take_deltas())
            .unwrap_or_default()
    }

    /// Number of typed primary-document [`ae_dom::DomDelta`] entries awaiting draining.
    #[must_use]
    pub fn pending_dom_deltas(&self) -> usize {
        let Some(shared) = &self.shared_dom else {
            return 0;
        };
        shared.try_borrow_mut().map_or(0, |mut s| {
            s.sync_deltas();
            s.pending_deltas_len()
        })
    }

    /// Earliest host timestamp (in milliseconds) at which this window next
    /// needs a wakeup for pending rendering work (queued `requestAnimationFrame`,
    /// active CSS transitions, dirty styles, or exact CSS `@keyframes` lifecycle
    /// event boundaries when `animation*` listeners exist) or due timers, or
    /// `None` when the window is completely idle.
    pub fn next_wake_deadline_ms(&mut self, now_ms: f64) -> Option<f64> {
        if self.style_pass_needed() || self.realm.has_pending_animation_frames() {
            return Some(now_ms);
        }
        let mut earliest = self.realm.next_wake_deadline_ms(now_ms);
        let has_anim_listeners = self.realm.has_animation_event_listeners();
        if let Some(doc_ref) = &self.dom
            && let Ok(doc) = doc_ref.try_borrow()
            && (has_anim_listeners || doc.has_inline_animation_event_handlers())
            && let Some(anim_deadline) = doc.next_animation_event_deadline_ms()
        {
            #[allow(clippy::cast_precision_loss)]
            let deadline = (anim_deadline as f64).max(now_ms);
            earliest = Some(earliest.map_or(deadline, |cur| cur.min(deadline)));
        }
        earliest
    }

    /// Installs the real `localStorage`/`sessionStorage` objects for `context`.
    ///
    /// Spec: WHATWG HTML §12.2.1–3. The realm owns the JavaScript object
    /// capabilities while `context`'s runtime service owns area selection,
    /// transactions, quota, ordering, and event broadcast.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Realm`] when platform object installation fails.
    pub fn install_web_storage(&mut self, context: &StorageContext) -> Result<(), RuntimeError> {
        self.realm
            .install_web_storage(Box::new(RuntimeStorageHost {
                context: context.clone(),
            }))
            .map_err(RuntimeError::Realm)
    }

    /// Installs the embedder transport backing `window.fetch(...)` (WHATWG Fetch §5.6).
    pub fn install_fetch_host(&mut self, host: Box<dyn FetchHost>) {
        self.realm.install_fetch_host(host);
    }

    /// Whether any asynchronous `fetch()` or `XMLHttpRequest` is still pending.
    #[must_use]
    pub fn has_pending_fetches(&self) -> bool {
        self.realm.has_pending_fetches()
    }

    /// Drains ready asynchronous network events into the window realm.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Realm`] when the interpreter fails while dispatching.
    pub fn poll_networking(&mut self) -> Result<usize, RuntimeError> {
        self.realm.poll_networking().map_err(RuntimeError::Realm)
    }

    /// Waits up to `timeout` for the async `FetchHost` to report ready events.
    pub fn wait_for_networking(&mut self, timeout: std::time::Duration) -> bool {
        self.realm.wait_for_networking(timeout)
    }

    /// Installs a closure-backed `FetchHost` on this window's realm.
    pub fn set_fetch_handler(
        &mut self,
        handler: impl FnMut(&HostFetchRequest) -> Result<HostFetchResponse, String> + 'static,
    ) {
        struct ClosureFetchHost<F>(F);
        impl<F> FetchHost for ClosureFetchHost<F>
        where
            F: FnMut(&HostFetchRequest) -> Result<HostFetchResponse, String>,
        {
            fn fetch(&mut self, request: &HostFetchRequest) -> Result<HostFetchResponse, String> {
                (self.0)(request)
            }
        }
        self.realm
            .install_fetch_host(Box::new(ClosureFetchHost(handler)));
    }

    /// Installs a real `document` bound to a fresh [`ae_dom::Document`].
    ///
    /// Spec: WHATWG HTML §7.3 (`Window.document`) and WHATWG DOM §4. The
    /// document starts with the runtime's `<html><body>` skeleton. The realm
    /// owns wrapper capability and identity; this window keeps a shared handle
    /// so embedders can inspect the tree with [`WindowProxy::document`].
    ///
    /// Selector queries are real: `querySelector(All)`, `getElementsByTagName`,
    /// `getElementsByClassName`, `matches`, and `closest` parse with `ae-css` and match
    /// with `ae-style` over this document. CSSOM reads use the live view. Events are
    /// VM-owned: a listener's `currentTarget` and the dispatch path come from
    /// the same wrappers, and the host contributes only `Node.parentNode`.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Dom`] when the document cannot be created, or
    /// [`RuntimeError::Realm`] when platform object installation fails.
    pub fn install_dom(&mut self) -> Result<(), RuntimeError> {
        self.install_dom_with_view(Rc::new(dom::OfflineView))
    }

    /// Install a document whose synchronous CSSOM reads use the embedder's view.
    ///
    /// # Errors
    /// See [`Self::install_dom`].
    pub fn install_dom_with_view(
        &mut self,
        view: Rc<dyn dom::DocumentView>,
    ) -> Result<(), RuntimeError> {
        let (host, document) = dom::RuntimeDomHost::new()?;
        self.install_dom_host(host, document, view)
    }

    /// Installs an already parsed XML document as this window's primary document.
    ///
    /// XML parsing is deliberately completed before realm installation: a parse
    /// failure never leaves a partially mutated document behind. `content_type`
    /// is the response type exposed to DOM APIs and controls the HTML/XML document
    /// distinction together with the XML parse itself.
    ///
    /// # Errors
    /// See [`Self::install_dom`].
    pub fn install_xml_document_with_view(
        &mut self,
        document: Document,
        content_type: &str,
        view: Rc<dyn dom::DocumentView>,
    ) -> Result<(), RuntimeError> {
        let (host, document) = dom::RuntimeDomHost::new_with_xml_document(document, content_type)?;
        self.install_dom_host(host, document, view)
    }

    fn install_dom_host(
        &mut self,
        host: dom::RuntimeDomHost,
        document: dom::DocumentRef,
        view: Rc<dyn dom::DocumentView>,
    ) -> Result<(), RuntimeError> {
        self.dom_view = Some(Rc::clone(&view));
        let style = host.style_invalidation();
        host.set_document_view(view);
        let shared = host.shared_documents();
        self.realm
            .install_dom(Box::new(host))
            .map_err(RuntimeError::Realm)?;
        self.dom = Some(document);
        self.shared_dom = Some(shared);
        // The installed tree has never been styled: the first rendering
        // opportunity must run one pass so running transitions are discovered.
        style.mark_dirty();
        self.style = Some(style);
        self.transitions_running = false;
        self.smil_scan = None;
        self.smil_last_tick_ms = -1.0;
        self.smil_pending_events.clear();
        self.classic_scripts_prepared.clear();
        self.draining_scripts = false;
        self.implicit_scripts = ClassicScriptReport::default();
        // The reflection members must exist before the first page script runs:
        // `script.src = url` has to produce a real `src` attribute for the
        // dynamic-script preparer.
        self.realm
            .eval(scripts::SCRIPT_BRIDGE)
            .map_err(RuntimeError::Realm)?;
        self.current_script_bridge = true;
        Ok(())
    }

    /// Replaces the installed document's children with a parse of `html`.
    ///
    /// Spec: WHATWG HTML §13.2.6 and §7.3. The input is a complete document, not a
    /// fragment: its `<!DOCTYPE>`, `<html>`, `<head>`, `<body>`, `<title>`, comments,
    /// and attributes become real nodes, and no script is executed during parsing.
    /// Embedders drive script execution themselves after the document is loaded.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Dom`] with [`ae_dom::DomError::InvalidState`] when no
    /// document is installed, or the parse/import failure for the markup.
    pub fn set_document_html(&mut self, html: &str) -> Result<(), RuntimeError> {
        let _parse_span = ae_base::phase_trace::span(ae_base::phase_trace::Phase::Parse);
        let document = self
            .dom
            .as_ref()
            .ok_or(RuntimeError::Dom(ae_dom::DomError::InvalidState))?;
        document
            .try_borrow_mut()
            .map_err(|_| RuntimeError::Dom(ae_dom::DomError::InvalidState))?
            .set_document_html(html)?;
        if let Some(shared) = &self.shared_dom
            && let Ok(mut table) = shared.try_borrow_mut()
        {
            table.clear_primary_nested();
        }
        // The whole tree was replaced: the upstream document and the fresh one
        // both need one style pass.
        self.smil_scan = None;
        self.smil_last_tick_ms = -1.0;
        self.smil_pending_events.clear();
        self.mark_style_dirty();
        self.classic_scripts_prepared.clear();
        self.implicit_scripts = ClassicScriptReport::default();
        Ok(())
    }

    /// Whether `host_slot` already has `source` attached as its nested document.
    #[must_use]
    pub fn has_nested_source(&self, host_slot: ae_base::NodeSlot, source: &str) -> bool {
        self.shared_dom
            .as_ref()
            .and_then(|shared| shared.try_borrow().ok())
            .is_some_and(|table| table.has_nested_source(host_slot, source))
    }

    /// Attaches a nested `DocumentRef` (`iframe` / `object`) to `host_slot`
    /// unless `source` is already loaded on that slot (WHATWG HTML §4.8.5, §4.8.7).
    ///
    /// # Errors
    /// Returns [`RuntimeError::Dom`] when no DOM is installed or the document limit is exceeded.
    pub fn attach_nested_document(
        &mut self,
        host_slot: ae_base::NodeSlot,
        source: &str,
        child: dom::DocumentRef,
    ) -> Result<(dom::DocumentRef, bool), RuntimeError> {
        let shared = self
            .shared_dom
            .as_ref()
            .ok_or(RuntimeError::Dom(ae_dom::DomError::InvalidState))?;
        let mut table = shared
            .try_borrow_mut()
            .map_err(|_| RuntimeError::Dom(ae_dom::DomError::InvalidState))?;
        Ok(table.attach_nested_document(host_slot, source, child)?)
    }

    /// Shared handle to the primary installed [`Document`].
    #[must_use]
    pub fn document_ref(&self) -> Option<dom::DocumentRef> {
        self.dom.clone()
    }

    /// Fires a non-bubbling `load` event on `slot` in the primary document.
    ///
    /// Script elements the handler connected are prepared after it returns.
    ///
    /// # Errors
    /// Returns [`VmError`] when an `onload` handler or listener throws. A
    /// dynamic-script preparation failure is reported as [`VmError::Host`] only
    /// when the handler itself succeeded.
    pub fn fire_element_load(&mut self, slot: ae_base::NodeSlot) -> Result<(), VmError> {
        let outcome = self.realm.fire_dom_load(dom::pack_primary(slot));
        let res = reconcile_script_drain(outcome, self.drain_inline_pending_scripts());
        self.step_major_gc();
        res
    }

    /// The installed document, for embedder assertions.
    ///
    /// The borrow is held only while it is alive; JavaScript must not run
    /// during that time. Returns `None` before [`WindowProxy::install_dom`].
    #[must_use]
    pub fn document(&self) -> Option<Ref<'_, Document>> {
        self.dom.as_ref().map(dom::borrow)
    }

    /// Sets the per-eval bytecode instruction budget for this realm.
    ///
    /// [`Realm::set_instruction_fuel`]'s embedder hook. `u64::MAX` (the default)
    /// disables fuel counting for live execution, which uses
    /// [`Self::interrupt_handle`] instead. Test and conformance harnesses use a
    /// finite budget so a runaway test becomes a host error instead of a hung
    /// process.
    pub fn set_instruction_fuel(&mut self, fuel: u64) {
        self.realm.set_instruction_fuel(fuel);
    }

    /// Returns a thread-safe handle a host watchdog or browser process can set
    /// to interrupt running script execution at the next loop back-edge, call
    /// entry, or native iteration loop.
    #[must_use]
    pub fn interrupt_handle(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.realm.interrupt_handle()
    }

    /// Requests interruption of the current or next script execution.
    pub fn request_interrupt(&self) {
        self.realm.request_interrupt();
    }

    /// Clears a pending interrupt request so subsequent evaluations can run.
    pub fn clear_interrupt(&self) {
        self.realm.clear_interrupt();
    }

    /// [`Realm::set_task_deadline`]'s embedder hook. `None` (the default) keeps
    /// timer and animation-frame pumps strictly deterministic.
    pub fn set_task_deadline(&mut self, deadline: Option<std::time::Instant>) {
        self.realm.set_task_deadline(deadline);
    }

    /// [`Realm::set_eval_deadline`]'s embedder hook for hard wall-clock bounds
    /// during interactive probes. `None` (the default) keeps execution strictly
    /// deterministic.
    pub fn set_eval_deadline(&mut self, deadline: Option<std::time::Instant>) {
        self.realm.set_eval_deadline(deadline);
    }

    /// Sets the document base URL relative `new URL(input)` / `URL.parse`
    /// calls resolve against (WHATWG URL §6.1.1).
    ///
    /// The runtime has no navigation layer yet, so the embedder supplies the
    /// base explicitly; an empty string clears it.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Realm`] when `base` is not an absolute URL or
    /// the realm cannot store it.
    pub fn set_url_base(&mut self, base: &str) -> Result<(), RuntimeError> {
        self.realm.set_url_base(base).map_err(RuntimeError::Realm)?;
        self.realm.set_script_referrer(base);
        base.clone_into(&mut self.url_base);
        Ok(())
    }

    /// Sets the referrer string that dynamic `import()` resolves against when called
    /// from a classic script.
    pub fn set_script_referrer(&mut self, referrer: &str) {
        self.realm.set_script_referrer(referrer);
    }

    /// Configures whether cross-origin `Location` navigations record a
    /// [`PendingLocationNavigation`] instead of throwing `SecurityError`
    /// (WHATWG HTML §7.2.4).
    pub fn set_allow_cross_origin_navigation(&mut self, allow: bool) {
        self.realm.set_allow_cross_origin_navigation(allow);
    }

    /// Takes the latest JS-initiated non-fragment `Location` navigation
    /// (`location.href = ...`, `assign`, `replace`, `reload`), if any
    /// (WHATWG HTML §7.2.4).
    #[must_use]
    pub fn take_pending_navigation(&mut self) -> Option<PendingLocationNavigation> {
        self.realm.take_pending_navigation()
    }

    /// Resets `document.readyState` back to `"loading"` and clears any stale
    /// pending navigation (WHATWG HTML §13.2.7).
    pub fn reset_document_ready_state(&mut self) {
        self.realm.reset_document_ready_state();
    }

    /// Installs the embedder loader backing `<script type="module">` and dynamic `import()`.
    pub fn set_module_loader(&mut self, loader: impl Fn(&str) -> Result<String, String> + 'static) {
        self.realm.set_module_loader(loader);
    }

    /// Holds the document's scripts to `policy`. Set it before any of them runs.
    pub fn set_script_policy(&mut self, policy: Rc<dyn ScriptPolicy>) {
        self.realm.set_code_policy(policy.code_policy());
        self.script_policy = Some(policy);
    }

    /// Prepares queued script elements with the inert loader.
    ///
    /// Inline scripts run; external elements stay queued until a caller passes
    /// a loader. The drain is skipped while another drain is running, so a
    /// script evaluation reached from inside it cannot recurse. Counts are
    /// retained for the next explicit [`ClassicScriptReport`].
    fn drain_inline_pending_scripts(&mut self) -> Result<(), RuntimeError> {
        if self.shared_dom.is_none() || self.draining_scripts {
            return Ok(());
        }
        let mut inert = |_: &str| ClassicScriptLoad::Inert;
        let report = self.drain_pending_scripts(&mut inert)?;
        self.implicit_scripts.absorb(report);
        Ok(())
    }
}

/// Preserves the evaluated source's own result while reporting a drain failure.
///
/// A script that threw keeps its exception; the drain failure would otherwise
/// hide the script error the caller asked about.
fn reconcile_script_drain<T>(
    outcome: Result<T, VmError>,
    drain: Result<(), RuntimeError>,
) -> Result<T, VmError> {
    match (outcome, drain) {
        (Ok(value), Ok(())) => Ok(value),
        (Ok(_), Err(error)) => Err(VmError::Host(error.to_string())),
        (Err(error), _) => Err(error),
    }
}

/// Builds a [`WebStorageHost`] adapter over an origin-scoped [`StorageContext`]
/// for embedders wiring `localStorage`/`sessionStorage` directly onto a realm
/// (WHATWG HTML §12.2).
#[must_use]
pub fn web_storage_host(context: &StorageContext) -> Box<dyn WebStorageHost> {
    Box::new(RuntimeStorageHost {
        context: context.clone(),
    })
}

struct RuntimeStorageHost {
    context: StorageContext,
}

impl RuntimeStorageHost {
    fn object(&self, area: WebStorageType) -> Result<WebStorage, WebStorageHostError> {
        let result = match area {
            WebStorageType::Local => self.context.local_storage(),
            WebStorageType::Session => self.context.session_storage(),
        };
        result.map_err(storage_host_error)
    }
}

impl WebStorageHost for RuntimeStorageHost {
    fn indexed_db(&mut self) -> Option<Box<dyn ae_js_vm::IdbHost>> {
        self.context.indexed_db()
    }

    fn open(&mut self, area: WebStorageType) -> Result<(), WebStorageHostError> {
        self.object(area).map(|_| ())
    }

    fn length(&mut self, area: WebStorageType) -> Result<usize, WebStorageHostError> {
        self.object(area)?.length().map_err(storage_host_error)
    }

    fn key(
        &mut self,
        area: WebStorageType,
        index: usize,
    ) -> Result<Option<Vec<u16>>, WebStorageHostError> {
        self.object(area)?.key(index).map_err(storage_host_error)
    }

    fn keys(&mut self, area: WebStorageType) -> Result<Vec<Vec<u16>>, WebStorageHostError> {
        Ok(self
            .object(area)?
            .items()
            .map_err(storage_host_error)?
            .into_iter()
            .map(|item| item.key)
            .collect())
    }

    fn get(
        &mut self,
        area: WebStorageType,
        key: &[u16],
    ) -> Result<Option<Vec<u16>>, WebStorageHostError> {
        self.object(area)?.get(key).map_err(storage_host_error)
    }

    fn set(
        &mut self,
        area: WebStorageType,
        key: &[u16],
        value: &[u16],
    ) -> Result<(), WebStorageHostError> {
        self.object(area)?
            .set(key, value)
            .map_err(storage_host_error)?;
        Ok(())
    }

    fn remove(&mut self, area: WebStorageType, key: &[u16]) -> Result<(), WebStorageHostError> {
        self.object(area)?.remove(key).map_err(storage_host_error)?;
        Ok(())
    }

    fn clear(&mut self, area: WebStorageType) -> Result<(), WebStorageHostError> {
        self.object(area)?.clear().map_err(storage_host_error)?;
        Ok(())
    }
}

fn storage_host_error(error: WebStorageError) -> WebStorageHostError {
    match error {
        WebStorageError::Security(message) => WebStorageHostError::Security(message),
        WebStorageError::Storage(StorageError::QuotaExceeded { used, quota }) => {
            WebStorageHostError::QuotaExceeded { used, quota }
        }
        other => WebStorageHostError::Storage(other.to_string()),
    }
}

impl EventLoop {
    /// Loop whose window uses the small embedder cage.
    ///
    /// # Errors
    /// Returns [`RuntimeError`] when the realm cannot be constructed.
    pub fn new() -> Result<Self, RuntimeError> {
        Self::with_config(embedder_cage())
    }

    /// Loop whose window uses the production cage ([`GcConfig::default`]).
    ///
    /// Page rendering uses this. [`Self::new`] stays on the small embedder cage,
    /// which is too small for a document script that builds a few hundred
    /// elements: the following animation-frame pump then fails to allocate.
    ///
    /// # Errors
    /// Returns [`RuntimeError`] when the realm cannot be constructed.
    pub fn for_document() -> Result<Self, RuntimeError> {
        // Spec: SPEC.md §9 (lazily-committed nursery semi-space). Real document
        // workloads (React 19 / Next.js hydration) allocate tens of thousands of
        // short-lived objects per frame; a 32 MiB lazily-committed nursery
        // semi-space commits zero extra pages on light documents while cutting
        // minor-GC full-heap forwarding scans by 4x on heavy apps.
        Self::with_config(GcConfig {
            nursery_semi_space_bytes: 32 * 1024 * 1024,
            ..GcConfig::default()
        })
    }

    /// Loop whose window uses `config`.
    ///
    /// # Errors
    /// Returns [`RuntimeError`] when the realm cannot be constructed.
    pub fn with_config(config: GcConfig) -> Result<Self, RuntimeError> {
        Ok(Self {
            window: WindowProxy::with_config(config)?,
            queues: std::array::from_fn(|_| VecDeque::new()),
            microtasks: VecDeque::new(),
            storage_context: None,
            performing_checkpoint: false,
            last_exception: None,
            policy: EventLoopPolicy::default(),
            last_trace: EventLoopTrace::default(),
        })
    }

    /// The window's realm wrapper.
    #[must_use]
    pub const fn window(&mut self) -> &mut WindowProxy {
        &mut self.window
    }

    /// Queues `task` on `source`.
    pub fn queue_task(&mut self, source: TaskSource, task: Task) {
        self.queues[source_index(source)].push_back(QueuedWork::Task(task));
    }

    /// Attaches the storage context whose events this loop delivers.
    ///
    /// Spec: WHATWG HTML §12.2.1 step 4 queues storage events on the DOM
    /// manipulation task source. The event loop drains the central context queue
    /// into that task queue instead of delivering synchronously inside `setItem`.
    pub fn attach_storage_context(&mut self, context: StorageContext) {
        self.storage_context = Some(context);
    }

    /// Installs Web Storage in this loop's realm and attaches the same context's
    /// event queue, which is the normal one-window integration path.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Realm`] when platform object installation fails.
    pub fn install_web_storage(&mut self, context: &StorageContext) -> Result<(), RuntimeError> {
        self.window.install_web_storage(context)?;
        self.attach_storage_context(context.clone());
        Ok(())
    }

    /// Queues a microtask source. It runs at the next checkpoint.
    pub fn queue_microtask(&mut self, script: impl Into<String>) {
        self.microtasks.push_back(script.into());
    }

    /// Most recent task or microtask exception from the last [`Self::run_one`].
    #[must_use]
    pub fn last_exception(&self) -> Option<&str> {
        self.last_exception.as_deref()
    }

    /// Runs the update-the-rendering animation-frame step for this loop's window.
    ///
    /// Spec: WHATWG HTML, "update the rendering" step 1, "run the animation
    /// frame callbacks". The rendering update precedes the dequeue of a timer
    /// task, so a caller that owns both pumps frames before it calls
    /// [`EventLoop::run_one`]; this loop does not interleave the two itself.
    ///
    /// Returns the number of callbacks invoked.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Realm`] when the interpreter cannot run.
    pub fn pump_animation_frames(&mut self) -> Result<usize, RuntimeError> {
        self.window.pump_animation_frames()
    }

    /// Advances split major GC work during host idle time.
    pub fn run_idle_gc(&mut self) {
        self.window.run_idle_gc();
    }

    /// Runs one task, or only the checkpoint when every queue is empty.
    ///
    /// Spec: WHATWG HTML, event loop processing model, steps that dequeue a task and
    /// then perform a microtask checkpoint. Update the rendering is not run. A script
    /// exception is [`Turn::Threw`] and does not stop the loop.
    #[must_use]
    pub fn run_one(&mut self) -> Turn {
        self.last_exception = None;
        self.flush_storage_events();
        if self.queues[0].is_empty()
            && self.queues[1].is_empty()
            && let Err(error) = self.window.poll_networking()
        {
            self.last_exception = Some(error.to_string());
        }
        let (work, is_idle) = self.pop_work_with_idle();
        let turn = match work {
            Some(QueuedWork::Task(task)) => match self.window.eval(&task.script) {
                Ok(outcome) => {
                    self.microtasks.extend(task.microtasks);
                    Turn::Completed(outcome)
                }
                Err(error) => {
                    let message = error.to_string();
                    self.last_exception = Some(message.clone());
                    Turn::Threw(message)
                }
            },
            Some(QueuedWork::Storage(event)) => Turn::StorageEvent(event),
            None => Turn::Checkpoint,
        };
        self.checkpoint();
        if is_idle {
            self.window.run_idle_gc();
        } else {
            self.window.step_major_gc();
        }
        turn
    }

    fn flush_storage_events(&mut self) {
        let Some(context) = &self.storage_context else {
            return;
        };
        match context.take_storage_events() {
            Ok(events) => {
                for event in events {
                    self.queues[source_index(TaskSource::DomManipulation)]
                        .push_back(QueuedWork::Storage(event));
                }
            }
            Err(error) => {
                self.last_exception = Some(error.to_string());
            }
        }
    }

    fn pop_work_with_idle(&mut self) -> (Option<QueuedWork>, bool) {
        let idle_idx = source_index(TaskSource::Idle);
        for (idx, queue) in self.queues.iter_mut().enumerate() {
            if let Some(work) = queue.pop_front() {
                return (Some(work), idx == idle_idx);
            }
        }
        (None, true)
    }

    /// Spec: WHATWG HTML, perform a microtask checkpoint.
    ///
    /// Re-entry returns immediately. The queue is not snapshotted, so a microtask
    /// queued before the next pop runs in this checkpoint. Rejected promises and
    /// mutation observers have no registered environment, so those steps are empty.
    fn checkpoint(&mut self) {
        if self.performing_checkpoint {
            return;
        }
        self.performing_checkpoint = true;
        while let Some(script) = self.microtasks.pop_front() {
            if let Err(error) = self.window.eval(&script) {
                self.last_exception = Some(error.to_string());
            }
        }
        self.performing_checkpoint = false;
    }
}

const fn source_index(source: TaskSource) -> usize {
    match source {
        TaskSource::UserInteraction => 0,
        TaskSource::DomManipulation => 1,
        TaskSource::Networking => 2,
        TaskSource::HistoryTraversal => 3,
        TaskSource::Timer => 4,
        TaskSource::Idle => 5,
    }
}

fn embedder_cage() -> GcConfig {
    GcConfig {
        reserved_bytes: 64 * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 2,
    }
}

#[cfg(test)]
mod tests {
    use ae_base::StoragePartitionId;
    use ae_storage::{StorageError, WebStorageKind, WebStorageSet};

    use super::{
        ANIMATION_FRAME_INTERVAL_MS, EventLoop, RuntimeError, ScriptTier, Task, TaskSource, Turn,
        WebStorageError, WebStorageRuntime, WindowProxy,
    };

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn runtime() -> WebStorageRuntime {
        WebStorageRuntime::new(StoragePartitionId::new(1))
    }

    /// Spec: WHATWG HTML, "update the rendering", and CSSOM §5.2 (the style
    /// recalc boundary). An idle rendering update must not run the cascade, a
    /// style-affecting mutation must run it exactly once (coalescing every
    /// mutation since the last pass), and a non-empty-to-non-empty text rewrite
    /// is a layout change (`:empty` cannot flip), not a restyle.
    #[test]
    fn rendering_updates_rebuild_style_only_for_style_changes() -> TestResult {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;

        // Installation leaves one restyle pending; the first frame consumes it.
        window.pump_animation_frames()?;
        assert_eq!(window.style_builds(), 1, "the installed tree restyles once");
        assert!(!window.style_is_dirty());

        // Idle frames are O(1): no mutation, no transition, no style pass.
        window.pump_animation_frames()?;
        window.pump_animation_frames()?;
        assert_eq!(
            window.style_builds(),
            1,
            "an idle rendering update must not rebuild styles"
        );

        // Two mutations before one rendering update coalesce into exactly one
        // rebuild, and the frame after it does nothing.
        window.eval(
            "document.body.setAttribute('class', 'stage');
             document.body.setAttribute('data-frame', '12');",
        )?;
        window.pump_animation_frames()?;
        assert_eq!(window.style_builds(), 2, "a DOM mutation rebuilds once");
        window.pump_animation_frames()?;
        assert_eq!(
            window.style_builds(),
            2,
            "a repeated idle update must not rebuild again"
        );

        // Setting the first text on an empty element flips `:empty`, which the
        // cascade can match (Selectors 4 §13.1).
        window.eval("document.body.textContent = 'one'")?;
        window.pump_animation_frames()?;
        assert_eq!(window.style_builds(), 3, "`:empty` can flip on new text");

        // Replacing one non-empty run with another cannot change any selector,
        // so the animation loop that rewrites a label does not restyle.
        window.eval("document.body.textContent = 'two'")?;
        window.pump_animation_frames()?;
        assert_eq!(
            window.style_builds(),
            3,
            "a text rewrite that keeps `:empty` false is a layout change"
        );

        // Removing the last text flips `:empty` back.
        window.eval("document.body.textContent = ''")?;
        window.pump_animation_frames()?;
        assert_eq!(window.style_builds(), 4, "removing the text restyles");
        Ok(())
    }

    /// Spec: CSS Transitions 2 §§2.4–2.5 and §4. A running transition must be
    /// sampled every animation frame (its active phase and completion are
    /// document state), and the pump must stop restyling once it finishes.
    #[test]
    fn running_transitions_keep_sampling_and_then_settle() -> TestResult {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        window.pump_animation_frames()?;

        window.eval(
            "var host = document.createElement('div');
             host.setAttribute('style', 'transition: opacity 50ms linear; opacity: 1');
             document.body.appendChild(host);",
        )?;
        // The first pass records the before-change opacity as the transition
        // baseline; a change is only a transition when the cascade sees both.
        window.pump_animation_frames()?;
        let started = window.style_builds();
        window
            .eval("host.setAttribute('style', 'transition: opacity 50ms linear; opacity: 0.2')")?;
        for _ in 0..6 {
            window.pump_animation_frames()?;
        }
        let sampled = window.style_builds();
        assert!(
            sampled > started + 1,
            "a running transition is sampled again on later frames ({started} -> {sampled})"
        );

        // 50 ms at 60 Hz finishes inside six frames; the next updates are idle.
        for _ in 0..4 {
            window.pump_animation_frames()?;
        }
        assert_eq!(
            window.style_builds(),
            sampled,
            "a finished transition stops forcing style passes"
        );
        Ok(())
    }

    #[test]
    fn keyframe_events_advance_without_recascading() -> TestResult {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        window.set_document_html("<style>@keyframes fade { from { opacity:0 } to { opacity:1 } } div { animation:fade 40ms linear 2 }</style><div id='box'></div>")?;
        window.eval(
            "var events = []; var box = document.getElementById('box');
            for (const type of ['animationstart','animationiteration','animationend']) {
                box.addEventListener(type, e => events.push(e.type));
            }",
        )?;
        for _ in 0..8 {
            window.pump_animation_frames()?;
        }
        assert_eq!(
            window.eval("events.join(',')")?.value,
            "animationstart,animationiteration,animationend"
        );
        assert_eq!(window.style_builds(), 1);
        Ok(())
    }

    #[test]
    fn a_released_live_range_reports_not_found_to_script() -> TestResult {
        use ae_dom::LiveRangeId;

        let mut window = super::WindowProxy::new()?;
        window.install_dom()?;
        window.eval(
            "var staleRange = document.createRange();
             staleRange.setStart(document, 0);",
        )?;
        let document = window
            .dom
            .clone()
            .ok_or_else(|| std::io::Error::other("window has no document"))?;

        // The wrapper reaches the host while the range is live.
        assert_eq!(
            window.eval("staleRange.startContainer === document")?.value,
            "true"
        );

        // The first live range of a fresh document is registry slot 0 at
        // generation 1, and `LiveRangeId::packed` is `(generation << 32) | index`.
        let first = LiveRangeId::unpacked(1_u64 << 32);
        document.borrow_mut().release_range(first)?;
        assert!(document.borrow().range(first).is_err());

        for call in [
            "var ignored = staleRange.startContainer; return 'no throw';",
            "staleRange.cloneRange(); return 'no throw';",
            "staleRange.detach(); return 'no throw';",
        ] {
            let script = format!(
                "(function () {{ try {{ {call} }} catch (error) {{ return error.name; }} }})()"
            );
            assert_eq!(window.eval(&script)?.value, "NotFoundError", "{call}");
        }
        Ok(())
    }

    #[test]
    fn microtasks_run_before_the_next_task() -> Result<(), RuntimeError> {
        let mut event_loop = EventLoop::new()?;
        event_loop.queue_task(
            TaskSource::Timer,
            Task {
                script: "var x = 1; x".to_owned(),
                microtasks: vec!["x = x + 1".to_owned()],
            },
        );
        event_loop.queue_task(
            TaskSource::Timer,
            Task {
                script: "x".to_owned(),
                microtasks: Vec::new(),
            },
        );
        let first = event_loop.run_one();
        assert!(matches!(first, Turn::Completed(ref outcome) if outcome.value == "1"));
        let second = event_loop.run_one();
        assert!(matches!(second, Turn::Completed(ref outcome) if outcome.value == "2"));
        Ok(())
    }

    #[test]
    fn queued_microtask_runs_before_a_later_task() -> Result<(), RuntimeError> {
        let mut event_loop = EventLoop::new()?;
        event_loop.queue_microtask("var z = 1");
        let checkpoint = event_loop.run_one();
        assert!(matches!(checkpoint, Turn::Checkpoint));
        event_loop.queue_task(
            TaskSource::DomManipulation,
            Task {
                script: "z".to_owned(),
                microtasks: Vec::new(),
            },
        );
        let turn = event_loop.run_one();
        assert!(matches!(turn, Turn::Completed(ref outcome) if outcome.value == "1"));
        Ok(())
    }

    #[test]
    fn user_interaction_runs_before_idle() -> Result<(), RuntimeError> {
        let mut event_loop = EventLoop::new()?;
        event_loop.queue_task(
            TaskSource::Idle,
            Task {
                script: "'idle'".to_owned(),
                microtasks: Vec::new(),
            },
        );
        event_loop.queue_task(
            TaskSource::UserInteraction,
            Task {
                script: "'ui'".to_owned(),
                microtasks: Vec::new(),
            },
        );
        let first = event_loop.run_one();
        assert!(matches!(first, Turn::Completed(ref outcome) if outcome.value == "ui"));
        let second = event_loop.run_one();
        assert!(matches!(second, Turn::Completed(ref outcome) if outcome.value == "idle"));
        Ok(())
    }

    #[test]
    fn thrown_task_does_not_queue_its_microtasks() -> Result<(), RuntimeError> {
        let mut event_loop = EventLoop::new()?;
        event_loop.queue_task(
            TaskSource::Networking,
            Task {
                script: "var bad = 0; throw 1".to_owned(),
                microtasks: vec!["bad = 2".to_owned()],
            },
        );
        event_loop.queue_task(
            TaskSource::Networking,
            Task {
                script: "bad".to_owned(),
                microtasks: Vec::new(),
            },
        );
        let failed = event_loop.run_one();
        assert!(matches!(failed, Turn::Threw(_)));
        let next = event_loop.run_one();
        assert!(matches!(next, Turn::Completed(ref outcome) if outcome.value == "0"));
        Ok(())
    }

    #[derive(Debug)]
    struct TestFailure(&'static str);

    impl std::fmt::Display for TestFailure {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str(self.0)
        }
    }

    impl std::error::Error for TestFailure {}

    #[test]
    fn web_storage_area_selection_and_isolation_are_correct() -> TestResult {
        let runtime = runtime();
        let first = runtime.create_top_level_context("https://example.com/one")?;
        let second = runtime.create_top_level_context("https://example.com/two")?;
        let nested = runtime
            .create_context_in_traversable("https://example.com/frame", first.traversable()?)?;
        let other_origin = runtime.create_top_level_context("https://other.example/")?;

        first
            .local_storage()?
            .set(&units("shared"), &units("local"))?;
        first
            .session_storage()?
            .set(&units("shared"), &units("session"))?;
        assert_eq!(
            second.local_storage()?.get(&units("shared"))?,
            Some(units("local"))
        );
        assert_eq!(second.session_storage()?.get(&units("shared"))?, None);
        assert_eq!(
            nested.session_storage()?.get(&units("shared"))?,
            Some(units("session"))
        );
        assert_eq!(other_origin.local_storage()?.get(&units("shared"))?, None);
        Ok(())
    }

    #[test]
    fn web_storage_ordering_and_exact_utf16_round_trip() -> TestResult {
        let runtime = runtime();
        let context = runtime.create_top_level_context("https://example.com/")?;
        let storage = context.local_storage()?;
        storage.set(&units("b"), &units("one"))?;
        storage.set(&units("a"), &units("two"))?;
        storage.set(&units("b"), &units("changed"))?;
        storage.remove(&units("a"))?;
        storage.set(&units("a"), &units("again"))?;
        assert_eq!(storage.key(0)?, Some(units("b")));
        assert_eq!(storage.key(1)?, Some(units("a")));
        assert_eq!(storage.get(&units("b"))?, Some(units("changed")));

        let empty: [u16; 0] = [];
        let lone_key = [0xD800_u16];
        let lone_value = [0xDC00_u16];
        let astral = units("😀");
        storage.set(&empty, &lone_value)?;
        storage.set(&lone_key, &astral)?;
        assert_eq!(storage.get(&empty)?, Some(lone_value.to_vec()));
        assert_eq!(storage.get(&lone_key)?, Some(astral));
        assert_eq!(storage.length()?, 4);
        Ok(())
    }

    #[test]
    fn web_storage_quota_failure_is_atomic_and_independent_per_bottle() -> TestResult {
        let calibration = runtime();
        let calibration_context = calibration.create_top_level_context("https://example.com/")?;
        let calibration_storage = calibration_context.local_storage()?;
        calibration_storage.set(&units("key"), &[])?;
        let empty_usage = calibration.bottle_usage(&calibration_storage)?;
        calibration_storage.set(&units("key"), &[0x20])?;
        let filled_usage = calibration.bottle_usage(&calibration_storage)?;
        assert!(filled_usage > empty_usage);
        let quota = filled_usage
            .checked_sub(1)
            .ok_or(TestFailure("calibrated storage usage underflowed"))?;

        let limited = WebStorageRuntime::with_quotas(StoragePartitionId::new(2), u64::MAX, quota);
        let context = limited.create_top_level_context("https://example.com/")?;
        let storage = context.local_storage()?;
        storage.set(&units("key"), &[])?;
        let Err(error) = storage.set(&units("key"), &[0x20]) else {
            return Err(Box::new(TestFailure(
                "oversized write unexpectedly succeeded",
            )));
        };
        assert!(matches!(
            error,
            WebStorageError::Storage(StorageError::QuotaExceeded { .. })
        ));
        assert_eq!(storage.get(&units("key"))?, Some(Vec::new()));

        let other = limited.create_top_level_context("https://x.co/")?;
        other.local_storage()?.set(&units("key"), &[])?;
        assert_eq!(other.local_storage()?.length()?, 1);
        Ok(())
    }

    #[test]
    fn session_storage_copy_is_ordered_and_then_independent() -> TestResult {
        let runtime = runtime();
        let opener = runtime.create_top_level_context("https://example.com/")?;
        let source = opener.session_storage()?;
        source.set(&units("first"), &units("1"))?;
        source.set(&units("second"), &units("2"))?;

        let auxiliary = runtime.create_auxiliary_context("https://example.com/aux", &opener)?;
        let copied = auxiliary.session_storage()?;
        assert_eq!(copied.key(0)?, Some(units("first")));
        assert_eq!(copied.key(1)?, Some(units("second")));
        assert_eq!(copied.get(&units("second"))?, Some(units("2")));

        source.set(&units("second"), &units("source-change"))?;
        copied.set(&units("first"), &units("copy-change"))?;
        assert_eq!(source.get(&units("first"))?, Some(units("1")));
        assert_eq!(copied.get(&units("second"))?, Some(units("2")));
        assert_eq!(copied.get(&units("first"))?, Some(units("copy-change")));
        Ok(())
    }

    #[test]
    fn storage_events_broadcast_only_to_other_equivalent_holders() -> TestResult {
        let runtime = runtime();
        let source_context = runtime.create_top_level_context("https://example.com/source")?;
        let target_context = runtime.create_top_level_context("https://example.com/target")?;
        let unopened_context = runtime.create_top_level_context("https://example.com/unopened")?;
        let target = target_context.local_storage()?;
        let source = source_context.local_storage()?;

        assert_eq!(
            source.set(&units("key"), &units("new"))?,
            WebStorageSet::Added
        );
        assert_eq!(source_context.pending_storage_events()?, 0);
        assert_eq!(unopened_context.pending_storage_events()?, 0);
        assert_eq!(target_context.pending_storage_events()?, 1);

        assert_eq!(
            source.set(&units("key"), &units("new"))?,
            WebStorageSet::Unchanged
        );
        source.set(&units("other"), &units("x"))?;
        source.remove(&units("key"))?;
        source.clear()?;
        source.clear()?;

        let events = target_context.take_storage_events()?;
        assert_eq!(events.len(), 4);
        let first = events.first().ok_or(TestFailure("missing set event"))?;
        assert_eq!(first.type_name, "storage");
        assert_eq!(first.key, Some(units("key")));
        assert_eq!(first.old_value, None);
        assert_eq!(first.new_value, Some(units("new")));
        assert_eq!(first.url, "https://example.com/source");
        let first_area = first
            .storage_area
            .as_ref()
            .ok_or(TestFailure("missing storageArea"))?;
        assert_eq!(first_area, &target);
        assert_eq!(first_area.context(), target_context.id());
        assert_eq!(first_area.kind(), WebStorageKind::Local);
        assert!(!first.event.bubbles);
        assert!(!first.event.cancelable);

        assert_eq!(
            events.get(1).map(|event| event.key.clone()),
            Some(Some(units("other")))
        );
        let removal = events.get(2).ok_or(TestFailure("missing remove event"))?;
        assert_eq!(removal.key, Some(units("key")));
        assert_eq!(removal.old_value, Some(units("new")));
        assert_eq!(removal.new_value, None);
        let clear = events.get(3).ok_or(TestFailure("missing clear event"))?;
        assert_eq!(clear.key, None);
        assert_eq!(clear.old_value, None);
        assert_eq!(clear.new_value, None);
        assert_eq!(target_context.pending_storage_events()?, 0);
        Ok(())
    }

    #[test]
    fn session_storage_events_do_not_cross_traversables() -> TestResult {
        let runtime = runtime();
        let first = runtime.create_top_level_context("https://example.com/")?;
        let nested = runtime
            .create_context_in_traversable("https://example.com/frame", first.traversable()?)?;
        let other_tab = runtime.create_top_level_context("https://example.com/")?;
        let _nested_holder = nested.session_storage()?;
        let _other_tab_holder = other_tab.session_storage()?;

        first
            .session_storage()?
            .set(&units("session-key"), &units("value"))?;
        assert_eq!(nested.pending_storage_events()?, 1);
        assert_eq!(other_tab.pending_storage_events()?, 0);
        Ok(())
    }

    #[test]
    fn opaque_origins_and_disabled_storage_throw_security_errors() -> TestResult {
        let runtime = runtime();
        let opaque = runtime.create_top_level_context("mailto:user@example.com")?;
        assert!(matches!(
            opaque.local_storage(),
            Err(WebStorageError::Security(_))
        ));

        let context = runtime.create_top_level_context("https://example.com/")?;
        let storage = context.local_storage()?;
        storage.set(&units("key"), &units("value"))?;
        runtime.set_storage_enabled(false)?;
        assert!(matches!(
            storage.length(),
            Err(WebStorageError::Security(_))
        ));
        runtime.set_storage_enabled(true)?;
        assert_eq!(storage.get(&units("key"))?, Some(units("value")));
        Ok(())
    }

    #[test]
    fn storage_events_are_delivered_as_dom_manipulation_turns() -> TestResult {
        let runtime = runtime();
        let source_context = runtime.create_top_level_context("https://example.com/source")?;
        let target_context = runtime.create_top_level_context("https://example.com/target")?;
        let mut target_loop = EventLoop::new()?;
        target_loop.install_web_storage(&target_context)?;
        target_loop.window().eval("localStorage")?;
        assert!(matches!(target_loop.run_one(), Turn::Checkpoint));

        source_context
            .local_storage()?
            .set(&units("event-key"), &units("event-value"))?;
        let turn = target_loop.run_one();
        let Turn::StorageEvent(event) = turn else {
            return Err(Box::new(TestFailure("storage event did not run as a task")));
        };
        assert_eq!(event.key, Some(units("event-key")));
        assert_eq!(event.new_value, Some(units("event-value")));
        assert!(matches!(target_loop.run_one(), Turn::Checkpoint));
        Ok(())
    }

    #[test]
    fn url_base_feeds_relative_url_resolution() -> TestResult {
        let mut event_loop = EventLoop::new()?;
        let window = event_loop.window();
        assert_eq!(window.eval("typeof URL")?.value, "function");
        assert_eq!(window.eval("URL.canParse('/relative')")?.value, "false");
        window.set_url_base("https://example.com/dir/page?q=1")?;
        assert_eq!(
            window.eval("new URL('child').href")?.value,
            "https://example.com/dir/child"
        );
        assert_eq!(
            window.eval("new URL('/root').origin")?.value,
            "https://example.com"
        );
        assert_eq!(
            window
                .eval("new URLSearchParams(new URL('?a=1').search).get('a')")?
                .value,
            "1"
        );
        window.set_url_base("")?;
        assert_eq!(window.eval("URL.canParse('/relative')")?.value, "false");
        assert!(window.set_url_base("::::").is_err());
        Ok(())
    }

    #[test]
    fn javascript_storage_objects_methods_properties_and_unicode_are_real() -> TestResult {
        let runtime = runtime();
        let context = runtime.create_top_level_context("https://example.com/")?;
        let mut event_loop = EventLoop::new()?;
        event_loop.install_web_storage(&context)?;
        let window = event_loop.window();

        for source in [
            "typeof localStorage === 'object'",
            "typeof sessionStorage === 'object'",
            "localStorage === localStorage",
            "sessionStorage === sessionStorage",
            "localStorage !== sessionStorage",
            "Object.getPrototypeOf(localStorage) === Storage.prototype",
            "typeof localStorage.getItem === 'function'",
        ] {
            assert_eq!(window.eval(source)?.value, "true", "{source}");
        }
        window.eval("localStorage.setItem('first', '1')")?;
        assert_eq!(window.eval("localStorage.getItem('first')")?.value, "1");
        assert_eq!(window.eval("localStorage.first")?.value, "1");
        window.eval("localStorage.second = 'two'")?;
        assert_eq!(window.eval("localStorage['second']")?.value, "two");
        assert_eq!(window.eval("localStorage.length")?.value, "2");
        assert_eq!(window.eval("localStorage.key(0)")?.value, "first");
        assert_eq!(window.eval("localStorage.key(1)")?.value, "second");
        assert_eq!(window.eval("localStorage.key(2) === null")?.value, "true");
        window.eval("localStorage['😀'] = 'astral'")?;
        assert_eq!(window.eval("localStorage.getItem('😀')")?.value, "astral");
        assert_eq!(
            window.eval("localStorage.missing === undefined")?.value,
            "true"
        );
        assert_eq!(
            window
                .eval("localStorage.getItem('missing') === null")?
                .value,
            "true"
        );
        assert_eq!(
            window.eval("Object.keys(localStorage).join('|')")?.value,
            "first|second|😀"
        );

        window.eval("localStorage.setItem('getItem', 'hidden')")?;
        assert_eq!(
            window.eval("typeof localStorage.getItem")?.value,
            "function"
        );
        assert_eq!(
            window.eval("localStorage.getItem('getItem')")?.value,
            "hidden"
        );
        assert!(
            !window
                .eval("Object.keys(localStorage).join('|')")?
                .value
                .contains("getItem")
        );

        window.eval("delete localStorage.second")?;
        assert_eq!(
            window
                .eval("localStorage.getItem('second') === null")?
                .value,
            "true"
        );
        window.eval("Object.defineProperty(localStorage, 'defined', { value: 42 })")?;
        assert_eq!(window.eval("localStorage.getItem('defined')")?.value, "42");
        window.eval("localStorage.clear()")?;
        assert_eq!(window.eval("localStorage.length")?.value, "0");
        Ok(())
    }

    #[test]
    fn javascript_storage_getter_throws_security_for_opaque_origin() -> TestResult {
        let runtime = runtime();
        let context = runtime.create_top_level_context("mailto:user@example.com")?;
        let mut event_loop = EventLoop::new()?;
        event_loop.install_web_storage(&context)?;
        let result = event_loop.window().eval("localStorage");
        assert!(matches!(
            result,
            Err(ae_js_vm::VmError::Exception { ref name, .. }) if name == "SecurityError"
        ));
        Ok(())
    }

    #[test]
    fn console_output_is_captured_not_printed() -> TestResult {
        let mut window = super::WindowProxy::new()?;
        window.eval("console.log('boot %d', 7); console.warn('careful')")?;
        let records = window.console_records();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].level, ae_js_vm::ConsoleLevel::Log);
        assert_eq!(records[0].text, "boot 7");
        assert_eq!(records[1].level, ae_js_vm::ConsoleLevel::Warn);
        assert_eq!(records[1].text, "careful");
        // A second read returns the same snapshot, so callers can poll.
        assert_eq!(window.console_records().len(), 2);
        Ok(())
    }

    #[test]
    fn console_timers_read_the_virtual_clock() -> TestResult {
        let mut window = super::WindowProxy::new()?;
        window.set_console_time_ms(10.0);
        window.eval("console.time('work')")?;
        window.set_console_time_ms(14.5);
        window.eval("console.timeEnd('work')")?;
        let records = window.console_records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].level, ae_js_vm::ConsoleLevel::TimeEnd);
        assert_eq!(records[0].text, "work: 4.5 ms");
        Ok(())
    }

    #[test]
    fn console_previews_a_live_dom_node() -> TestResult {
        let mut window = super::WindowProxy::new()?;
        window.install_dom()?;
        window.eval(
            "var host = document.createElement('div');
             host.id = 'app';
             document.body.appendChild(host);
             console.log(document.body, host, document);",
        )?;
        let texts: Vec<String> = window
            .console_records()
            .into_iter()
            .map(|record| record.text)
            .collect();
        assert_eq!(texts, vec!["<body> <div> #document"]);
        Ok(())
    }

    #[test]
    fn window_timers_run_on_the_embedder_clock_and_see_the_document() -> TestResult {
        let mut window = WindowProxy::with_config(ae_gc::GcConfig::default())?;
        window.install_dom()?;
        window.eval(
            "var seen = null;
             document.body.setAttribute('data-timer', 'pending');
             setTimeout(function () {
               seen = document.body.getAttribute('data-timer');
               document.body.setAttribute('data-timer', 'done');
             }, 10);",
        )?;
        // The callback waits for the embedder's clock; nothing runs during eval.
        assert_eq!(window.eval("seen === null")?.value, "true");
        assert_eq!(window.next_timer_deadline()?, Some(10));
        let outcome = window.run_due_timers(10)?;
        assert_eq!(outcome.fired, 1);
        assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
        assert_eq!(window.eval("seen")?.value, "pending");
        assert_eq!(
            window
                .eval("document.body.getAttribute('data-timer')")?
                .value,
            "done"
        );
        assert_eq!(window.next_timer_deadline()?, None);
        Ok(())
    }

    /// Spec: WHATWG HTML, "Animation frames". `requestAnimationFrame` is a
    /// `Window` member, so it exists before any document is installed, and the
    /// timestamp is the host's virtual clock rather than wall time.
    #[test]
    fn animation_frames_run_on_the_host_virtual_clock() -> TestResult {
        let mut window = WindowProxy::new()?;
        assert_eq!(
            window.eval("typeof requestAnimationFrame")?.value,
            "function"
        );
        assert_eq!(
            window.eval("typeof cancelAnimationFrame")?.value,
            "function"
        );
        window.eval(
            "var stamp = -1;
             requestAnimationFrame(function (now) { stamp = now; });",
        )?;
        assert_eq!(window.animation_frame_time(), 0.0);
        assert_eq!(window.pump_animation_frames()?, 1);
        assert_eq!(window.animation_frame_time(), ANIMATION_FRAME_INTERVAL_MS);
        assert_eq!(
            window.eval("stamp")?.value,
            ANIMATION_FRAME_INTERVAL_MS.to_string()
        );
        // The queue drained; the clock still advances by exactly one frame.
        assert_eq!(window.pump_animation_frames()?, 0);
        assert_eq!(
            window.animation_frame_time(),
            2.0 * ANIMATION_FRAME_INTERVAL_MS
        );
        Ok(())
    }

    /// Spec: WHATWG HTML, "Animation frames". `cancelAnimationFrame` marks the
    /// queued callback, so it never runs, and a later frame is unaffected.
    #[test]
    fn cancelled_animation_frames_never_run() -> TestResult {
        let mut window = WindowProxy::new()?;
        window.eval(
            "var ran = 0;
             var first = requestAnimationFrame(function () { ran += 1; });
             cancelAnimationFrame(first);
             requestAnimationFrame(function () { ran += 10; });",
        )?;
        assert_eq!(window.pump_animation_frames()?, 1);
        assert_eq!(window.eval("ran")?.value, "10");
        Ok(())
    }

    /// Spec: WHATWG HTML, "update the rendering" step 1. Update the rendering
    /// precedes the dequeue of a timer task, so the frame pump is what makes a
    /// callback visible to the next timer task.
    #[test]
    fn animation_frames_pump_before_the_next_timer_task() -> TestResult {
        let mut event_loop = EventLoop::new()?;
        event_loop.queue_task(
            TaskSource::Timer,
            Task {
                script: "var order = [];
                         requestAnimationFrame(function () { order.push('frame'); });"
                    .to_owned(),
                microtasks: Vec::new(),
            },
        );
        assert!(matches!(event_loop.run_one(), Turn::Completed(_)));
        event_loop.queue_task(
            TaskSource::Timer,
            Task {
                script: "order.push('timer'); order.join(',')".to_owned(),
                microtasks: Vec::new(),
            },
        );
        assert_eq!(event_loop.pump_animation_frames()?, 1);
        let turn = event_loop.run_one();
        assert!(
            matches!(turn, Turn::Completed(ref outcome) if outcome.value == "frame,timer"),
            "timer task must observe the frame callback first: {turn:?}"
        );
        Ok(())
    }

    #[test]
    fn runtime_exposes_match_media_events_anchor_utils_scroll_name_and_canvas2d() -> TestResult {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        let out = window.eval(
            "var mql = matchMedia('(min-width: 1px)'); \
             var mqlEvents = []; \
             var cb = function (e) { mqlEvents.push(e.type + ':' + (e.currentTarget === mql)); }; \
             mql.addEventListener('change', cb); \
             mql.dispatchEvent(new Event('change')); \
             mql.removeEventListener('change', cb); \
             mql.dispatchEvent(new Event('change')); \
             var legacy = 0; \
             var legacyCb = function () { legacy += 1; }; \
             mql.addListener(legacyCb); \
             mql.dispatchEvent(new Event('change')); \
             mql.removeListener(legacyCb); \
             mql.dispatchEvent(new Event('change')); \
             var a = document.createElement('a'); \
             a.setAttribute('href', 'https://example.com:8443/docs/page?q=1#sec'); \
             var anchorOut = [a.origin, a.protocol, a.hostname, a.port, a.pathname, a.search, a.hash, a.toString()].join('|'); \
             var named = document.createElement('input'); \
             named.setAttribute('name', 'token'); \
             document.body.appendChild(named); \
             var nameCountBefore = document.getElementsByName('token').length; \
             named.setAttribute('name', 'other'); \
             var nameCountAfter = document.getElementsByName('token').length; \
             scrollTo(12, 48); \
             scrollBy(3, 2); \
             var scrollOut = [scrollX, scrollY, pageXOffset, pageYOffset].join(','); \
             var c1 = document.createElement('canvas'); \
             c1.width = 16; c1.height = 16; \
             var ctx1 = c1.getContext('2d'); \
             ctx1.save(); \
             ctx1.translate(2, 2); \
             ctx1.strokeStyle = '#ff0000'; \
             ctx1.lineWidth = 4; \
             ctx1.lineCap = 'round'; \
             ctx1.beginPath(); \
             ctx1.moveTo(0, 4); \
             ctx1.lineTo(10, 4); \
             ctx1.stroke(); \
             ctx1.restore(); \
             var c2 = document.createElement('canvas'); \
             c2.width = 16; c2.height = 16; \
             var ctx2 = c2.getContext('2d'); \
             ctx2.globalCompositeOperation = 'lighter'; \
             ctx2.drawImage(c1, 0, 0); \
             var px = ctx2.getImageData(6, 6, 1, 1).data; \
             [mqlEvents.join(',') + ':' + legacy, anchorOut, nameCountBefore + '->' + nameCountAfter, scrollOut, px[0] + ',' + px[3]].join(' || ')",
        )?;
        assert_eq!(
            out.value,
            "change:true:1 || https://example.com:8443|https:|example.com|8443|/docs/page|?q=1|#sec|https://example.com:8443/docs/page?q=1#sec || 1->0 || 15,50,15,50 || 255,255"
        );
        // Canvas 2D state persists across evals on the same element.
        assert_eq!(
            window
                .eval("ctx1.getTransform().a + ',' + ctx1.getTransform().e")?
                .value,
            "1,0"
        );
        // Spec: WHATWG HTML §8.1.7.3 reportError dispatches cancelable 'error' ErrorEvent.
        let reported = window.eval(
            "var errs = []; \
             function onErr(ev) { \
                 errs.push(ev.type + ':' + ev.cancelable + ':' + ev.error); \
                 if (ev.error === 'handled') ev.preventDefault(); \
             } \
             window.addEventListener('error', onErr); \
             reportError('handled'); \
             reportError('unhandled'); \
             window.removeEventListener('error', onErr); \
             errs.join('|')",
        )?;
        assert_eq!(reported.value, "error:true:handled|error:true:unhandled");
        Ok(())
    }

    #[test]
    fn maybe_collect_major_reclaims_dead_promoted_objects() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut window = WindowProxy::with_config(ae_gc::GcConfig::default())?;
        // Allocate enough objects to cross the major-GC high-water threshold,
        // then drop references and verify reclamation.
        window.eval(
            "var junk = []; \
             for (var i = 0; i < 20000; i++) { junk.push({ a: i, b: 's' + i }); } \
             junk = null;",
        )?;
        let before = window.gc_stats();
        assert!(
            before.live_cells >= super::MAJOR_GC_INITIAL_CELLS || before.minor_collections > 0,
            "expected GC activity during allocation burst"
        );
        window.maybe_collect_major();
        let after = window.gc_stats();
        if before.live_cells >= super::MAJOR_GC_INITIAL_CELLS {
            assert!(
                after.major_collections > before.major_collections,
                "expected major GC to run above threshold"
            );
            assert!(
                after.live_cells < before.live_cells,
                "expected major GC to reclaim dead cells ({} -> {})",
                before.live_cells,
                after.live_cells
            );
        }
        Ok(())
    }

    #[test]
    fn html_meta_media_ready_state_and_live_collection_cache()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut loop_driver = EventLoop::for_document()?;
        loop_driver.window().install_dom()?;
        loop_driver.window().set_document_html(
            r#"<!doctype html>
            <html>
              <head>
                <meta id="cfg" name="app" http-equiv="x-test" content='{"ok":true}' media="all">
                <link id="lnk" rel="preload" as="script" href="/app.js" crossorigin="anonymous">
              </head>
              <body>
                <video id="vid" muted playsinline></video>
                <div class="card">a</div>
                <div class="card">b</div>
                <script>
                  window.__log = [document.readyState];
                  document.addEventListener('readystatechange', function () {
                    window.__log.push('rs:' + document.readyState);
                  });
                  document.addEventListener('DOMContentLoaded', function () {
                    window.__log.push('dcl:' + document.readyState);
                  });
                  window.addEventListener('load', function () {
                    window.__log.push('load:' + document.readyState);
                  });
                  var meta = document.getElementById('cfg');
                  window.__meta = JSON.parse(meta.content).ok + ':' + meta.name + ':' + meta.httpEquiv;
                  var vid = document.getElementById('vid');
                  var pausedBefore = vid.paused;
                  vid.play();
                  var pausedPlay = vid.paused;
                  vid.pause();
                  window.__media = pausedBefore + ':' + pausedPlay + ':' + vid.paused + ':' + vid.muted + ':' + vid.playsInline;
                  var divs = document.getElementsByTagName('div');
                  var firstLen = divs.length;
                  var firstText = divs[0].textContent + divs[1].textContent;
                  var extra = document.createElement('div');
                  extra.textContent = 'c';
                  document.body.appendChild(extra);
                  window.__live = firstLen + ':' + firstText + ':' + divs.length + ':' + divs[2].textContent;
                </script>
              </body>
            </html>"#,
        )?;
        let report = loop_driver.window().run_classic_scripts()?;
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        loop_driver
            .window()
            .realm
            .fire_dom_content_loaded_and_window_load()?;
        assert_eq!(
            loop_driver.window().eval("window.__meta")?.value,
            "true:app:x-test"
        );
        assert_eq!(
            loop_driver.window().eval("window.__media")?.value,
            "true:true:true:true:true"
        );
        assert_eq!(
            loop_driver.window().eval("window.__live")?.value,
            "2:ab:3:c"
        );
        assert_eq!(
            loop_driver.window().eval("window.__log.join(',')")?.value,
            "loading,rs:interactive,dcl:interactive,rs:complete,load:complete"
        );
        Ok(())
    }

    #[test]
    fn computed_style_named_access_handles_standard_custom_and_prototype_members()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut loop_driver = EventLoop::for_document()?;
        loop_driver.window().install_dom()?;
        loop_driver.window().set_document_html(
            r#"<!doctype html>
            <html>
              <head>
                <style>
                  #box { display: flex; --accent: rgb(1, 2, 3); }
                </style>
              </head>
              <body><div id="box">hi</div></body>
            </html>"#,
        )?;
        let out = loop_driver
            .window()
            .eval(
                "(function () {
                    var el = document.getElementById('box');
                    var cs = getComputedStyle(el);
                    var detached = document.createElement('div');
                    var dcs = getComputedStyle(detached);
                    return [
                        cs.display,
                        cs.getPropertyValue('display'),
                        cs.getPropertyValue('--accent').trim(),
                        ('display' in cs),
                        ('notARealCssProp' in cs),
                        typeof cs.getPropertyValue,
                        cs.notARealCssProp === undefined,
                        ('display' in dcs),
                        dcs.display === ''
                    ].join('|');
                })()",
            )?
            .value;
        assert_eq!(
            out,
            "flex|flex|rgb(1, 2, 3)|true|false|function|true|true|true"
        );
        Ok(())
    }

    /// Guard: the four forced page-script tiers evaluate the same deterministic
    /// document identically. The fixture exercises a hot numeric loop (loop
    /// OSR), a helper function called from a refused call loop (guarded function
    /// regions), and a string operand that must deopt the helper guard and
    /// resume in Tier 0 exactly once.
    #[test]
    fn forced_page_script_tiers_agree_on_deterministic_document() -> TestResult {
        let html = r#"<!doctype html>
            <html><body><div id="out">pending</div>
            <script>
              function sum(n) {
                var i = 0;
                var s = 0;
                while (i < n) {
                  s = s + i;
                  i = i + 1;
                }
                return s;
              }
              function addOne(x) { return x + 1; }
              var total = sum(1200);
              var acc = 0;
              for (var k = 0; k < 120; k = k + 1) {
                acc = acc + addOne(k);
              }
              var fallback = addOne('a') + addOne(40);
              document.getElementById('out').textContent =
                'result=' + total + ':' + acc + ':' + fallback;
            </script></body></html>"#;
        let mut values = Vec::new();
        for tier in ScriptTier::ALL {
            let mut loop_driver = EventLoop::for_document()?;
            assert_eq!(
                loop_driver.window().script_tier(),
                ScriptTier::Tier0Interpreter
            );
            loop_driver.window().set_script_tier(tier);
            assert_eq!(loop_driver.window().script_tier(), tier);
            loop_driver.window().install_dom()?;
            loop_driver.window().set_document_html(html)?;
            let report = loop_driver.window().run_classic_scripts()?;
            assert_eq!(report.executed, 1, "{tier}: {report:?}");
            assert!(report.errors.is_empty(), "{tier}: {:?}", report.errors);
            let text = loop_driver
                .window()
                .eval("document.getElementById('out').textContent")?
                .value;
            values.push((tier, text));
        }
        for (tier, value) in &values {
            assert_eq!(value, "result=719400:7260:a141", "{tier}");
        }
        Ok(())
    }
}
