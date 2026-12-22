//! Scheduling, timer throttling, alignment, and hidden-page wake policy.
//!
//! Spec: WHATWG HTML §8.4 (event loop processing model), §8.6.1 ("run steps
//! after a timeout"), and background-tab throttling conventions.

/// Maximum timer nesting level before the 4 ms clamp applies (WHATWG HTML §8.6.1 step 11).
#[cfg(test)]
pub(crate) const TIMER_NESTING_CLAMP_LEVEL: u32 = 5;

/// Minimum delay in milliseconds once timer nesting exceeds [`TIMER_NESTING_CLAMP_LEVEL`].
#[cfg(test)]
pub(crate) const TIMER_NESTING_MIN_DELAY_MS: i64 = 4;

/// Minimum wakeup spacing in milliseconds for hidden/background pages (<= 1 wake/sec).
pub(crate) const HIDDEN_PAGE_WAKE_INTERVAL_MS: i64 = 1_000;

/// Maximum idle period length in milliseconds (W3C requestIdleCallback §5.2).
#[cfg(test)]
pub(crate) const IDLE_PERIOD_MAX_MS: f64 = 50.0;

/// Default frame interval in milliseconds for 60 Hz rendering opportunities.
#[cfg(test)]
pub(crate) const DEFAULT_FRAME_INTERVAL_MS: f64 = 1_000.0 / 60.0;

/// Policy parameters governing timer alignment, throttling, and visibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EventLoopPolicy {
    /// Whether the document is currently hidden (background tab / occluded).
    pub(crate) hidden: bool,
    /// Timer wakeup interval enforced while `hidden` is `true`.
    pub(crate) hidden_wake_interval_ms: i64,
    /// Optional alignment quantum (ms) for foreground timer coalescing (`0` = exact).
    pub(crate) foreground_timer_alignment_ms: i64,
    /// Last timestamp (ms) at which a hidden-page wakeup fired.
    pub(crate) last_hidden_wake_ms: Option<i64>,
}

impl Default for EventLoopPolicy {
    fn default() -> Self {
        Self {
            hidden: false,
            hidden_wake_interval_ms: HIDDEN_PAGE_WAKE_INTERVAL_MS,
            foreground_timer_alignment_ms: 0,
            last_hidden_wake_ms: None,
        }
    }
}

impl EventLoopPolicy {
    /// Policy for a hidden/background page capped at at most one wakeup per second.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn hidden() -> Self {
        Self {
            hidden: true,
            hidden_wake_interval_ms: HIDDEN_PAGE_WAKE_INTERVAL_MS,
            foreground_timer_alignment_ms: 0,
            last_hidden_wake_ms: None,
        }
    }

    /// Computes the effective timeout delay after applying the WHATWG nesting
    /// clamp and foreground alignment.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn effective_timer_delay_ms(&self, requested_ms: i64, nesting_level: u32) -> i64 {
        let mut delay = requested_ms.max(0);
        if nesting_level > TIMER_NESTING_CLAMP_LEVEL && delay < TIMER_NESTING_MIN_DELAY_MS {
            delay = TIMER_NESTING_MIN_DELAY_MS;
        }
        if !self.hidden && self.foreground_timer_alignment_ms > 1 && delay > 0 {
            let q = self.foreground_timer_alignment_ms;
            let rem = delay % q;
            if rem != 0 {
                delay = delay.saturating_add(q - rem);
            }
        }
        delay
    }

    /// Aligns a timer wakeup deadline to respect the hidden-page throttle
    /// (`<= 1` wakeup per `hidden_wake_interval_ms`).
    #[must_use]
    pub(crate) fn align_wakeup_ms(&self, deadline_ms: i64) -> i64 {
        if !self.hidden {
            return deadline_ms;
        }
        let interval = self.hidden_wake_interval_ms.max(1);
        match self.last_hidden_wake_ms {
            Some(last) => deadline_ms.max(last.saturating_add(interval)),
            None => deadline_ms,
        }
    }

    /// Records that a wakeup occurred at `now_ms` when the page is hidden.
    pub(crate) fn note_wake(&mut self, now_ms: i64) {
        if self.hidden {
            self.last_hidden_wake_ms = Some(now_ms);
        }
    }

    /// Returns the remaining idle period budget capped by `IDLE_PERIOD_MAX_MS`,
    /// an upcoming rendering opportunity (when `has_pending_raf`), and the
    /// earliest pending timer deadline.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn idle_budget_ms(
        now_ms: f64,
        period_end_ms: f64,
        has_pending_raf: bool,
        next_timer_delta_ms: Option<f64>,
    ) -> f64 {
        let mut remaining = (period_end_ms - now_ms).clamp(0.0, IDLE_PERIOD_MAX_MS);
        if has_pending_raf {
            remaining = remaining.min(DEFAULT_FRAME_INTERVAL_MS);
        }
        if let Some(timer_delta) = next_timer_delta_ms {
            remaining = remaining.min(timer_delta.max(0.0));
        }
        remaining
    }
}
