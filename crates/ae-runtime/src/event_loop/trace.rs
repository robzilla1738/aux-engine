//! Per-frame rendering and wakeup trace for verifying event-loop invariants.
//!
//! Tracks `style`, `layout`, and `paint` passes per frame opportunity so tests
//! and harnesses can assert at most one pass of each per frame, and tracks
//! wakeup timestamps so hidden pages can be proved to wake at most once per
//! second.

/// Counters recorded during one "update the rendering" frame opportunity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct FrameTrace {
    /// Zero-based sequential frame index.
    pub(crate) frame_index: u64,
    /// Virtual clock timestamp (ms) observed at the start of this frame.
    pub(crate) timestamp_ms: i64,
    /// Number of style passes executed in this frame.
    pub(crate) style_passes: u32,
    /// Number of layout passes executed in this frame.
    pub(crate) layout_passes: u32,
    /// Number of paint passes executed in this frame.
    pub(crate) paint_passes: u32,
    /// Number of `requestAnimationFrame` callbacks executed in this frame.
    pub(crate) raf_callbacks: usize,
}

/// Ordered trace of frames and wakeups produced by an [`crate::EventLoop`] run.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct EventLoopTrace {
    /// Recorded rendering opportunities.
    pub(crate) frames: Vec<FrameTrace>,
    /// Virtual clock timestamps (ms) of every hidden-page wakeup.
    pub(crate) hidden_wake_timestamps_ms: Vec<i64>,
    /// Number of microtask checkpoints executed.
    pub(crate) microtask_checkpoints: u64,
}

impl EventLoopTrace {
    /// Opens a new frame trace entry at `timestamp_ms`.
    pub(crate) fn begin_frame(&mut self, timestamp_ms: i64) {
        let frame_index = u64::try_from(self.frames.len()).unwrap_or(u64::MAX);
        self.frames.push(FrameTrace {
            frame_index,
            timestamp_ms,
            ..FrameTrace::default()
        });
    }

    /// Records a style pass in the current frame.
    pub(crate) fn record_style_pass(&mut self) {
        if let Some(frame) = self.frames.last_mut() {
            frame.style_passes = frame.style_passes.saturating_add(1);
        }
    }

    /// Records a layout pass in the current frame.
    #[cfg(test)]
    pub(crate) fn record_layout_pass(&mut self) {
        if let Some(frame) = self.frames.last_mut() {
            frame.layout_passes = frame.layout_passes.saturating_add(1);
        }
    }

    /// Records a paint pass in the current frame.
    #[cfg(test)]
    pub(crate) fn record_paint_pass(&mut self) {
        if let Some(frame) = self.frames.last_mut() {
            frame.paint_passes = frame.paint_passes.saturating_add(1);
        }
    }

    /// Records how many `requestAnimationFrame` callbacks ran in the current frame.
    pub(crate) fn record_raf_callbacks(&mut self, count: usize) {
        if let Some(frame) = self.frames.last_mut() {
            frame.raf_callbacks = frame.raf_callbacks.saturating_add(count);
        }
    }

    /// Records a hidden-page wakeup at `timestamp_ms`.
    pub(crate) fn record_hidden_wake(&mut self, timestamp_ms: i64) {
        self.hidden_wake_timestamps_ms.push(timestamp_ms);
    }

    /// Records one completed microtask checkpoint.
    pub(crate) fn record_microtask_checkpoint(&mut self) {
        self.microtask_checkpoints = self.microtask_checkpoints.saturating_add(1);
    }

    /// Maximum style passes executed in any single frame.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn max_style_per_frame(&self) -> u32 {
        self.frames
            .iter()
            .map(|frame| frame.style_passes)
            .max()
            .unwrap_or(0)
    }

    /// Maximum layout passes executed in any single frame.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn max_layout_per_frame(&self) -> u32 {
        self.frames
            .iter()
            .map(|frame| frame.layout_passes)
            .max()
            .unwrap_or(0)
    }

    /// Maximum paint passes executed in any single frame.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn max_paint_per_frame(&self) -> u32 {
        self.frames
            .iter()
            .map(|frame| frame.paint_passes)
            .max()
            .unwrap_or(0)
    }

    /// Maximum number of hidden-page wakeups within any half-open 1,000 ms window `[t, t + 1000)`.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn max_hidden_wakeups_per_second(&self) -> usize {
        let mut best = 0;
        for (start, &t0) in self.hidden_wake_timestamps_ms.iter().enumerate() {
            let end = t0.saturating_add(1_000);
            let mut count = 0;
            for &t in &self.hidden_wake_timestamps_ms[start..] {
                if t < end {
                    count += 1;
                } else {
                    break;
                }
            }
            if count > best {
                best = count;
            }
        }
        best
    }

    /// Checks LOOP-01 invariants: at most one style/layout/paint pass per frame
    /// and at most one hidden-page wakeup per second.
    ///
    /// # Errors
    /// Returns a human-readable violation description when any invariant fails.
    #[cfg(test)]
    pub(crate) fn verify_invariants(&self) -> Result<(), String> {
        for frame in &self.frames {
            if frame.style_passes > 1 {
                return Err(format!(
                    "frame {} ran {} style passes (max 1)",
                    frame.frame_index, frame.style_passes
                ));
            }
            if frame.layout_passes > 1 {
                return Err(format!(
                    "frame {} ran {} layout passes (max 1)",
                    frame.frame_index, frame.layout_passes
                ));
            }
            if frame.paint_passes > 1 {
                return Err(format!(
                    "frame {} ran {} paint passes (max 1)",
                    frame.frame_index, frame.paint_passes
                ));
            }
        }
        let max_hidden = self.max_hidden_wakeups_per_second();
        if max_hidden > 1 {
            return Err(format!(
                "hidden page woke {max_hidden} times within 1000 ms (max 1)"
            ));
        }
        Ok(())
    }
}
