#![forbid(unsafe_code)]

//! Frozen Moonshot 03 JSONL trace writer.
//!
//! Format authority: `evidence/moonshot03/TRACE-FORMAT.md` (schema
//! `aux-engine/moonshot03-trace/1`, frozen by node B). One JSON object per line,
//! append-only, monotonic sequence, monotonic timestamps relative to this
//! writer, redacted payloads by the caller.
//!
//! Counters stay separate: [`Counters`] holds one number per failure kind, and
//! every increment also writes the matching `kind`, so a report can be
//! re-derived from the file alone.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::time::Instant;

/// Frozen schema identifier.
pub const SCHEMA: &str = "aux-engine/moonshot03-trace/1";

/// One JSON value in a trace line.
#[derive(Debug, Clone)]
pub enum Val {
    /// Unsigned number.
    Num(u64),
    /// Signed number.
    Int(i64),
    /// String, escaped by the writer.
    Str(String),
    /// Boolean.
    Bool(bool),
}

/// Separate counters, one per failure kind.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counters {
    /// `error` lines.
    pub errors: u64,
    /// `cancelled` lines.
    pub cancellations: u64,
    /// `deadline_exit` lines.
    pub deadline_exits: u64,
    /// `dropped` lines.
    pub dropped: u64,
    /// `frame_rejected` lines whose reason is staleness.
    pub frame_misses: u64,
    /// `stale_input` lines: a command refused for a retired generation.
    pub stale_inputs: u64,
    /// `frame_produced`/`frame_presented` copies of pixel bytes.
    pub copies: u64,
}

/// Appending trace writer.
#[derive(Debug)]
pub struct Trace {
    file: File,
    base: Instant,
    seq: u64,
    node: &'static str,
    host: &'static str,
    counters: Counters,
}

impl Trace {
    /// Creates (or appends to) `path` for node `node` and host kind `host`.
    ///
    /// # Errors
    /// Returns [`io::Error`] when the file cannot be opened.
    pub fn create(path: &Path, node: &'static str, host: &'static str) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            file,
            base: Instant::now(),
            seq: 0,
            node,
            host,
            counters: Counters::default(),
        })
    }

    /// A trace that only counts, for callers that have no file to write.
    ///
    /// Writes to a per-process sink so the counters stay meaningful in tests and
    /// in shutdown paths that run outside a measurement.
    ///
    /// # Panics
    /// Panics when even `/dev/null` cannot be opened.
    #[must_use]
    #[allow(clippy::unwrap_used)]
    pub fn sink() -> Self {
        let path =
            std::env::temp_dir().join(format!("ae-kernel-trace-sink-{}.jsonl", std::process::id()));
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .or_else(|_| File::create(&path))
            .unwrap_or_else(|_| File::create("/dev/null").unwrap());
        Self {
            file,
            base: Instant::now(),
            seq: 0,
            node: "P",
            host: "headless",
            counters: Counters::default(),
        }
    }

    /// Counters so far.
    #[must_use]
    pub const fn counters(&self) -> Counters {
        self.counters
    }

    /// Appends one event.
    ///
    /// # Errors
    /// Returns [`io::Error`] when the write fails.
    pub fn event(
        &mut self,
        kind: &str,
        view: Option<u64>,
        pid: Option<u32>,
        fields: &[(&str, Val)],
    ) -> io::Result<()> {
        self.seq = self.seq.saturating_add(1);
        let t_ns = u64::try_from(self.base.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let mut line = String::with_capacity(128);
        line.push_str("{\"schema\":\"");
        line.push_str(SCHEMA);
        line.push_str("\",\"seq\":");
        line.push_str(&self.seq.to_string());
        line.push_str(",\"t_ns\":");
        line.push_str(&t_ns.to_string());
        line.push_str(",\"node\":\"");
        line.push_str(self.node);
        line.push_str("\",\"kind\":\"");
        escape_into(&mut line, kind);
        line.push_str("\",\"host\":\"");
        line.push_str(self.host);
        line.push('"');
        if let Some(view) = view {
            line.push_str(",\"view\":\"view-");
            line.push_str(&view.to_string());
            line.push('"');
        }
        if let Some(pid) = pid {
            line.push_str(",\"renderer_pid\":");
            line.push_str(&pid.to_string());
        }
        for (key, value) in fields {
            line.push(',');
            line.push('"');
            escape_into(&mut line, key);
            line.push_str("\":");
            write_value(&mut line, value);
        }
        line.push_str("}\n");
        self.file.write_all(line.as_bytes())?;
        self.file.flush()
    }

    /// Records a counter increment and its event.
    ///
    /// # Errors
    /// Returns [`io::Error`] when the write fails.
    pub fn counted(
        &mut self,
        kind: CounterKind,
        view: Option<u64>,
        pid: Option<u32>,
        fields: &[(&str, Val)],
    ) -> io::Result<()> {
        match kind {
            CounterKind::Error => self.counters.errors = self.counters.errors.saturating_add(1),
            CounterKind::Cancelled => {
                self.counters.cancellations = self.counters.cancellations.saturating_add(1);
            }
            CounterKind::DeadlineExit => {
                self.counters.deadline_exits = self.counters.deadline_exits.saturating_add(1);
            }
            CounterKind::Dropped => self.counters.dropped = self.counters.dropped.saturating_add(1),
            CounterKind::FrameMiss => {
                self.counters.frame_misses = self.counters.frame_misses.saturating_add(1);
            }
            CounterKind::StaleInput => {
                self.counters.stale_inputs = self.counters.stale_inputs.saturating_add(1);
            }
            CounterKind::Copy => self.counters.copies = self.counters.copies.saturating_add(1),
        }
        self.event(kind.as_str(), view, pid, fields)
    }

    /// Writes the final counter line so a consumer never has to guess.
    ///
    /// # Errors
    /// Returns [`io::Error`] when the write fails.
    pub fn close(&mut self) -> io::Result<()> {
        let c = self.counters;
        self.event(
            "counters",
            None,
            None,
            &[
                ("errors", Val::Num(c.errors)),
                ("cancellations", Val::Num(c.cancellations)),
                ("deadline_exits", Val::Num(c.deadline_exits)),
                ("dropped", Val::Num(c.dropped)),
                ("frame_misses", Val::Num(c.frame_misses)),
                ("stale_inputs", Val::Num(c.stale_inputs)),
                ("copies", Val::Num(c.copies)),
            ],
        )
    }
}

/// Failure kinds that carry their own counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CounterKind {
    /// A protocol, IPC or renderer error.
    Error,
    /// A cancelled task.
    Cancelled,
    /// A bounded wait that expired.
    DeadlineExit,
    /// A message dropped by a bounded queue.
    Dropped,
    /// A frame rejected as stale.
    FrameMiss,
    /// A command refused because its generation was retired.
    StaleInput,
    /// A copy of pixel bytes.
    Copy,
}

impl CounterKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Cancelled => "cancelled",
            Self::DeadlineExit => "deadline_exit",
            Self::Dropped => "dropped",
            Self::FrameMiss => "frame_rejected",
            Self::StaleInput => "stale_input",
            Self::Copy => "copies",
        }
    }
}

/// Keeps a URL's scheme, host and path and collapses the query to `?<n>`.
#[must_use]
pub fn redact_url(url: &str) -> String {
    let (base, query) = url.split_once('?').unwrap_or((url, ""));
    if query.is_empty() {
        return base.to_owned();
    }
    let parts = query.split('&').count();
    format!("{base}?{parts}")
}

fn write_value(out: &mut String, value: &Val) {
    match value {
        Val::Num(n) => out.push_str(&n.to_string()),
        Val::Int(n) => out.push_str(&n.to_string()),
        Val::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Val::Str(text) => {
            out.push('"');
            escape_into(out, text);
            out.push('"');
        }
    }
}

fn escape_into(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                out.push_str("\\u{");
                out.push_str(&u32::from(c).to_string());
                out.push('}');
            }
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_keeps_origin_and_counts_query_parts() {
        assert_eq!(
            redact_url("https://a.test:8443/p/q?x=1&y=2"),
            "https://a.test:8443/p/q?2"
        );
        assert_eq!(redact_url("https://a.test/p"), "https://a.test/p");
    }

    #[test]
    fn counters_and_sequence_are_separate_lines() -> io::Result<()> {
        let dir = std::env::temp_dir().join("ae-kernel-trace-test");
        // Unique per process so two concurrent `cargo test` runs cannot share it.
        let path = dir.join(format!("t-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut trace = Trace::create(&path, "P", "headless")?;
        trace.counted(CounterKind::Error, Some(1), Some(9), &[])?;
        trace.counted(CounterKind::Copy, None, None, &[])?;
        trace.close()?;
        let text = std::fs::read_to_string(&path)?;
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].contains("\"kind\":\"error\""));
        assert!(lines[1].contains("\"kind\":\"copies\""));
        assert!(lines[2].contains("\"errors\":1"));
        assert!(lines[2].contains("\"copies\":1"));
        assert!(lines[0].contains("\"seq\":1"));
        assert!(lines[1].contains("\"seq\":2"));
        Ok(())
    }
}
