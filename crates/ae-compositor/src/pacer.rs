//! Display-paced frame scheduler with visibility, motion, and in-flight gating.
//!
//! Spec: Aux Engine SPEC §13 (display-locked scheduling up to 120–240 Hz,
//! zero redundant wakeups at idle, bounded in-flight frames, reduced-motion
//! preservation).

use crate::error::{CompositorError, validation};
use crate::schedule::{FrameSchedule, FrameTicket};

/// Maximum number of frames allowed in flight simultaneously.
///
/// Bounding in-flight work to `1..=2` prevents runaway CPU/GPU queueing when a
/// frame takes longer than one display interval.
pub const MAX_IN_FLIGHT_FRAMES: u8 = 2;

/// Visibility state of the presenting surface or tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PresentationVisibility {
    /// Surface is visible on screen and eligible to present.
    #[default]
    Visible,
    /// Tab is backgrounded in a multi-tab window.
    Hidden,
    /// Window is minimized to the dock / taskbar.
    Minimized,
    /// Window is completely occluded by other windows.
    Occluded,
}

impl PresentationVisibility {
    /// Whether this surface is currently visible to the user.
    #[must_use]
    pub const fn is_visible(self) -> bool {
        matches!(self, Self::Visible)
    }
}

/// User motion preference (`prefers-reduced-motion`).
///
/// Spec: Media Queries Level 5 §11.1 (`prefers-reduced-motion`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MotionPreference {
    /// Standard continuous animations.
    #[default]
    Full,
    /// Reduced motion: compositor animations snap to completion without
    /// suppressing final completion events.
    Reduced,
}

/// Pending visual damage accumulated since the last presented frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DamageKind {
    /// Surface matches the current scene; no composition or upload is needed.
    #[default]
    None,
    /// Only compositor-owned properties (transform, opacity, scroll, pinch)
    /// changed; retained layers can be recomposited without a main-thread paint.
    CompositorOnly,
    /// DOM, style, layout, or paint content changed; a content frame is needed.
    FullContent,
}

impl DamageKind {
    /// Combines two damage levels, keeping the stronger requirement.
    #[must_use]
    pub const fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::FullContent, _) | (_, Self::FullContent) => Self::FullContent,
            (Self::CompositorOnly, _) | (_, Self::CompositorOnly) => Self::CompositorOnly,
            (Self::None, Self::None) => Self::None,
        }
    }
}

/// Outcome of polling [`FramePacer::poll_frame`] at a timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameDecision {
    /// No pending damage and no active animation; caller should sleep and skip
    /// any surface upload.
    SkipIdle,
    /// Surface is not visible; zero frames are painted or uploaded.
    SkipHidden,
    /// In-flight frame budget is full; caller must wait for a completion before
    /// submitting another frame.
    DeferInFlight {
        /// Currently submitted frames awaiting completion.
        in_flight: u8,
        /// Configured upper bound.
        max_in_flight: u8,
    },
    /// Eligible compositor-only frame reusing retained layers.
    CompositeOnly {
        /// Scheduled display ticket.
        ticket: FrameTicket,
        /// Whether pixels changed and require a surface upload.
        upload_surface: bool,
    },
    /// Full content frame required (content change, restore, or fallback).
    FullFrame {
        /// Scheduled display ticket.
        ticket: FrameTicket,
    },
}

/// Honest accounting counters reported by [`FramePacer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PacerStats {
    /// Total frames scheduled (`FullFrame` + `CompositeOnly`).
    pub scheduled_frames: u64,
    /// Frames satisfied via the compositor-only fast path.
    pub compositor_only_frames: u64,
    /// Polls skipped because there was no visual damage or active animation.
    pub skipped_idle: u64,
    /// Polls skipped because the window/tab was hidden, minimized, or occluded.
    pub skipped_hidden: u64,
    /// Polls deferred because the in-flight frame budget was full.
    pub deferred_in_flight: u64,
    /// Surface uploads avoided when damage was empty.
    pub surface_uploads_skipped: u64,
}

/// Display-paced frame scheduler combining [`FrameSchedule`] with visibility,
/// reduced-motion, damage, and bounded in-flight frame gating.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FramePacer {
    schedule: FrameSchedule,
    max_in_flight: u8,
    in_flight: u8,
    visibility: PresentationVisibility,
    motion: MotionPreference,
    pending_damage: DamageKind,
    needs_restore_frame: bool,
    has_active_animation: bool,
    next_animation_end_ns: Option<u64>,
    stats: PacerStats,
}

impl FramePacer {
    /// Creates a new pacer aligned to `origin_ns` at `target_hz` (`1..=240`)
    /// with an in-flight bound (`1..=2`).
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] if `target_hz` is outside
    /// `1..=240` or `max_in_flight` is outside `1..=2`.
    pub fn new(origin_ns: u64, target_hz: u32, max_in_flight: u8) -> Result<Self, CompositorError> {
        if max_in_flight == 0 || max_in_flight > MAX_IN_FLIGHT_FRAMES {
            return Err(validation(format!(
                "max_in_flight must be 1..={MAX_IN_FLIGHT_FRAMES}"
            )));
        }
        let schedule = FrameSchedule::new(origin_ns, target_hz)?;
        Ok(Self {
            schedule,
            max_in_flight,
            in_flight: 0,
            visibility: PresentationVisibility::Visible,
            motion: MotionPreference::Full,
            pending_damage: DamageKind::None,
            needs_restore_frame: false,
            has_active_animation: false,
            next_animation_end_ns: None,
            stats: PacerStats::default(),
        })
    }

    /// Reconfigures the target display refresh rate (e.g. 60 Hz <-> 120 Hz `ProMotion`)
    /// anchored at `now_ns`.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] if `target_hz` is outside `1..=240`.
    pub fn set_target_hz(&mut self, now_ns: u64, target_hz: u32) -> Result<(), CompositorError> {
        if self.schedule.target_hz() == target_hz {
            return Ok(());
        }
        self.schedule = FrameSchedule::new(now_ns, target_hz)?;
        Ok(())
    }

    /// Configured target refresh rate in Hz.
    #[must_use]
    pub const fn target_hz(&self) -> u32 {
        self.schedule.target_hz()
    }

    /// Current visibility state.
    #[must_use]
    pub const fn visibility(&self) -> PresentationVisibility {
        self.visibility
    }

    /// Current motion preference.
    #[must_use]
    pub const fn motion_preference(&self) -> MotionPreference {
        self.motion
    }

    /// Number of currently in-flight frames.
    #[must_use]
    pub const fn in_flight(&self) -> u8 {
        self.in_flight
    }

    /// Configured in-flight frame cap.
    #[must_use]
    pub const fn max_in_flight(&self) -> u8 {
        self.max_in_flight
    }

    /// Pending visual damage level.
    #[must_use]
    pub const fn pending_damage(&self) -> DamageKind {
        self.pending_damage
    }

    /// Scheduler missed-deadline counter from the underlying [`FrameSchedule`].
    #[must_use]
    pub const fn dropped_deadlines(&self) -> u64 {
        self.schedule.dropped()
    }

    /// Honest accounting counters for diagnostics and tracing.
    #[must_use]
    pub const fn stats(&self) -> PacerStats {
        self.stats
    }

    /// Updates surface visibility. Transitioning from any non-visible state
    /// back to [`PresentationVisibility::Visible`] schedules an immediate
    /// restore frame so the user never sees a stale surface.
    pub fn set_visibility(&mut self, visibility: PresentationVisibility) {
        let was_visible = self.visibility.is_visible();
        self.visibility = visibility;
        if !was_visible && visibility.is_visible() {
            self.needs_restore_frame = true;
            self.pending_damage = self.pending_damage.merge(DamageKind::CompositorOnly);
        }
    }

    /// Updates user reduced-motion preference.
    pub const fn set_motion_preference(&mut self, motion: MotionPreference) {
        self.motion = motion;
    }

    /// Records new visual damage since the previous present.
    pub const fn mark_damage(&mut self, damage: DamageKind) {
        self.pending_damage = self.pending_damage.merge(damage);
    }

    /// Updates active compositor animation state.
    ///
    /// `next_end_ns` should be the earliest finite completion deadline (if any)
    /// so hidden surfaces can sleep until completion and still emit final
    /// `animationend` events without painting hidden frames.
    pub const fn set_active_animation(&mut self, active: bool, next_end_ns: Option<u64>) {
        self.has_active_animation = active;
        self.next_animation_end_ns = if active { next_end_ns } else { None };
    }

    /// Marks one in-flight frame as completed by the presentation backend.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] if no frame is currently in flight.
    pub fn complete_frame(&mut self) -> Result<(), CompositorError> {
        if self.in_flight == 0 {
            return Err(validation("cannot complete frame when none is in flight"));
        }
        self.in_flight -= 1;
        Ok(())
    }

    /// Returns the next absolute nanosecond timestamp when the shell should wake
    /// to either present a visible frame or settle a finite hidden animation.
    ///
    /// Returns `None` when completely idle (zero polling, zero timer wakeups).
    #[must_use]
    pub fn next_wake_ns(&self, now_ns: u64) -> Option<u64> {
        if !self.visibility.is_visible() {
            // Hidden/minimized surfaces never wake for visual frames, but still
            // wake once at a finite animation's completion deadline so final
            // animation events are preserved.
            return self.next_animation_end_ns;
        }
        if self.in_flight >= self.max_in_flight {
            return None;
        }
        let needs_frame = self.needs_restore_frame
            || self.pending_damage != DamageKind::None
            || self.has_active_animation;
        if !needs_frame {
            return None;
        }
        if self.needs_restore_frame {
            return Some(now_ns);
        }
        let mut probe = self.schedule;
        probe
            .begin_frame(now_ns)
            .ok()
            .map(|ticket| ticket.deadline_ns)
    }

    /// Decides whether a frame should be presented at `now_ns`.
    ///
    /// When a frame is scheduled (`CompositeOnly` or `FullFrame`), `in_flight`
    /// is incremented and pending damage is cleared; the caller must call
    /// [`Self::complete_frame`] once the frame finishes presenting.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] if the frame schedule overflows.
    pub fn poll_frame(&mut self, now_ns: u64) -> Result<FrameDecision, CompositorError> {
        if !self.visibility.is_visible() {
            self.stats.skipped_hidden = self.stats.skipped_hidden.saturating_add(1);
            self.stats.surface_uploads_skipped =
                self.stats.surface_uploads_skipped.saturating_add(1);
            return Ok(FrameDecision::SkipHidden);
        }
        if self.in_flight >= self.max_in_flight {
            self.stats.deferred_in_flight = self.stats.deferred_in_flight.saturating_add(1);
            return Ok(FrameDecision::DeferInFlight {
                in_flight: self.in_flight,
                max_in_flight: self.max_in_flight,
            });
        }
        let has_work = self.needs_restore_frame
            || self.pending_damage != DamageKind::None
            || self.has_active_animation;
        if !has_work {
            self.stats.skipped_idle = self.stats.skipped_idle.saturating_add(1);
            self.stats.surface_uploads_skipped =
                self.stats.surface_uploads_skipped.saturating_add(1);
            return Ok(FrameDecision::SkipIdle);
        }

        let ticket = self.schedule.begin_frame(now_ns)?;
        self.in_flight += 1;
        self.stats.scheduled_frames = self.stats.scheduled_frames.saturating_add(1);

        let damage = self.pending_damage;
        let restore = self.needs_restore_frame;
        self.pending_damage = DamageKind::None;
        self.needs_restore_frame = false;

        if damage == DamageKind::FullContent {
            Ok(FrameDecision::FullFrame { ticket })
        } else {
            self.stats.compositor_only_frames = self.stats.compositor_only_frames.saturating_add(1);
            let upload_surface =
                restore || damage == DamageKind::CompositorOnly || self.has_active_animation;
            if !upload_surface {
                self.stats.surface_uploads_skipped =
                    self.stats.surface_uploads_skipped.saturating_add(1);
            }
            Ok(FrameDecision::CompositeOnly {
                ticket,
                upload_surface,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_pacer_skips_frames_and_returns_no_wake_deadline() -> Result<(), CompositorError> {
        let mut pacer = FramePacer::new(0, 60, 2)?;
        assert_eq!(pacer.next_wake_ns(0), None);
        assert_eq!(pacer.poll_frame(0)?, FrameDecision::SkipIdle);
        assert_eq!(pacer.in_flight(), 0);
        assert_eq!(pacer.stats().skipped_idle, 1);
        assert_eq!(pacer.stats().surface_uploads_skipped, 1);
        Ok(())
    }

    #[test]
    fn hidden_and_minimized_surfaces_skip_paints_and_restore_immediately()
    -> Result<(), CompositorError> {
        let mut pacer = FramePacer::new(0, 120, 2)?;
        pacer.mark_damage(DamageKind::FullContent);
        pacer.set_active_animation(true, Some(500_000_000));
        pacer.set_visibility(PresentationVisibility::Minimized);

        // Hidden/minimized sleeps until finite animation end (never 120 Hz) and paints 0 frames.
        assert_eq!(pacer.next_wake_ns(10_000_000), Some(500_000_000));
        assert_eq!(pacer.poll_frame(10_000_000)?, FrameDecision::SkipHidden);
        assert_eq!(pacer.in_flight(), 0);
        assert_eq!(pacer.stats().skipped_hidden, 1);

        // Restoring visibility schedules an immediate first visible frame.
        pacer.set_visibility(PresentationVisibility::Visible);
        assert_eq!(pacer.next_wake_ns(20_000_000), Some(20_000_000));
        let decision = pacer.poll_frame(20_000_000)?;
        assert!(matches!(decision, FrameDecision::FullFrame { .. }));
        assert_eq!(pacer.in_flight(), 1);
        pacer.complete_frame()?;
        assert_eq!(pacer.in_flight(), 0);
        Ok(())
    }

    #[test]
    fn in_flight_bound_defers_extra_frames_until_completion() -> Result<(), CompositorError> {
        let mut pacer = FramePacer::new(0, 60, 2)?;
        pacer.set_active_animation(true, None);

        assert!(matches!(
            pacer.poll_frame(0)?,
            FrameDecision::CompositeOnly {
                upload_surface: true,
                ..
            }
        ));
        assert!(matches!(
            pacer.poll_frame(16_666_667)?,
            FrameDecision::CompositeOnly {
                upload_surface: true,
                ..
            }
        ));
        assert_eq!(pacer.next_wake_ns(33_333_334), None);
        assert_eq!(
            pacer.poll_frame(33_333_334)?,
            FrameDecision::DeferInFlight {
                in_flight: 2,
                max_in_flight: 2,
            }
        );
        assert_eq!(pacer.stats().deferred_in_flight, 1);

        pacer.complete_frame()?;
        assert!(pacer.next_wake_ns(33_333_334).is_some());
        assert!(matches!(
            pacer.poll_frame(33_333_334)?,
            FrameDecision::CompositeOnly { .. }
        ));
        pacer.complete_frame()?;
        pacer.complete_frame()?;
        assert!(pacer.complete_frame().is_err());
        Ok(())
    }

    #[test]
    fn rejects_invalid_in_flight_bounds_and_supports_hz_switch() -> Result<(), CompositorError> {
        assert!(FramePacer::new(0, 60, 0).is_err());
        assert!(FramePacer::new(0, 60, 3).is_err());
        let mut pacer = FramePacer::new(0, 60, 1)?;
        assert_eq!(pacer.target_hz(), 60);
        pacer.set_target_hz(1_000_000, 120)?;
        assert_eq!(pacer.target_hz(), 120);
        pacer.mark_damage(DamageKind::CompositorOnly);
        let wake = pacer.next_wake_ns(1_000_000);
        assert_eq!(wake, Some(1_000_000));
        Ok(())
    }
}
