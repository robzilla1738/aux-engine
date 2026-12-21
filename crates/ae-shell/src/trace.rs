#![forbid(unsafe_code)]

//! Opt-in structured, strictly redacted session trace contract
//! (`aux-engine/trace@1`) shared across shell input (`Node I`), navigation
//! (`Node N`), rendering/presentation (`Node R`/`I`), and strict compatibility
//! harnesses (`Node E`).
//!
//! Tracing is strictly opt-in via `AUX_TRACE_JSONL=<path>` and performs zero
//! allocations or I/O when unset. Every emitted record carries monotonic
//! timestamps (`ts_us`) and correlation identifiers (`tab_id`, `document_id`,
//! `navigation_generation`, `request_id`, `input_event_id`,
//! `presented_frame_id`). Sensitive URL components (userinfo, query, fragment,
//! local filesystem directories, `data:` payloads), cookies, typed values, and
//! raw headers are redacted at the type boundary before serialization.

use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write as _};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Environment variable that enables opt-in JSONL session tracing.
pub const TRACE_ENV: &str = "AUX_TRACE_JSONL";

/// Frozen schema identifier emitted in every trace JSONL record.
pub const TRACE_SCHEMA: &str = "aux-engine/trace@1";

/// Upper bound on emitted JSONL events per session so long soaks remain bounded.
pub const MAX_TRACE_EVENTS: usize = 65_536;

/// Correlation identifiers linking shell input, navigation, and frame events.
///
/// All identifiers are 1-based monotonic `u64` values (`None` when not
/// applicable to a given event).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TraceIds {
    /// Stable per-tab identifier (never a shifting vector index).
    pub tab_id: Option<u64>,
    /// Active document identifier from session history.
    pub document_id: Option<u64>,
    /// Per-tab monotonic navigation generation.
    pub navigation_generation: Option<u64>,
    /// Monotonic fetch/load request identifier.
    pub request_id: Option<u64>,
    /// Monotonic OS or scripted input event identifier.
    pub input_event_id: Option<u64>,
    /// Monotonic presented native frame identifier.
    pub presented_frame_id: Option<u64>,
}

/// URL string pre-redacted to strip sensitive credentials, queries, fragments,
/// local directory paths, and inline `data:` payloads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedactedUrl(String);

impl RedactedUrl {
    /// Redacts `raw` according to the `aux-engine/trace@1` privacy contract.
    #[must_use]
    pub fn from_raw(raw: &str) -> Self {
        Self(redact_url(raw))
    }

    /// Borrowed redacted URL string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Strictly non-identifying metadata for typed, pasted, or composed text.
///
/// Raw characters and field values are intentionally never stored or emitted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RedactedTextMeta {
    /// Number of Unicode scalar values.
    pub char_count: usize,
    /// UTF-8 byte length.
    pub byte_len: usize,
    /// Whether the target control is a secure field (e.g. `<input type="password">`).
    pub is_secure: bool,
}

impl RedactedTextMeta {
    /// Computes length metadata from `text` without retaining any content.
    #[must_use]
    pub fn from_text(text: &str, is_secure: bool) -> Self {
        Self {
            char_count: text.chars().count(),
            byte_len: text.len(),
            is_secure,
        }
    }
}

/// Strictly non-identifying summary of HTTP response headers and cookies.
///
/// Header values, `Authorization`, `Cookie`, and `Set-Cookie` payloads are
/// never stored or emitted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RedactedHeadersMeta {
    /// Total number of headers observed.
    pub header_count: usize,
    /// Number of cookie headers observed (names and values omitted).
    pub cookie_count: usize,
    /// MIME essence only (before `;` parameters), truncated to 64 ASCII bytes.
    pub content_type_essence: Option<String>,
    /// Declared content length, if known.
    pub content_length: Option<u64>,
}

impl RedactedHeadersMeta {
    /// Summarizes raw `(name, value)` header pairs without retaining any
    /// sensitive header values, cookies, or parameters.
    #[must_use]
    pub fn from_headers<'a, I>(headers: I) -> Self
    where
        I: IntoIterator<Item = (&'a str, &'a str)>,
    {
        let mut meta = Self::default();
        for (name, value) in headers {
            meta.header_count = meta.header_count.saturating_add(1);
            if name.eq_ignore_ascii_case("cookie") || name.eq_ignore_ascii_case("set-cookie") {
                meta.cookie_count = meta.cookie_count.saturating_add(1);
            } else if name.eq_ignore_ascii_case("content-type")
                && meta.content_type_essence.is_none()
            {
                meta.content_type_essence = sanitize_mime_essence(value);
            } else if name.eq_ignore_ascii_case("content-length") && meta.content_length.is_none() {
                meta.content_length = value.trim().parse::<u64>().ok();
            }
        }
        meta
    }
}

/// Structured trace event payload emitted as one JSONL record.
#[derive(Clone, Debug, PartialEq)]
pub enum TraceEvent {
    /// Browser window session initialized.
    SessionStart {
        /// Initial content size in points.
        viewport_pts: (u32, u32),
        /// Display backing scale factor.
        backing_scale: f64,
    },
    /// Browser window session closed cleanly.
    SessionEnd {
        /// Close reason label (`"user-closed"`, `"timeout"`, etc.).
        reason: &'static str,
        /// Open tab count at close.
        tabs: usize,
        /// Completed navigations during the session.
        navigations: u64,
        /// Presented native frames during the session.
        frames_presented: u64,
    },
    /// A new tab was opened.
    TabOpen {
        /// Initial redacted URL.
        url: RedactedUrl,
    },
    /// Active tab changed.
    TabActivate {
        /// Redacted URL of the newly active tab.
        url: RedactedUrl,
    },
    /// A tab was closed.
    TabClose {
        /// Redacted URL of the closed tab.
        url: RedactedUrl,
    },
    /// Pointer or scroll-wheel event received by the shell.
    InputPointer {
        /// `"down"`, `"up"`, `"move"`, `"drag"`, `"wheel"`, or `"context_menu"`.
        action: &'static str,
        /// `"left"`, `"right"`, or `"none"`.
        button: &'static str,
        /// `"chrome"`, `"page"`, or `"context_menu"`.
        region: &'static str,
        /// Click count (`0` for non-click pointer events).
        click_count: usize,
    },
    /// Keyboard event received by the shell (no raw typed characters emitted).
    InputKey {
        /// Non-identifying key class (`"printable"`, `"enter"`, `"escape"`, `"tab"`, `"shortcut"`, etc.).
        key_class: &'static str,
        /// Active focus target (`"page"`, `"omnibox"`, `"find_bar"`).
        focus: &'static str,
        /// Bitmask of active modifier keys (Shift=1, Ctrl=2, Opt=4, Cmd=8).
        modifiers: u8,
        /// Optional length-only metadata for printable input.
        text: Option<RedactedTextMeta>,
    },
    /// Marked-text (IME) composition lifecycle event (length-only metadata).
    InputIme {
        /// `"preedit"`, `"commit"`, or `"cancel"`.
        phase: &'static str,
        /// Active focus target (`"page"`, `"omnibox"`, `"find_bar"`).
        focus: &'static str,
        /// Length-only metadata for the composition payload.
        text: RedactedTextMeta,
    },
    /// Clipboard operation (`copy`, `cut`, `paste`) with length-only metadata.
    InputClipboard {
        /// `"copy"`, `"cut"`, or `"paste"`.
        action: &'static str,
        /// Active focus target (`"page"`, `"omnibox"`, `"find_bar"`).
        focus: &'static str,
        /// Length-only metadata (never clipboard text).
        text: RedactedTextMeta,
        /// Whether copying/cutting was blocked because the target is a secure field.
        blocked_secure: bool,
    },
    /// Navigation started for a tab.
    NavigationStart {
        /// Redacted destination URL.
        url: RedactedUrl,
        /// HTTP/navigation method (`"GET"`, `"POST"`, `"INTERNAL"`, `"FILE"`).
        method: &'static str,
    },
    /// HTTP redirect hop observed.
    NavigationRedirect {
        /// Redacted source URL.
        from: RedactedUrl,
        /// Redacted redirect target URL.
        to: RedactedUrl,
        /// HTTP redirect status code.
        status: u16,
    },
    /// HTTP response metadata received.
    NavigationResponse {
        /// Redacted response URL.
        url: RedactedUrl,
        /// HTTP status code.
        status: u16,
        /// Redacted header and cookie counts.
        headers: RedactedHeadersMeta,
    },
    /// Navigation committed into the active document.
    NavigationCommit {
        /// Redacted committed URL.
        url: RedactedUrl,
        /// Whether the commit stayed on the same document (fragment or SPA).
        same_document: bool,
        /// Whether the commit restored from `BFCache`.
        restored_from_bfcache: bool,
    },
    /// Pending navigation cancelled or superseded.
    NavigationCancel {
        /// Redacted cancelled URL.
        url: RedactedUrl,
        /// `"user_stop"`, `"superseded"`, `"tab_closed"`, or `"stale_discarded"`.
        reason: &'static str,
    },
    /// Navigation or render failed with a typed category.
    NavigationFail {
        /// Redacted failing URL.
        url: RedactedUrl,
        /// `"network"`, `"http_error_status"`, `"content"`, `"page_script"`, `"paint"`, or `"renderer_loss"`.
        category: &'static str,
        /// Optional HTTP error status code.
        status: Option<u16>,
        /// Whether the failure indicated renderer process loss.
        renderer_loss: bool,
    },
    /// Session history Back/Forward traversal.
    HistoryTraverse {
        /// `"back"` or `"forward"`.
        direction: &'static str,
        /// Redacted destination URL.
        url: RedactedUrl,
        /// Whether the destination came from `BFCache`.
        restored_from_bfcache: bool,
    },
    /// Native frame presentation outcome.
    FramePresent {
        /// `"full"`, `"patch"`, `"unchanged"`, or `"skipped_hidden"`.
        outcome: &'static str,
        /// Device pixels uploaded to Core Animation.
        pixels_uploaded: u64,
        /// Presentation wall time in microseconds.
        present_us: u64,
        /// Whether the window was visible at present time.
        visible: bool,
    },
    /// A frame was refused because the child that produced it is gone, or its
    /// document/generation is no longer the committed one.
    FrameRejected {
        /// Child frame sequence the refused frame carried.
        frame: u64,
        /// Why it was refused (`child-died`, `dead-document`, `stale-surface`).
        why_stale: &'static str,
    },
    /// Scripted native journey step execution result.
    JourneyStep {
        /// 1-based step number in the journey script.
        step_index: usize,
        /// Command name (arguments omitted to prevent leaking typed values or paths).
        command: &'static str,
        /// Whether the step succeeded.
        ok: bool,
    },
}

impl TraceEvent {
    #[must_use]
    const fn kind_name(&self) -> &'static str {
        match self {
            Self::SessionStart { .. } => "session_start",
            Self::SessionEnd { .. } => "session_end",
            Self::TabOpen { .. } => "tab_open",
            Self::TabActivate { .. } => "tab_activate",
            Self::TabClose { .. } => "tab_close",
            Self::InputPointer { .. } => "input_pointer",
            Self::InputKey { .. } => "input_key",
            Self::InputIme { .. } => "input_ime",
            Self::InputClipboard { .. } => "input_clipboard",
            Self::NavigationStart { .. } => "nav_start",
            Self::NavigationRedirect { .. } => "nav_redirect",
            Self::NavigationResponse { .. } => "nav_response",
            Self::NavigationCommit { .. } => "nav_commit",
            Self::NavigationCancel { .. } => "nav_cancel",
            Self::NavigationFail { .. } => "nav_fail",
            Self::HistoryTraverse { .. } => "history_traverse",
            Self::FramePresent { .. } => "frame_present",
            Self::FrameRejected { .. } => "frame_rejected",
            Self::JourneyStep { .. } => "journey_step",
        }
    }
}

enum TraceSink {
    File(BufWriter<File>),
    Memory(Vec<String>),
}

/// Opt-in streaming JSONL trace writer (`aux-engine/trace@1`).
pub struct SessionTrace {
    output_path: Option<PathBuf>,
    started_at: Instant,
    next_seq: u64,
    events_recorded: usize,
    dropped_events: u64,
    sink: TraceSink,
}

impl std::fmt::Debug for SessionTrace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionTrace")
            .field("output_path", &self.output_path)
            .field("events_recorded", &self.events_recorded)
            .field("dropped_events", &self.dropped_events)
            .finish_non_exhaustive()
    }
}

impl SessionTrace {
    /// Creates a trace writer targeting `output_path` when `AUX_TRACE_JSONL` is
    /// set and non-empty; returns `None` when unset.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let raw = std::env::var_os(TRACE_ENV)?;
        if raw.is_empty() {
            return None;
        }
        Self::open_file(PathBuf::from(raw)).ok()
    }

    /// Opens (truncating any prior run) a JSONL trace file at `output_path`.
    ///
    /// # Errors
    /// Returns a human-readable error if parent directories or the file cannot be created.
    pub fn open_file(output_path: PathBuf) -> Result<Self, String> {
        if let Some(parent) = output_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|err| format!("create trace dir {}: {err}", parent.display()))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&output_path)
            .map_err(|err| format!("open trace file {}: {err}", output_path.display()))?;
        Ok(Self {
            output_path: Some(output_path),
            started_at: Instant::now(),
            next_seq: 1,
            events_recorded: 0,
            dropped_events: 0,
            sink: TraceSink::File(BufWriter::new(file)),
        })
    }

    /// Creates an in-memory trace collector for deterministic unit tests.
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            output_path: None,
            started_at: Instant::now(),
            next_seq: 1,
            events_recorded: 0,
            dropped_events: 0,
            sink: TraceSink::Memory(Vec::new()),
        }
    }

    /// Output file path when backed by disk.
    #[must_use]
    pub fn output_path(&self) -> Option<&Path> {
        self.output_path.as_deref()
    }

    /// Number of events emitted so far.
    #[must_use]
    pub const fn events_recorded(&self) -> usize {
        self.events_recorded
    }

    /// Number of events dropped after reaching [`MAX_TRACE_EVENTS`].
    #[must_use]
    pub const fn dropped_events(&self) -> u64 {
        self.dropped_events
    }

    /// Returns recorded JSONL lines when constructed with [`Self::in_memory`].
    #[must_use]
    pub fn memory_lines(&self) -> &[String] {
        match &self.sink {
            TraceSink::Memory(lines) => lines,
            TraceSink::File(_) => &[],
        }
    }

    /// Records one correlated trace event with a monotonic microsecond timestamp.
    pub fn record(&mut self, ids: TraceIds, event: &TraceEvent) {
        if self.events_recorded >= MAX_TRACE_EVENTS {
            self.dropped_events = self.dropped_events.saturating_add(1);
            return;
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let ts_us = u64::try_from(self.started_at.elapsed().as_micros()).unwrap_or(u64::MAX);
        let line = serialize_record(seq, ts_us, ids, event);
        self.events_recorded = self.events_recorded.saturating_add(1);
        match &mut self.sink {
            TraceSink::File(writer) => {
                let _ = writeln!(writer, "{line}");
                let _ = writer.flush();
            }
            TraceSink::Memory(lines) => {
                lines.push(line);
            }
        }
    }

    /// Flushes any buffered file output to disk.
    pub fn flush(&mut self) {
        if let TraceSink::File(writer) = &mut self.sink {
            let _ = writer.flush();
        }
    }
}

impl Drop for SessionTrace {
    fn drop(&mut self) {
        self.flush();
    }
}

/// Redacts `raw` so userinfo, query parameters, fragments, local filesystem
/// directories, and `data:` payloads never appear in traces.
#[must_use]
pub fn redact_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("about:") {
        let base = trimmed.split(['?', '#']).next().unwrap_or("about:blank");
        let has_query = trimmed.contains('?');
        let has_fragment = trimmed.contains('#');
        let mut out = base.to_owned();
        if has_query {
            out.push_str("?[redacted]");
        }
        if has_fragment {
            out.push_str("#[redacted]");
        }
        return out;
    }
    if lower.starts_with("data:") {
        let rest = &trimmed[5..];
        let header = rest.split(',').next().unwrap_or("");
        let essence = sanitize_mime_essence(header).unwrap_or_else(|| "text/plain".to_owned());
        return format!("data:{essence};[redacted]");
    }
    if let Ok(parsed) = ae_url::Url::parse(trimmed) {
        return match parsed.protocol().as_str() {
            "http:" | "https:" => {
                let mut out = format!("{}//{}", parsed.protocol(), parsed.hostname());
                if let Some(port) = parsed.port() {
                    let _ = write!(out, ":{port}");
                }
                let path = parsed.pathname();
                if path.is_empty() {
                    out.push('/');
                } else {
                    out.push_str(&path);
                }
                if !parsed.search().is_empty() {
                    out.push_str("?[redacted]");
                }
                if !parsed.hash().is_empty() {
                    out.push_str("#[redacted]");
                }
                out
            }
            "file:" => {
                let path = parsed.pathname();
                let basename = path
                    .rsplit('/')
                    .find(|segment| !segment.is_empty())
                    .unwrap_or("file");
                format!("file://[redacted]/{basename}")
            }
            scheme => format!("{scheme}[redacted]"),
        };
    }
    if let Some((scheme, _)) = trimmed.split_once(':')
        && !scheme.is_empty()
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return format!("{}:[redacted]", scheme.to_ascii_lowercase());
    }
    "[redacted-invalid-url]".to_owned()
}

fn sanitize_mime_essence(raw: &str) -> Option<String> {
    let essence = raw.split(';').next().unwrap_or("").trim();
    if essence.is_empty() {
        return None;
    }
    let clean: String = essence
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '-' | '+' | '.'))
        .take(64)
        .collect();
    if clean.is_empty() {
        None
    } else {
        Some(clean.to_ascii_lowercase())
    }
}

fn serialize_record(seq: u64, ts_us: u64, ids: TraceIds, event: &TraceEvent) -> String {
    let mut out = String::with_capacity(256);
    let _ = write!(
        out,
        "{{\"schema\":\"{TRACE_SCHEMA}\",\"seq\":{seq},\"ts_us\":{ts_us},\"kind\":\"{}\"",
        event.kind_name()
    );
    write_opt_u64(&mut out, "tab_id", ids.tab_id);
    write_opt_u64(&mut out, "document_id", ids.document_id);
    write_opt_u64(&mut out, "navigation_generation", ids.navigation_generation);
    write_opt_u64(&mut out, "request_id", ids.request_id);
    write_opt_u64(&mut out, "input_event_id", ids.input_event_id);
    write_opt_u64(&mut out, "presented_frame_id", ids.presented_frame_id);
    write_event_fields(&mut out, event);
    out.push('}');
    out
}

fn write_opt_u64(out: &mut String, key: &str, value: Option<u64>) {
    if let Some(val) = value {
        let _ = write!(out, ",\"{key}\":{val}");
    }
}

fn write_text_meta(out: &mut String, key: &str, meta: RedactedTextMeta) {
    let _ = write!(
        out,
        ",\"{key}\":{{\"char_count\":{},\"byte_len\":{},\"is_secure\":{}}}",
        meta.char_count, meta.byte_len, meta.is_secure
    );
}

fn write_event_fields(out: &mut String, event: &TraceEvent) {
    match event {
        TraceEvent::SessionStart {
            viewport_pts,
            backing_scale,
        } => {
            let _ = write!(
                out,
                ",\"viewport_pts\":[{},{}],\"backing_scale\":{backing_scale:.2}",
                viewport_pts.0, viewport_pts.1
            );
        }
        TraceEvent::SessionEnd {
            reason,
            tabs,
            navigations,
            frames_presented,
        } => {
            let _ = write!(
                out,
                ",\"reason\":\"{}\",\"tabs\":{tabs},\"navigations\":{navigations},\"frames_presented\":{frames_presented}",
                escape_json_str(reason)
            );
        }
        TraceEvent::TabOpen { url }
        | TraceEvent::TabActivate { url }
        | TraceEvent::TabClose { url } => {
            let _ = write!(out, ",\"url\":\"{}\"", escape_json_str(url.as_str()));
        }
        TraceEvent::InputPointer { .. }
        | TraceEvent::InputKey { .. }
        | TraceEvent::InputIme { .. }
        | TraceEvent::InputClipboard { .. } => write_input_event_fields(out, event),
        TraceEvent::NavigationStart { .. }
        | TraceEvent::NavigationRedirect { .. }
        | TraceEvent::NavigationResponse { .. }
        | TraceEvent::NavigationCommit { .. }
        | TraceEvent::NavigationCancel { .. }
        | TraceEvent::NavigationFail { .. }
        | TraceEvent::HistoryTraverse { .. } => write_navigation_event_fields(out, event),
        TraceEvent::FrameRejected { frame, why_stale } => {
            let _ = write!(
                out,
                ",\"frame\":{frame},\"why_stale\":\"{}\"",
                escape_json_str(why_stale)
            );
        }
        TraceEvent::FramePresent {
            outcome,
            pixels_uploaded,
            present_us,
            visible,
        } => {
            let _ = write!(
                out,
                ",\"outcome\":\"{outcome}\",\"pixels_uploaded\":{pixels_uploaded},\"present_us\":{present_us},\"visible\":{visible}"
            );
        }
        TraceEvent::JourneyStep {
            step_index,
            command,
            ok,
        } => {
            let _ = write!(
                out,
                ",\"step_index\":{step_index},\"command\":\"{command}\",\"ok\":{ok}"
            );
        }
    }
}

fn write_input_event_fields(out: &mut String, event: &TraceEvent) {
    match event {
        TraceEvent::InputPointer {
            action,
            button,
            region,
            click_count,
        } => {
            let _ = write!(
                out,
                ",\"action\":\"{action}\",\"button\":\"{button}\",\"region\":\"{region}\",\"click_count\":{click_count}"
            );
        }
        TraceEvent::InputKey {
            key_class,
            focus,
            modifiers,
            text,
        } => {
            let _ = write!(
                out,
                ",\"key_class\":\"{key_class}\",\"focus\":\"{focus}\",\"modifiers\":{modifiers}"
            );
            if let Some(meta) = text {
                write_text_meta(out, "text", *meta);
            }
        }
        TraceEvent::InputIme { phase, focus, text } => {
            let _ = write!(out, ",\"phase\":\"{phase}\",\"focus\":\"{focus}\"");
            write_text_meta(out, "text", *text);
        }
        TraceEvent::InputClipboard {
            action,
            focus,
            text,
            blocked_secure,
        } => {
            let _ = write!(
                out,
                ",\"action\":\"{action}\",\"focus\":\"{focus}\",\"blocked_secure\":{blocked_secure}"
            );
            write_text_meta(out, "text", *text);
        }
        _ => {}
    }
}

fn write_navigation_event_fields(out: &mut String, event: &TraceEvent) {
    match event {
        TraceEvent::NavigationStart { url, method } => {
            let _ = write!(
                out,
                ",\"url\":\"{}\",\"method\":\"{method}\"",
                escape_json_str(url.as_str())
            );
        }
        TraceEvent::NavigationRedirect { from, to, status } => {
            let _ = write!(
                out,
                ",\"from\":\"{}\",\"to\":\"{}\",\"status\":{status}",
                escape_json_str(from.as_str()),
                escape_json_str(to.as_str())
            );
        }
        TraceEvent::NavigationResponse {
            url,
            status,
            headers,
        } => {
            let _ = write!(
                out,
                ",\"url\":\"{}\",\"status\":{status},\"header_count\":{},\"cookie_count\":{}",
                escape_json_str(url.as_str()),
                headers.header_count,
                headers.cookie_count
            );
            if let Some(ct) = &headers.content_type_essence {
                let _ = write!(out, ",\"content_type\":\"{}\"", escape_json_str(ct));
            }
            if let Some(len) = headers.content_length {
                let _ = write!(out, ",\"content_length\":{len}");
            }
        }
        TraceEvent::NavigationCommit {
            url,
            same_document,
            restored_from_bfcache,
        } => {
            let _ = write!(
                out,
                ",\"url\":\"{}\",\"same_document\":{same_document},\"restored_from_bfcache\":{restored_from_bfcache}",
                escape_json_str(url.as_str())
            );
        }
        TraceEvent::NavigationCancel { url, reason } => {
            let _ = write!(
                out,
                ",\"url\":\"{}\",\"reason\":\"{reason}\"",
                escape_json_str(url.as_str())
            );
        }
        TraceEvent::NavigationFail {
            url,
            category,
            status,
            renderer_loss,
        } => {
            let _ = write!(
                out,
                ",\"url\":\"{}\",\"category\":\"{category}\",\"renderer_loss\":{renderer_loss}",
                escape_json_str(url.as_str())
            );
            if let Some(code) = status {
                let _ = write!(out, ",\"status\":{code}");
            }
        }
        TraceEvent::HistoryTraverse {
            direction,
            url,
            restored_from_bfcache,
        } => {
            let _ = write!(
                out,
                ",\"direction\":\"{direction}\",\"url\":\"{}\",\"restored_from_bfcache\":{restored_from_bfcache}",
                escape_json_str(url.as_str())
            );
        }
        _ => {}
    }
}

fn escape_json_str(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(escaped, "\\u{:04x}", c as u32);
            }
            c => escaped.push(c),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::{
        RedactedHeadersMeta, RedactedTextMeta, RedactedUrl, SessionTrace, TRACE_SCHEMA, TraceEvent,
        TraceIds, redact_url,
    };

    #[test]
    fn redact_url_strips_userinfo_query_fragment_paths_and_data_payloads() {
        let http = redact_url("https://alice:s3cr3t@example.com:8443/login?token=abc&sid=9#frag");
        assert_eq!(http, "https://example.com:8443/login?[redacted]#[redacted]");
        for secret in ["alice", "s3cr3t", "token", "abc", "sid", "frag"] {
            assert!(!http.contains(secret), "leaked {secret} in {http}");
        }

        let clean_http = redact_url("https://withaux.com/docs/intro");
        assert_eq!(clean_http, "https://withaux.com/docs/intro");

        let local = redact_url("file:///home/private-user/secret-dir/test.html?a=1#h");
        assert_eq!(local, "file://[redacted]/test.html");
        assert!(!local.contains("private-user"));
        assert!(!local.contains("secret-dir"));

        let data =
            redact_url("data:text/html;charset=utf-8;base64,PHNjcmlwdD5zZWNyZXQ8L3NjcmlwdD4=");
        assert_eq!(data, "data:text/html;[redacted]");
        assert!(!data.contains("PHNjcmlwdD"));

        assert_eq!(redact_url("about:newtab"), "about:newtab");
        assert_eq!(
            redact_url("about:error?secret=1#hash"),
            "about:error?[redacted]#[redacted]"
        );
        assert_eq!(
            redact_url("javascript:alert(document.cookie)"),
            "javascript:[redacted]"
        );
        assert_eq!(
            redact_url("not a valid url with secret"),
            "[redacted-invalid-url]"
        );
    }

    #[test]
    fn redacted_headers_never_retain_cookie_or_auth_values() {
        let meta = RedactedHeadersMeta::from_headers([
            ("Authorization", "Bearer top-secret-jwt"),
            ("Cookie", "session=super-secret-cookie"),
            ("Set-Cookie", "sid=another-secret; HttpOnly"),
            ("Content-Type", "text/html; charset=utf-8; boundary=secret"),
            ("Content-Length", "4096"),
        ]);
        assert_eq!(meta.header_count, 5);
        assert_eq!(meta.cookie_count, 2);
        assert_eq!(meta.content_type_essence.as_deref(), Some("text/html"));
        assert_eq!(meta.content_length, Some(4096));
    }

    #[test]
    fn trace_emits_correlated_jsonl_with_zero_sensitive_leaks() {
        let mut trace = SessionTrace::in_memory();
        let ids = TraceIds {
            tab_id: Some(1),
            document_id: Some(2),
            navigation_generation: Some(3),
            request_id: Some(4),
            input_event_id: Some(5),
            presented_frame_id: Some(6),
        };
        trace.record(
            ids,
            &TraceEvent::InputKey {
                key_class: "printable",
                focus: "page",
                modifiers: 0,
                text: Some(RedactedTextMeta::from_text("MySuperSecretPassword!", true)),
            },
        );
        trace.record(
            ids,
            &TraceEvent::NavigationResponse {
                url: RedactedUrl::from_raw("https://user:pass@bank.test/acct?ssn=123-45-6789#sec"),
                status: 200,
                headers: RedactedHeadersMeta::from_headers([
                    ("Set-Cookie", "auth=secret-cookie-val"),
                    ("Authorization", "Bearer leaked-token"),
                    ("Content-Type", "text/html; charset=utf-8"),
                ]),
            },
        );
        trace.record(
            ids,
            &TraceEvent::InputClipboard {
                action: "copy",
                focus: "page",
                text: RedactedTextMeta::from_text("copied-secret-text", true),
                blocked_secure: true,
            },
        );

        let lines = trace.memory_lines();
        assert_eq!(lines.len(), 3);
        let joined = lines.join("\n");
        assert!(joined.contains(TRACE_SCHEMA));
        for key in [
            "\"tab_id\":1",
            "\"document_id\":2",
            "\"navigation_generation\":3",
            "\"request_id\":4",
            "\"input_event_id\":5",
            "\"presented_frame_id\":6",
            "\"seq\":1",
            "\"seq\":3",
            "\"ts_us\":",
            "\"blocked_secure\":true",
        ] {
            assert!(joined.contains(key), "missing {key} in {joined}");
        }
        for secret in [
            "MySuperSecretPassword",
            "user",
            "pass",
            "123-45-6789",
            "secret-cookie-val",
            "leaked-token",
            "copied-secret-text",
        ] {
            assert!(!joined.contains(secret), "leaked {secret} in {joined}");
        }
    }

    #[test]
    fn open_file_writes_streaming_jsonl_and_default_env_is_disabled() -> Result<(), String> {
        if std::env::var_os(super::TRACE_ENV).is_none() {
            assert!(SessionTrace::from_env().is_none());
        }
        let path = std::env::temp_dir().join(format!(
            "aux-trace-unit-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        {
            let mut trace = SessionTrace::open_file(path.clone())?;
            trace.record(
                TraceIds {
                    tab_id: Some(1),
                    ..TraceIds::default()
                },
                &TraceEvent::TabOpen {
                    url: RedactedUrl::from_raw("https://example.com/a?secret=1"),
                },
            );
            assert_eq!(trace.events_recorded(), 1);
        }
        let raw = std::fs::read_to_string(&path).map_err(|err| err.to_string())?;
        let _ = std::fs::remove_file(&path);
        assert!(raw.contains(TRACE_SCHEMA));
        assert!(raw.contains("https://example.com/a?[redacted]"));
        assert!(!raw.contains("secret"));
        Ok(())
    }
}
