//! Always-available per-page phase tracing.
//!
//! The render path wraps each pipeline stage in a [`Phase`] span. When no page
//! trace session is installed on the current thread, [`span`] returns an inert
//! guard and the only cost is a thread-local emptiness check. When a session is
//! installed (by [`collect_page`], or explicitly on a fetch worker thread via
//! [`install_session`]), spans record monotonic timestamps and the completed
//! [`PhaseTrace`] serializes to a per-page JSON receipt.
//!
//! Spec: Aux Engine SPEC §20 (Observability), §23 (Performance), and §24
//! (Differential Oracles).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

/// Stable schema identifier for per-page trace receipts.
pub const RECEIPT_SCHEMA: &str = "aux-engine/phase-trace@1";

/// One traced pipeline phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Phase {
    /// Host name resolution for a network request.
    Dns,
    /// TCP connection establishment.
    Connect,
    /// TLS handshake and ALPN negotiation.
    Tls,
    /// HTTP/Cache request and response transfer.
    Fetch,
    /// HTML/XML parsing into a document.
    Parse,
    /// JavaScript parsing, compilation, and linking.
    ScriptCompile,
    /// JavaScript execution (scripts, timers, animation callbacks).
    ScriptRun,
    /// Stylesheet collection and style/cascade resolution.
    Style,
    /// Box projection and layout.
    Layout,
    /// Display list construction, text shaping, and scene lowering.
    Paint,
    /// CPU rasterization and PNG encoding.
    Raster,
    /// Inter-process command/frame transfer.
    Ipc,
    /// Post-load idle wait / animation-frame drain.
    IdleWait,
    /// The page thread blocked on parallel fetch workers. The transfers
    /// themselves are [`Self::Fetch`] spans on the worker threads.
    FetchWait,
}

impl Phase {
    /// Every phase guaranteed to appear in a trace receipt schema.
    pub const ALL: [Self; 14] = [
        Self::Dns,
        Self::Connect,
        Self::Tls,
        Self::Fetch,
        Self::Parse,
        Self::ScriptCompile,
        Self::ScriptRun,
        Self::Style,
        Self::Layout,
        Self::Paint,
        Self::Raster,
        Self::Ipc,
        Self::IdleWait,
        Self::FetchWait,
    ];

    /// Stable JSON key and diagnostic name for this phase.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Dns => "dns",
            Self::Connect => "connect",
            Self::Tls => "tls",
            Self::Fetch => "fetch",
            Self::Parse => "parse",
            Self::ScriptCompile => "script_compile",
            Self::ScriptRun => "script_run",
            Self::Style => "style",
            Self::Layout => "layout",
            Self::Paint => "paint",
            Self::Raster => "raster",
            Self::Ipc => "ipc",
            Self::IdleWait => "idle_wait",
            Self::FetchWait => "fetch_wait",
        }
    }
}

/// One recorded phase span, relative to the page trace origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhaseSpan {
    /// Traced phase.
    pub phase: Phase,
    /// Start offset from the page trace origin in nanoseconds.
    pub start_ns: u64,
    /// Span duration in nanoseconds.
    pub duration_ns: u64,
    /// Part of [`Self::duration_ns`] not covered by spans nested inside this
    /// one on the same thread.
    ///
    /// The post-load drain runs scripts, which force style and layout, so
    /// durations of enclosing phases overlap. Self times never do: on one
    /// thread they add up to the traced time.
    pub self_ns: u64,
}

impl PhaseSpan {
    /// End offset from the page trace origin in nanoseconds.
    #[must_use]
    pub const fn end_ns(&self) -> u64 {
        self.start_ns.saturating_add(self.duration_ns)
    }
}

/// One named instant mark relative to the page trace origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhaseMark {
    /// Mark name (`load`, `first_paint`, ...).
    pub name: String,
    /// Offset from the page trace origin in nanoseconds.
    pub time_ns: u64,
}

/// Completed per-page phase trace.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PhaseTrace {
    /// Wall-clock duration from trace start to completion.
    pub total_ns: u64,
    /// Recorded spans in completion order.
    pub spans: Vec<PhaseSpan>,
    /// Named marks in recording order.
    pub marks: Vec<PhaseMark>,
    /// Largest contentful paint candidate area in CSS px², when a paint ran.
    pub lcp_area_px2: Option<u64>,
    /// Page URL attached by the renderer, when known.
    pub page_url: Option<String>,
    /// Selected page-script execution tier label, when recorded.
    pub script_tier: Option<String>,
    /// Wall-clock nanoseconds spent executing published native compiled leaves
    /// (`ae-jit`/`ae-codegen`) across all scripts on this page.
    pub script_native_ns: u64,
    /// Wall-clock nanoseconds spent executing script outside published native
    /// code (Tier 0 interpreter, guards, emulated leaves, and host calls made
    /// from interpreted code). Compilation is excluded.
    pub script_interp_ns: u64,
    /// Native compiled leaf invocations (OSR loop bodies and guarded regions).
    pub script_native_calls: u64,
    /// Native loop-body iterations executed through loop OSR.
    pub script_native_loop_calls: u64,
    /// Native guarded-region leaf executions.
    pub script_native_region_calls: u64,
    /// Bytecode instructions dispatched by the Tier 0 interpreter.
    pub script_interpreted_steps: u64,
}

/// One script-execution sample reported by the interpreter at the end of an
/// evaluation epoch. Every duration is measured around the actual execution
/// (compilation never contributes to `native_ns` or `interp_ns`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScriptExecutionSample {
    /// Time inside published native machine code.
    pub native_ns: u64,
    /// Script wall time outside native machine code and JIT compilation.
    pub interp_ns: u64,
    /// Total native leaf invocations.
    pub native_calls: u64,
    /// Native loop-body iterations (loop OSR).
    pub native_loop_calls: u64,
    /// Native guarded-region leaf executions.
    pub native_region_calls: u64,
    /// Bytecode instructions dispatched by the interpreter.
    pub interpreted_steps: u64,
}

impl PhaseTrace {
    /// Number of recorded spans for `phase`.
    #[must_use]
    pub fn phase_count(&self, phase: Phase) -> usize {
        self.spans.iter().filter(|span| span.phase == phase).count()
    }

    /// Sum of recorded span durations for `phase`, in nanoseconds.
    #[must_use]
    pub fn phase_total_ns(&self, phase: Phase) -> u64 {
        self.spans
            .iter()
            .filter(|span| span.phase == phase)
            .fold(0u64, |total, span| total.saturating_add(span.duration_ns))
    }

    /// Sum of [`PhaseSpan::self_ns`] for `phase`, in nanoseconds: time spent in
    /// this phase and in no phase nested inside it.
    #[must_use]
    pub fn phase_self_ns(&self, phase: Phase) -> u64 {
        self.spans
            .iter()
            .filter(|span| span.phase == phase)
            .fold(0u64, |total, span| total.saturating_add(span.self_ns))
    }

    /// Maximum recorded span duration for `phase`, in nanoseconds.
    #[must_use]
    pub fn phase_max_ns(&self, phase: Phase) -> u64 {
        self.spans
            .iter()
            .filter(|span| span.phase == phase)
            .map(|span| span.duration_ns)
            .max()
            .unwrap_or(0)
    }

    /// Time of the named mark, in nanoseconds from trace origin.
    #[must_use]
    pub fn mark_time_ns(&self, name: &str) -> Option<u64> {
        self.marks
            .iter()
            .find(|mark| mark.name == name)
            .map(|mark| mark.time_ns)
    }

    /// Native script percentage in hundredths of a percent (`0..=10000`),
    /// computed from measured native and non-native script durations.
    #[must_use]
    pub fn script_native_pct_hundredths(&self) -> u64 {
        let total =
            u128::from(self.script_native_ns).saturating_add(u128::from(self.script_interp_ns));
        if total == 0 {
            return 0;
        }
        let scaled = u128::from(self.script_native_ns).saturating_mul(10_000);
        let rounded = scaled
            .saturating_add(total / 2)
            .checked_div(total)
            .unwrap_or(0);
        u64::try_from(rounded.min(10_000)).unwrap_or(10_000)
    }

    /// Native script percentage (`0.0..=100.0`) for programmatic callers.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn script_native_pct(&self) -> f64 {
        self.script_native_pct_hundredths() as f64 / 100.0
    }

    /// Time of first paint: the `first_paint` mark, else the end of the first
    /// raster (or paint if no raster ran) span, else the total duration.
    #[must_use]
    pub fn first_paint_ns(&self) -> Option<u64> {
        if let Some(time) = self.mark_time_ns("first_paint") {
            return Some(time);
        }
        let raster = self
            .spans
            .iter()
            .filter(|span| span.phase == Phase::Raster)
            .map(PhaseSpan::end_ns)
            .min();
        if raster.is_some() {
            return raster;
        }
        let paint = self
            .spans
            .iter()
            .filter(|span| span.phase == Phase::Paint)
            .map(PhaseSpan::end_ns)
            .min();
        if paint.is_some() {
            return paint;
        }
        (self.total_ns > 0).then_some(self.total_ns)
    }

    /// Load time: the `load` mark, else the total trace duration.
    #[must_use]
    pub fn load_ns(&self) -> Option<u64> {
        self.mark_time_ns("load")
            .or((self.total_ns > 0).then_some(self.total_ns))
    }

    /// Largest contentful paint time for a single-paint snapshot: the first
    /// paint when an LCP candidate was observed.
    #[must_use]
    pub fn lcp_ns(&self) -> Option<u64> {
        self.lcp_area_px2
            .and_then(|_| self.first_paint_ns().or(Some(self.total_ns)))
    }

    /// Serializes this trace as the stable per-page JSON receipt.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(512 + self.spans.len() * 48);
        out.push('{');
        push_json_string_field(&mut out, "schema", RECEIPT_SCHEMA);
        out.push_str(",\"page_url\":");
        match &self.page_url {
            Some(url) => push_json_string(&mut out, url),
            None => out.push_str("null"),
        }
        let _ = write!(out, ",\"total_ns\":{}", self.total_ns);
        let pct_hundredths = self.script_native_pct_hundredths();
        let _ = write!(
            out,
            ",\"script_native_pct\":{}.{:02},\"script_native_ns\":{},\"script_interp_ns\":{},\"script_native_calls\":{},\"script_native_loop_calls\":{},\"script_native_region_calls\":{},\"script_interpreted_steps\":{},\"script_tier\":",
            pct_hundredths / 100,
            pct_hundredths % 100,
            self.script_native_ns,
            self.script_interp_ns,
            self.script_native_calls,
            self.script_native_loop_calls,
            self.script_native_region_calls,
            self.script_interpreted_steps,
        );
        match &self.script_tier {
            Some(tier) => push_json_string(&mut out, tier),
            None => out.push_str("null"),
        }
        out.push_str(",\"phases\":{");
        for (index, phase) in Phase::ALL.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            push_json_string(&mut out, phase.name());
            let _ = write!(
                out,
                ":{{\"count\":{},\"total_ns\":{},\"max_ns\":{},\"self_ns\":{}}}",
                self.phase_count(*phase),
                self.phase_total_ns(*phase),
                self.phase_max_ns(*phase),
                self.phase_self_ns(*phase)
            );
        }
        out.push_str("},\"spans\":[");
        for (index, span) in self.spans.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str("{\"phase\":");
            push_json_string(&mut out, span.phase.name());
            let _ = write!(
                out,
                ",\"start_ns\":{},\"duration_ns\":{},\"self_ns\":{}}}",
                span.start_ns, span.duration_ns, span.self_ns
            );
        }
        out.push_str("],\"marks\":{");
        let mut unique_marks: BTreeMap<&str, u64> = BTreeMap::new();
        for mark in &self.marks {
            unique_marks.insert(mark.name.as_str(), mark.time_ns);
        }
        for (index, (name, time_ns)) in unique_marks.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            push_json_string(&mut out, name);
            let _ = write!(out, ":{time_ns}");
        }
        out.push_str("},\"timings\":{");
        push_optional_u64(&mut out, "first_paint_ns", self.first_paint_ns(), true);
        push_optional_u64(&mut out, "lcp_ns", self.lcp_ns(), false);
        push_optional_u64(&mut out, "load_ns", self.load_ns(), false);
        push_optional_u64(&mut out, "lcp_area_px2", self.lcp_area_px2, false);
        out.push_str("}}\n");
        out
    }
}

fn push_optional_u64(out: &mut String, name: &str, value: Option<u64>, first: bool) {
    if !first {
        out.push(',');
    }
    push_json_string(out, name);
    out.push(':');
    match value {
        Some(value) => {
            let _ = write!(out, "{value}");
        }
        None => out.push_str("null"),
    }
}

fn push_json_string_field(out: &mut String, name: &str, value: &str) {
    push_json_string(out, name);
    out.push(':');
    push_json_string(out, value);
}

fn push_json_string(out: &mut String, value: &str) {
    out.push('"');
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            character if character.is_control() => {
                let _ = write!(out, "\\u{:04x}", u32::from(character));
            }
            character => out.push(character),
        }
    }
    out.push('"');
}

struct SessionInner {
    start: Instant,
    spans: Vec<PhaseSpan>,
    marks: Vec<PhaseMark>,
    lcp_area_px2: Option<u64>,
    page_url: Option<String>,
    script_tier: Option<String>,
    script_stats: ScriptExecutionSample,
}

/// Shared handle to one active page trace. Safe to share with fetch workers.
#[derive(Clone)]
pub struct TraceSession {
    inner: Arc<Mutex<SessionInner>>,
}

impl std::fmt::Debug for TraceSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TraceSession")
            .finish_non_exhaustive()
    }
}

impl TraceSession {
    fn lock(&self) -> MutexGuard<'_, SessionInner> {
        match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn same_page(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    fn record_span(&self, phase: Phase, start: Instant, duration_ns: u64, nested_ns: u64) {
        let mut inner = self.lock();
        let start_ns = u64::try_from(start.saturating_duration_since(inner.start).as_nanos())
            .unwrap_or(u64::MAX);
        inner.spans.push(PhaseSpan {
            phase,
            start_ns,
            duration_ns,
            self_ns: duration_ns.saturating_sub(nested_ns),
        });
    }

    fn record_mark(&self, name: &str) {
        let time_ns = {
            let inner = self.lock();
            u64::try_from(inner.start.elapsed().as_nanos()).unwrap_or(u64::MAX)
        };
        let mut inner = self.lock();
        if let Some(existing) = inner.marks.iter_mut().find(|mark| mark.name == name) {
            existing.time_ns = time_ns;
        } else {
            inner.marks.push(PhaseMark {
                name: name.to_owned(),
                time_ns,
            });
        }
    }

    fn record_lcp_area(&self, area_px2: u64) {
        let mut inner = self.lock();
        inner.lcp_area_px2 = Some(area_px2);
    }

    fn record_page_url(&self, url: &str) {
        let mut inner = self.lock();
        inner.page_url = Some(url.to_owned());
    }

    fn record_script_tier(&self, tier: &str) {
        let mut inner = self.lock();
        inner.script_tier = Some(tier.to_owned());
    }

    fn record_script_execution(&self, sample: ScriptExecutionSample) {
        let mut inner = self.lock();
        let stats = &mut inner.script_stats;
        stats.native_ns = stats.native_ns.saturating_add(sample.native_ns);
        stats.interp_ns = stats.interp_ns.saturating_add(sample.interp_ns);
        stats.native_calls = stats.native_calls.saturating_add(sample.native_calls);
        stats.native_loop_calls = stats
            .native_loop_calls
            .saturating_add(sample.native_loop_calls);
        stats.native_region_calls = stats
            .native_region_calls
            .saturating_add(sample.native_region_calls);
        stats.interpreted_steps = stats
            .interpreted_steps
            .saturating_add(sample.interpreted_steps);
    }

    fn finish(&self) -> PhaseTrace {
        let mut inner = self.lock();
        let total_ns = u64::try_from(inner.start.elapsed().as_nanos()).unwrap_or(u64::MAX);
        PhaseTrace {
            total_ns,
            spans: std::mem::take(&mut inner.spans),
            marks: std::mem::take(&mut inner.marks),
            lcp_area_px2: inner.lcp_area_px2,
            page_url: inner.page_url.clone(),
            script_tier: inner.script_tier.clone(),
            script_native_ns: inner.script_stats.native_ns,
            script_interp_ns: inner.script_stats.interp_ns,
            script_native_calls: inner.script_stats.native_calls,
            script_native_loop_calls: inner.script_stats.native_loop_calls,
            script_native_region_calls: inner.script_stats.native_region_calls,
            script_interpreted_steps: inner.script_stats.interpreted_steps,
        }
    }
}

/// Phases of one network request or connection that a service thread drives.
///
/// [`span`] measures code that runs on one thread from start to end. A request in an
/// event loop is a series of states instead, so its phases are opened and closed as
/// the state changes. An open phase is recorded when the clock drops.
#[derive(Debug)]
pub struct PhaseClock {
    session: TraceSession,
    open: Option<(Phase, Instant)>,
    /// Time already recorded by this request's phases, on any clock it shares.
    recorded_ns: Arc<AtomicU64>,
}

impl PhaseClock {
    /// Starts a clock that records into `session`.
    #[must_use]
    pub fn new(session: TraceSession) -> Self {
        Self {
            session,
            open: None,
            recorded_ns: Arc::new(AtomicU64::new(0)),
        }
    }

    /// A clock for a connection opened on behalf of the same request.
    #[must_use]
    pub fn share(&self) -> Self {
        Self {
            session: self.session.clone(),
            open: None,
            recorded_ns: Arc::clone(&self.recorded_ns),
        }
    }

    /// Ends the open phase, if any, and begins `phase`.
    pub fn enter(&mut self, phase: Phase) {
        self.leave();
        self.open = Some((phase, Instant::now()));
    }

    /// Ends and records the open phase.
    pub fn leave(&mut self) {
        if let Some((phase, start)) = self.open.take() {
            let duration_ns = elapsed_ns(start);
            self.recorded_ns.fetch_add(duration_ns, Ordering::Relaxed);
            self.session.record_span(phase, start, duration_ns, 0);
        }
    }
}

impl Drop for PhaseClock {
    fn drop(&mut self) {
        self.leave();
    }
}

/// One network request, recorded as a [`Phase::Fetch`] span from its creation to
/// its drop. Its self time leaves out the phases recorded on its clock.
#[derive(Debug)]
pub struct RequestTrace {
    started: Instant,
    /// Phases of this request.
    pub clock: PhaseClock,
}

impl RequestTrace {
    /// Starts timing a request of the page that owns `session`.
    #[must_use]
    pub fn new(session: TraceSession) -> Self {
        Self {
            started: Instant::now(),
            clock: PhaseClock::new(session),
        }
    }
}

impl Drop for RequestTrace {
    fn drop(&mut self) {
        self.clock.leave();
        let nested_ns = self.clock.recorded_ns.load(Ordering::Relaxed);
        self.clock.session.record_span(
            Phase::Fetch,
            self.started,
            elapsed_ns(self.started),
            nested_ns,
        );
    }
}

fn elapsed_ns(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

thread_local! {
    static ACTIVE: RefCell<Option<TraceSession>> = const { RefCell::new(None) };
    /// Spans open on this thread, outermost first.
    static OPEN: RefCell<Vec<OpenSpan>> = const { RefCell::new(Vec::new()) };
}

/// One span still open on the current thread.
struct OpenSpan {
    phase: Phase,
    start: Instant,
    session: TraceSession,
    /// Time of the spans that opened and closed directly inside this one.
    nested_ns: u64,
}

/// Starts a new page trace session without installing it on a thread.
#[must_use]
pub fn new_session() -> TraceSession {
    TraceSession {
        inner: Arc::new(Mutex::new(SessionInner {
            start: Instant::now(),
            spans: Vec::new(),
            marks: Vec::new(),
            lcp_area_px2: None,
            page_url: None,
            script_tier: None,
            script_stats: ScriptExecutionSample::default(),
        })),
    }
}

/// The session installed on the current thread, if any.
#[must_use]
pub fn current_session() -> Option<TraceSession> {
    ACTIVE.with(|active| active.borrow().clone())
}

/// Installs `session` on the current thread, replacing any previous session.
pub fn install_session(session: TraceSession) {
    ACTIVE.with(|active| {
        *active.borrow_mut() = Some(session);
    });
}

/// Removes the current thread's session.
pub fn clear_session() {
    ACTIVE.with(|active| {
        *active.borrow_mut() = None;
    });
}

/// Whether a page trace session is active on the current thread.
#[must_use]
pub fn is_active() -> bool {
    ACTIVE.with(|active| active.borrow().is_some())
}

/// Finishes `session` into a receipt without touching the thread-local state.
#[must_use]
pub fn finish_session(session: &TraceSession) -> PhaseTrace {
    session.finish()
}

/// Runs `body` under a fresh page trace session and returns its result with the
/// completed receipt. Any outer session is restored afterwards.
pub fn collect_page<F, R>(body: F) -> (R, PhaseTrace)
where
    F: FnOnce() -> R,
{
    let session = new_session();
    let previous = ACTIVE.with(|active| active.borrow_mut().replace(session.clone()));
    let _restore = RestoreSession { previous };
    let result = body();
    let trace = session.finish();
    (result, trace)
}

struct RestoreSession {
    previous: Option<TraceSession>,
}

impl Drop for RestoreSession {
    fn drop(&mut self) {
        let previous = self.previous.take();
        ACTIVE.with(|active| {
            *active.borrow_mut() = previous;
        });
    }
}

/// RAII phase span. Records on drop only when a session was active at entry.
///
/// Not `Send`: nesting is tracked per thread, so a span ends where it began.
pub struct PhaseGuard {
    /// Position of this span in the thread's open-span stack.
    depth: Option<usize>,
    _thread_bound: PhantomData<*const ()>,
}

impl std::fmt::Debug for PhaseGuard {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PhaseGuard")
            .field("active", &self.depth.is_some())
            .finish()
    }
}

impl Drop for PhaseGuard {
    fn drop(&mut self) {
        let Some(depth) = self.depth.take() else {
            return;
        };
        let end = Instant::now();
        // A guard dropped out of order closes the spans opened inside it; their
        // own guards then find nothing left to record.
        while let Some(open) = OPEN.with(|stack| {
            let mut stack = stack.borrow_mut();
            (stack.len() > depth).then(|| stack.pop()).flatten()
        }) {
            let duration_ns = u64::try_from(end.saturating_duration_since(open.start).as_nanos())
                .unwrap_or(u64::MAX);
            OPEN.with(|stack| {
                if let Some(parent) = stack.borrow_mut().last_mut()
                    && parent.session.same_page(&open.session)
                {
                    parent.nested_ns = parent.nested_ns.saturating_add(duration_ns);
                }
            });
            open.session
                .record_span(open.phase, open.start, duration_ns, open.nested_ns);
        }
    }
}

/// Begins a span for `phase`. Inert when no trace session is active.
#[must_use]
pub fn span(phase: Phase) -> PhaseGuard {
    let depth = current_session().map(|session| {
        OPEN.with(|stack| {
            let mut stack = stack.borrow_mut();
            stack.push(OpenSpan {
                phase,
                start: Instant::now(),
                session,
                nested_ns: 0,
            });
            stack.len() - 1
        })
    });
    PhaseGuard {
        depth,
        _thread_bound: PhantomData,
    }
}

/// Records a named instant mark on the active session.
pub fn mark(name: &str) {
    if let Some(session) = current_session() {
        session.record_mark(name);
    }
}

/// Records the largest contentful paint candidate area on the active session.
pub fn record_lcp_area(area_px2: u64) {
    if let Some(session) = current_session() {
        session.record_lcp_area(area_px2);
    }
}

/// Records the page URL on the active session.
pub fn record_page_url(url: &str) {
    if let Some(session) = current_session() {
        session.record_page_url(url);
    }
}

/// Records the selected page-script execution tier on the active session.
pub fn record_script_tier(tier: &str) {
    if let Some(session) = current_session() {
        session.record_script_tier(tier);
    }
}

/// Adds one measured script-execution sample to the active session.
///
/// No-op when no trace session is installed; callers already gate timing on
/// [`is_active`] so the hot path stays untouched outside traced page renders.
pub fn record_script_execution(sample: ScriptExecutionSample) {
    if let Some(session) = current_session() {
        session.record_script_execution(sample);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn required_phases_are_all_named_and_present_in_schema() {
        let names: Vec<&str> = Phase::ALL.iter().map(|phase| phase.name()).collect();
        assert_eq!(
            names,
            vec![
                "dns",
                "connect",
                "tls",
                "fetch",
                "parse",
                "script_compile",
                "script_run",
                "style",
                "layout",
                "paint",
                "raster",
                "ipc",
                "idle_wait",
                "fetch_wait",
            ]
        );
        let json = PhaseTrace::default().to_json();
        assert!(json.contains(&format!("\"schema\":\"{RECEIPT_SCHEMA}\"")));
        for name in names {
            assert!(
                json.contains(&format!("\"{name}\":{{\"count\":0")),
                "missing phase {name} in {json}"
            );
        }
        assert!(json.contains("\"first_paint_ns\":null"));
        assert!(json.contains("\"lcp_ns\":null"));
        assert!(json.contains("\"load_ns\":null"));
        assert!(json.contains("\"script_native_pct\":0.00"));
        assert!(json.contains("\"script_native_ns\":0"));
        assert!(json.contains("\"script_interp_ns\":0"));
        assert!(json.contains("\"script_tier\":null"));
    }

    #[test]
    fn script_execution_samples_always_serialize_with_native_percentage() {
        let ((), trace) = collect_page(|| {
            record_script_tier("tier3-peak-optimizing-compiler");
            record_script_execution(ScriptExecutionSample {
                native_ns: 250,
                interp_ns: 750,
                native_calls: 9,
                native_loop_calls: 7,
                native_region_calls: 2,
                interpreted_steps: 33,
            });
            record_script_execution(ScriptExecutionSample {
                native_ns: 50,
                interp_ns: 50,
                native_calls: 1,
                native_loop_calls: 1,
                native_region_calls: 0,
                interpreted_steps: 4,
            });
        });
        assert_eq!(trace.script_native_ns, 300);
        assert_eq!(trace.script_interp_ns, 800);
        assert_eq!(trace.script_native_calls, 10);
        assert_eq!(trace.script_native_loop_calls, 8);
        assert_eq!(trace.script_native_region_calls, 2);
        assert_eq!(trace.script_interpreted_steps, 37);
        assert_eq!(trace.script_native_pct_hundredths(), 2_727);
        assert!((trace.script_native_pct() - 27.27).abs() < 0.001);
        assert_eq!(
            trace.script_tier.as_deref(),
            Some("tier3-peak-optimizing-compiler")
        );
        let json = trace.to_json();
        assert!(json.contains("\"script_native_pct\":27.27"));
        assert!(json.contains("\"script_native_ns\":300"));
        assert!(json.contains("\"script_interp_ns\":800"));
        assert!(json.contains("\"script_native_calls\":10"));
        assert!(json.contains("\"script_native_loop_calls\":8"));
        assert!(json.contains("\"script_native_region_calls\":2"));
        assert!(json.contains("\"script_interpreted_steps\":37"));
        assert!(json.contains("\"script_tier\":\"tier3-peak-optimizing-compiler\""));
    }

    #[test]
    fn collect_page_records_spans_marks_and_timings() {
        assert!(!is_active());
        let (value, trace) = collect_page(|| {
            assert!(is_active());
            {
                let _span = span(Phase::Parse);
                thread::sleep(Duration::from_millis(1));
            }
            {
                let _span = span(Phase::Paint);
                thread::sleep(Duration::from_millis(1));
            }
            {
                let _span = span(Phase::Raster);
                thread::sleep(Duration::from_millis(1));
            }
            mark("load");
            mark("first_paint");
            record_lcp_area(12_345);
            record_page_url("http://127.0.0.1/p/000.html");
            7
        });
        assert_eq!(value, 7);
        assert!(!is_active());
        assert_eq!(trace.phase_count(Phase::Parse), 1);
        assert_eq!(trace.phase_count(Phase::Paint), 1);
        assert_eq!(trace.phase_count(Phase::Raster), 1);
        assert!(trace.phase_total_ns(Phase::Parse) >= 1_000_000);
        assert!(trace.phase_total_ns(Phase::Raster) >= 1_000_000);
        assert!(trace.total_ns >= trace.phase_max_ns(Phase::Parse));
        assert_eq!(trace.lcp_area_px2, Some(12_345));
        assert!(trace.mark_time_ns("load").is_some());
        assert!(trace.first_paint_ns().is_some());
        assert!(trace.load_ns().is_some());
        assert!(trace.lcp_ns().is_some());
        let json = trace.to_json();
        assert!(json.contains("\"schema\":\"aux-engine/phase-trace@1\""));
        assert!(json.contains("\"page_url\":\"http://127.0.0.1/p/000.html\""));
        assert!(json.contains("\"parse\":{\"count\":1"));
        assert!(json.contains("\"marks\":{"));
        assert!(json.contains("\"load\":"));
        assert!(json.contains("\"first_paint\":"));
        assert!(json.contains("\"lcp_area_px2\":12345"));
        assert!(json.contains("\"raster\":{\"count\":1"));
        assert_eq!(trace.phase_total_ns(Phase::Ipc), 0);
    }

    #[test]
    fn self_time_excludes_nested_spans_and_keeps_total_time() {
        let ((), trace) = collect_page(|| {
            let _drain = span(Phase::IdleWait);
            thread::sleep(Duration::from_millis(2));
            let _script = span(Phase::ScriptRun);
            thread::sleep(Duration::from_millis(3));
            for _ in 0..2 {
                let _style = span(Phase::Style);
                thread::sleep(Duration::from_millis(4));
            }
        });
        let total = |phase| trace.phase_total_ns(phase);
        let own = |phase| trace.phase_self_ns(phase);
        assert_eq!(own(Phase::Style), total(Phase::Style));
        assert_eq!(
            own(Phase::ScriptRun),
            total(Phase::ScriptRun) - total(Phase::Style)
        );
        assert_eq!(
            own(Phase::IdleWait),
            total(Phase::IdleWait) - total(Phase::ScriptRun)
        );
        assert!(own(Phase::IdleWait) >= 2_000_000);
        assert!(own(Phase::ScriptRun) >= 3_000_000);
        assert!(trace.to_json().contains("\"self_ns\":"));
    }

    #[test]
    fn a_nested_page_is_not_subtracted_from_the_outer_page() {
        let ((), outer) = collect_page(|| {
            let _layout = span(Phase::Layout);
            let ((), inner) = collect_page(|| {
                let _paint = span(Phase::Paint);
                thread::sleep(Duration::from_millis(1));
            });
            assert_eq!(inner.phase_count(Phase::Paint), 1);
        });
        assert_eq!(
            outer.phase_self_ns(Phase::Layout),
            outer.phase_total_ns(Phase::Layout)
        );
    }

    #[test]
    fn out_of_order_guard_drop_records_each_span_once() {
        let ((), trace) = collect_page(|| {
            let outer = span(Phase::ScriptRun);
            let inner = span(Phase::Style);
            drop(outer);
            drop(inner);
            let _next = span(Phase::Layout);
        });
        assert_eq!(trace.phase_count(Phase::ScriptRun), 1);
        assert_eq!(trace.phase_count(Phase::Style), 1);
        assert_eq!(trace.phase_count(Phase::Layout), 1);
    }

    #[test]
    fn spans_are_inert_without_a_session() {
        let _guard = span(Phase::Style);
        mark("ignored");
        let trace = PhaseTrace::default();
        assert_eq!(trace.phase_count(Phase::Style), 0);
        assert!(!is_active());
    }

    #[test]
    fn worker_thread_shares_the_page_session() {
        let ((), trace) = collect_page(|| {
            let session = current_session();
            let handle = thread::spawn(move || {
                if let Some(session) = session {
                    install_session(session);
                    {
                        let _span = span(Phase::Dns);
                        thread::sleep(Duration::from_millis(1));
                    }
                    clear_session();
                }
            });
            assert!(handle.join().is_ok());
        });
        assert_eq!(trace.phase_count(Phase::Dns), 1);
        assert!(trace.phase_total_ns(Phase::Dns) >= 1_000_000);
    }

    #[test]
    fn nested_collect_restores_outer_session() {
        let ((), outer) = collect_page(|| {
            {
                let _span = span(Phase::Parse);
            }
            let ((), inner) = collect_page(|| {
                let _span = span(Phase::Paint);
            });
            assert_eq!(inner.phase_count(Phase::Paint), 1);
            assert!(is_active());
            let _span = span(Phase::Layout);
        });
        assert_eq!(outer.phase_count(Phase::Parse), 1);
        assert_eq!(outer.phase_count(Phase::Layout), 1);
        assert!(!is_active());
    }
}
