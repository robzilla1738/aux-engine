//! Diagnostics: monotonic timestamps, bounded correlation records, redaction,
//! and separately counted outcome classes.
//!
//! Counters are deliberately not a single "errors" figure. Errors,
//! cancellations, deadline exits, dropped messages, frame misses, coalesces, and
//! byte copies each have their own cell so a run cannot improve one number by
//! hiding another.
//!
//! Timestamps are host-monotonic microseconds from the engine origin; they never
//! mix clocks. Records store no frame bytes and no evaluation payload, only
//! counts, and URLs are redacted before they reach a record.
//!
//! Spec: Moonshot 03 contract row "Diagnostics".

use std::time::Instant;

use super::event::Correlation;

/// Source of monotonic microseconds.
pub trait Clock {
    /// Microseconds since this clock's origin. Must never go backwards.
    fn now_us(&self) -> u64;
}

/// Wall-clock independent monotonic clock backed by [`Instant`].
#[derive(Debug)]
pub struct MonotonicClock {
    origin: Instant,
}

impl MonotonicClock {
    /// Starts a clock.
    #[must_use]
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Default for MonotonicClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for MonotonicClock {
    fn now_us(&self) -> u64 {
        // `Instant` is monotonic by contract; the value is clamped into `u64`.
        let micros = self.origin.elapsed().as_micros();
        u64::try_from(micros).unwrap_or(u64::MAX)
    }
}

/// Fixed-step clock for deterministic tests.
#[derive(Debug)]
pub struct StepClock {
    step_us: u64,
    now: std::cell::Cell<u64>,
}

impl StepClock {
    /// Advances by `step_us` on every read.
    #[must_use]
    pub const fn new(step_us: u64) -> Self {
        Self {
            step_us,
            now: std::cell::Cell::new(0),
        }
    }
}

impl Clock for StepClock {
    fn now_us(&self) -> u64 {
        let next = self.now.get().saturating_add(self.step_us);
        self.now.set(next);
        next
    }
}

/// Category an error or cancellation belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutcomeClass {
    /// A call was rejected (validation, stale handle, unsupported ordering).
    Error,
    /// Work was cancelled by the host, a traversal, or a close.
    Cancellation,
    /// Script hit its wall-clock deadline.
    DeadlineExit,
    /// An event was dropped because the queue was full.
    DroppedMessage,
    /// A presented frame missed the frame budget.
    FrameMiss,
    /// A frame was coalesced into a newer replaceable frame.
    Coalesced,
    /// Bytes were copied by the engine on this path.
    Copy,
    /// A stale frame or navigation was rejected.
    Stale,
    /// A document committed.
    Commit,
    /// A renderer exited; expected during recovery, so it is not an error.
    RendererLoss,
}

impl OutcomeClass {
    /// Label used in traces.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Cancellation => "cancellation",
            Self::DeadlineExit => "deadline_exit",
            Self::DroppedMessage => "dropped_message",
            Self::FrameMiss => "frame_miss",
            Self::Coalesced => "coalesced",
            Self::Copy => "copy",
            Self::Stale => "stale",
            Self::Commit => "commit",
            Self::RendererLoss => "renderer_loss",
        }
    }
}

/// Separately counted outcomes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    /// Rejections.
    pub errors: u64,
    /// Cancellations.
    pub cancellations: u64,
    /// Deadline exits.
    pub deadline_exits: u64,
    /// Events dropped on overflow.
    pub dropped_messages: u64,
    /// Presented frames past their budget.
    pub frame_misses: u64,
    /// Frames absorbed by coalescing.
    pub coalesced: u64,
    /// Frames that had to be copied by the engine.
    pub copies: u64,
    /// Stale frames or navigations rejected.
    pub stale: u64,
    /// Events emitted.
    pub emitted: u64,
    /// Navigation requests accepted.
    pub navigations: u64,
    /// Frames accepted.
    pub frames: u64,
    /// Frames presented.
    pub presented: u64,
    /// Documents committed.
    pub commits: u64,
    /// Renderer exits.
    pub renderer_losses: u64,
}

impl Counters {
    /// Adds one to the cell for `class`.
    pub fn bump(&mut self, class: OutcomeClass) {
        match class {
            OutcomeClass::Error => self.errors = self.errors.saturating_add(1),
            OutcomeClass::Cancellation => self.cancellations = self.cancellations.saturating_add(1),
            OutcomeClass::DeadlineExit => {
                self.deadline_exits = self.deadline_exits.saturating_add(1);
            }
            OutcomeClass::DroppedMessage => {
                self.dropped_messages = self.dropped_messages.saturating_add(1);
            }
            OutcomeClass::FrameMiss => self.frame_misses = self.frame_misses.saturating_add(1),
            OutcomeClass::Coalesced => self.coalesced = self.coalesced.saturating_add(1),
            OutcomeClass::Copy => self.copies = self.copies.saturating_add(1),
            OutcomeClass::Stale => self.stale = self.stale.saturating_add(1),
            OutcomeClass::Commit => self.commits = self.commits.saturating_add(1),
            OutcomeClass::RendererLoss => {
                self.renderer_losses = self.renderer_losses.saturating_add(1);
            }
        }
    }
}

/// One bounded record with full correlation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagRecord {
    /// Monotonic microseconds.
    pub ts_us: u64,
    /// Correlation.
    pub correlation: Correlation,
    /// Site (registrable domain) the record belongs to.
    pub site: String,
    /// Renderer PID, when one owns the document.
    pub renderer_pid: Option<u32>,
    /// Outcome class.
    pub class: OutcomeClass,
    /// Redacted payload (URL, capability, error label).
    pub payload: String,
}

/// Record ring and counters.
#[derive(Debug)]
pub struct Diagnostics {
    counters: Counters,
    records: std::collections::VecDeque<DiagRecord>,
    capacity: usize,
    record_retention: bool,
}

impl Diagnostics {
    /// Builds diagnostics retaining up to `capacity` records, or none when
    /// `record_retention` is false.
    #[must_use]
    pub const fn new(capacity: usize, record_retention: bool) -> Self {
        Self {
            counters: Counters {
                errors: 0,
                cancellations: 0,
                deadline_exits: 0,
                dropped_messages: 0,
                frame_misses: 0,
                coalesced: 0,
                copies: 0,
                commits: 0,
                renderer_losses: 0,
                stale: 0,
                emitted: 0,
                navigations: 0,
                frames: 0,
                presented: 0,
            },
            records: std::collections::VecDeque::new(),
            capacity,
            record_retention,
        }
    }

    /// Counter snapshot.
    #[must_use]
    pub const fn counters(&self) -> &Counters {
        &self.counters
    }

    /// Records, oldest first.
    pub fn records(&self) -> impl Iterator<Item = &DiagRecord> {
        self.records.iter()
    }

    /// Records retained.
    #[must_use]
    pub fn record_count(&self) -> usize {
        self.records.len()
    }

    /// Counts `class`.
    pub fn bump(&mut self, class: OutcomeClass) {
        self.counters.bump(class);
    }

    /// Counts an accepted navigation request.
    pub fn count_navigation(&mut self) {
        self.counters.navigations = self.counters.navigations.saturating_add(1);
    }

    /// Counts a presented frame.
    pub fn count_presented(&mut self) {
        self.counters.presented = self.counters.presented.saturating_add(1);
    }

    /// Counts an accepted frame.
    pub fn count_frame(&mut self) {
        self.counters.frames = self.counters.frames.saturating_add(1);
    }

    /// Counts an emitted event.
    pub fn count_event(&mut self) {
        self.counters.emitted = self.counters.emitted.saturating_add(1);
    }

    /// Stores a record, evicting the oldest when full.
    pub fn record(
        &mut self,
        ts_us: u64,
        correlation: Correlation,
        site: &str,
        renderer_pid: Option<u32>,
        class: OutcomeClass,
        payload: &str,
    ) {
        self.counters.bump(class);
        if !self.record_retention || self.capacity == 0 {
            return;
        }
        if self.records.len() == self.capacity {
            self.records.pop_front();
        }
        self.records.push_back(DiagRecord {
            ts_us,
            correlation,
            site: site.to_owned(),
            renderer_pid,
            class,
            payload: redact_payload(payload),
        });
    }
}

/// Redacts a payload before retention.
///
/// URLs lose userinfo, query, and fragment; anything else is cut to 96 chars so a
/// long script result cannot fill the ring.
#[must_use]
pub fn redact_payload(payload: &str) -> String {
    const MAX: usize = 96;
    let redacted = if payload.contains("://") {
        super::delegate::redact_url(payload)
    } else {
        payload.to_owned()
    };
    if redacted.chars().count() <= MAX {
        return redacted;
    }
    let mut cut: String = redacted.chars().take(MAX).collect();
    cut.push('…');
    cut
}
