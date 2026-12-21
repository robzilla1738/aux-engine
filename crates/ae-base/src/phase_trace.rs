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
}

impl Phase {
    /// Every phase guaranteed to appear in a trace receipt schema.
    pub const ALL: [Self; 13] = [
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
        out.push_str(",\"phases\":{");
        for (index, phase) in Phase::ALL.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            push_json_string(&mut out, phase.name());
            let _ = write!(
                out,
                ":{{\"count\":{},\"total_ns\":{},\"max_ns\":{}}}",
                self.phase_count(*phase),
                self.phase_total_ns(*phase),
                self.phase_max_ns(*phase)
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
                ",\"start_ns\":{},\"duration_ns\":{}}}",
                span.start_ns, span.duration_ns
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

    fn record_span(&self, phase: Phase, start: Instant, end: Instant) {
        let mut inner = self.lock();
        let start_ns = u64::try_from(start.saturating_duration_since(inner.start).as_nanos())
            .unwrap_or(u64::MAX);
        let duration_ns =
            u64::try_from(end.saturating_duration_since(start).as_nanos()).unwrap_or(u64::MAX);
        inner.spans.push(PhaseSpan {
            phase,
            start_ns,
            duration_ns,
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

    fn finish(&self) -> PhaseTrace {
        let mut inner = self.lock();
        let total_ns = u64::try_from(inner.start.elapsed().as_nanos()).unwrap_or(u64::MAX);
        PhaseTrace {
            total_ns,
            spans: std::mem::take(&mut inner.spans),
            marks: std::mem::take(&mut inner.marks),
            lcp_area_px2: inner.lcp_area_px2,
            page_url: inner.page_url.clone(),
        }
    }
}

thread_local! {
    static ACTIVE: RefCell<Option<TraceSession>> = const { RefCell::new(None) };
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
pub struct PhaseGuard {
    record: Option<(Phase, Instant, TraceSession)>,
}

impl std::fmt::Debug for PhaseGuard {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PhaseGuard")
            .field("active", &self.record.is_some())
            .finish()
    }
}

impl Drop for PhaseGuard {
    fn drop(&mut self) {
        if let Some((phase, start, session)) = self.record.take() {
            session.record_span(phase, start, Instant::now());
        }
    }
}

/// Begins a span for `phase`. Inert when no trace session is active.
#[must_use]
pub fn span(phase: Phase) -> PhaseGuard {
    let record = current_session().map(|session| (phase, Instant::now(), session));
    PhaseGuard { record }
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

/// Runs `body` and records an explicit phase span even when no thread-local
/// session was active at entry (used by the renderer's manual session setup).
pub fn record_span_duration(session: &TraceSession, phase: Phase, start: Instant, end: Instant) {
    session.record_span(phase, start, end);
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
