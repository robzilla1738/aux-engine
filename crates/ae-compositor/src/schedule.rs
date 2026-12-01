//! Deadline schedule for a target refresh rate.
//!
//! Spec: Aux Engine SPEC §13 (display-locked scheduling up to 120–240 Hz).
//! Deadlines use integer nanoseconds: frame `n` is due at
//! `origin + (n * 1_000_000_000) / hz`. One hundred twenty frames at 120 Hz
//! therefore cover exactly one second. A late wake increments the dropped
//! counter. This is scheduler accounting, not a claim that a display presented
//! every frame.

use crate::error::{CompositorError, validation};

/// Maximum target rate. Matches the SPEC §13 upper bound of 240 Hz.
pub(crate) const MAX_TARGET_HZ: u32 = 240;

/// One scheduled frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameTicket {
    /// Frame index. Frame 0 is due at the schedule origin.
    pub index: u64,
    /// Absolute nanosecond deadline for this frame.
    pub deadline_ns: u64,
    /// Deadlines that passed since the previous [`FrameSchedule::begin_frame`]
    /// without a call. This is not a measured display drop count.
    pub dropped_since_previous: u64,
}

/// Frame deadline cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameSchedule {
    origin_ns: u64,
    target_hz: u32,
    next_index: u64,
    dropped: u64,
}

impl FrameSchedule {
    /// Schedule whose frame 0 is due at `origin_ns`.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] when `target_hz` is outside
    /// `1..=240`.
    pub fn new(origin_ns: u64, target_hz: u32) -> Result<Self, CompositorError> {
        if target_hz == 0 || target_hz > MAX_TARGET_HZ {
            return Err(validation("target refresh rate must be 1..=240 Hz"));
        }
        Ok(Self {
            origin_ns,
            target_hz,
            next_index: 0,
            dropped: 0,
        })
    }

    /// Configured target rate.
    #[must_use]
    pub const fn target_hz(self) -> u32 {
        self.target_hz
    }

    /// Deadlines missed by late wakes. Not a display measurement.
    #[must_use]
    pub const fn dropped(self) -> u64 {
        self.dropped
    }

    /// Absolute deadline of `index`, if the product fits in `u64`.
    #[must_use]
    pub fn deadline_ns(self, index: u64) -> Option<u64> {
        let hz = u64::from(self.target_hz);
        let product = index.checked_mul(1_000_000_000)?;
        self.origin_ns.checked_add(product / hz)
    }

    /// Advances to the frame whose deadline is the first one at or after `now_ns`.
    ///
    /// Calling this again before that deadline schedules the following frame and
    /// does not count a drop. Jumping across deadlines counts every skipped
    /// index.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] when the nanosecond product
    /// overflows or the deadline formula cannot name the due frame.
    pub fn begin_frame(&mut self, now_ns: u64) -> Result<FrameTicket, CompositorError> {
        let due = self.due_index(now_ns)?;
        let index = if due > self.next_index {
            due
        } else {
            self.next_index
        };
        let dropped_since_previous = index.saturating_sub(self.next_index);
        let deadline_ns = self
            .deadline_ns(index)
            .ok_or_else(|| validation("frame deadline overflow"))?;
        self.dropped = self.dropped.saturating_add(dropped_since_previous);
        self.next_index = index
            .checked_add(1)
            .ok_or_else(|| validation("frame index overflow"))?;
        Ok(FrameTicket {
            index,
            deadline_ns,
            dropped_since_previous,
        })
    }

    fn due_index(self, now_ns: u64) -> Result<u64, CompositorError> {
        let mut index = self.estimate_due(now_ns)?;
        let deadline = self
            .deadline_ns(index)
            .ok_or_else(|| validation("frame deadline overflow"))?;
        if deadline < now_ns {
            index = index
                .checked_add(1)
                .ok_or_else(|| validation("frame index overflow"))?;
        } else if index > 0 {
            let previous = self
                .deadline_ns(index - 1)
                .ok_or_else(|| validation("frame deadline overflow"))?;
            if previous >= now_ns {
                index -= 1;
            }
        }
        let deadline = self
            .deadline_ns(index)
            .ok_or_else(|| validation("frame deadline overflow"))?;
        if deadline < now_ns {
            return Err(validation("frame deadline arithmetic missed the due index"));
        }
        if index > 0 {
            let previous = self
                .deadline_ns(index - 1)
                .ok_or_else(|| validation("frame deadline overflow"))?;
            if previous >= now_ns {
                return Err(validation("frame deadline arithmetic missed the due index"));
            }
        }
        Ok(index)
    }

    fn estimate_due(self, now_ns: u64) -> Result<u64, CompositorError> {
        if now_ns <= self.origin_ns {
            return Ok(0);
        }
        let elapsed = now_ns - self.origin_ns;
        let hz = u64::from(self.target_hz);
        let numerator = elapsed
            .checked_mul(hz)
            .ok_or_else(|| validation("frame index overflow"))?;
        let mut index = numerator / 1_000_000_000;
        if numerator % 1_000_000_000 != 0 {
            index = index
                .checked_add(1)
                .ok_or_else(|| validation("frame index overflow"))?;
        }
        Ok(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_second_at_120_hz_is_exact_and_late_wakes_count_drops() -> Result<(), CompositorError> {
        let schedule = FrameSchedule::new(5, 120)?;
        assert_eq!(schedule.target_hz(), 120);
        let start = schedule
            .deadline_ns(0)
            .ok_or_else(|| validation("missing deadline"))?;
        assert_eq!(start, 5);
        let end = schedule
            .deadline_ns(120)
            .ok_or_else(|| validation("missing deadline"))?;
        assert_eq!(end - start, 1_000_000_000);
        let mut previous = start;
        let mut sum = 0_u64;
        for index in 1..=120 {
            let deadline = schedule
                .deadline_ns(index)
                .ok_or_else(|| validation("missing deadline"))?;
            let step = deadline - previous;
            assert!(
                step == 8_333_333 || step == 8_333_334,
                "120 Hz step {step} is not an integer nanosecond slice of 1/120 s"
            );
            sum += step;
            previous = deadline;
        }
        assert_eq!(sum, 1_000_000_000);

        let mut paced = FrameSchedule::new(0, 120)?;
        for index in 0..30 {
            let now = paced
                .deadline_ns(index)
                .ok_or_else(|| validation("missing deadline"))?;
            let ticket = paced.begin_frame(now)?;
            assert_eq!(ticket.index, index);
            assert_eq!(ticket.dropped_since_previous, 0);
        }
        assert_eq!(paced.dropped(), 0);

        let mut late = FrameSchedule::new(0, 120)?;
        let first = late.begin_frame(0)?;
        assert_eq!(first.index, 0);
        assert_eq!(first.dropped_since_previous, 0);
        let jumped = late.begin_frame(1_000_000_000)?;
        assert_eq!(jumped.index, 120);
        assert_eq!(jumped.dropped_since_previous, 119);
        assert_eq!(late.dropped(), 119);
        assert!(FrameSchedule::new(0, 0).is_err());
        assert!(FrameSchedule::new(0, 241).is_err());
        assert!(FrameSchedule::new(0, 120)?.begin_frame(u64::MAX).is_err());
        Ok(())
    }
}
