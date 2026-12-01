//! Monotonic animation clock for compositor-driven scalars.
//!
//! Spec: Aux Engine SPEC §13 (transform, opacity, and scroll-driven animations
//! run off the main thread). Sampling is linear. Web Animations timing functions
//! are absent.

use crate::error::{CompositorError, validation};

/// Timeline whose origin is an absolute nanosecond timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnimationClock {
    origin_ns: u64,
}

/// Linear scalar tracked by an [`AnimationClock`].
///
/// `start_ns` is relative to the clock origin. Samples before the start return
/// `from`. Samples at or after the end return `to`. A zero duration snaps to
/// `to` once the start has been reached.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScalarAnimation {
    /// Start offset from the clock origin, in nanoseconds.
    pub start_ns: u64,
    /// Duration in nanoseconds.
    pub duration_ns: u64,
    /// Value at the start.
    pub from: f32,
    /// Value at the end.
    pub to: f32,
}

impl AnimationClock {
    /// Clock whose elapsed time is zero at `origin_ns`.
    #[must_use]
    pub const fn new(origin_ns: u64) -> Self {
        Self { origin_ns }
    }

    /// Nanoseconds since the origin.
    ///
    /// `None` when `now_ns` is before the origin. That is a normal answer, not
    /// a dropped frame.
    #[must_use]
    pub const fn elapsed_ns(self, now_ns: u64) -> Option<u64> {
        now_ns.checked_sub(self.origin_ns)
    }

    /// Samples `animation` at `now_ns`.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] when `now_ns` is before the
    /// origin, a value is non-finite, or the elapsed time or duration exceeds
    /// the exact integer range of `f64` (`2^53` nanoseconds).
    pub fn sample(&self, now_ns: u64, animation: ScalarAnimation) -> Result<f32, CompositorError> {
        if !animation.from.is_finite() || !animation.to.is_finite() {
            return Err(validation("animation values must be finite"));
        }
        let Some(elapsed) = self.elapsed_ns(now_ns) else {
            return Err(validation("timestamp is before the animation clock origin"));
        };
        if elapsed < animation.start_ns {
            return Ok(animation.from);
        }
        let local = elapsed - animation.start_ns;
        if animation.duration_ns == 0 || local >= animation.duration_ns {
            return Ok(animation.to);
        }
        lerp(animation.from, animation.to, local, animation.duration_ns)
    }
}

/// Integers up to `2^53` are exact in `f64`. Longer durations are rejected
/// instead of sampling a rounded timestamp.
const EXACT_F64_INT: u64 = 1 << 53;

fn lerp(from: f32, to: f32, elapsed: u64, duration: u64) -> Result<f32, CompositorError> {
    if elapsed > EXACT_F64_INT || duration > EXACT_F64_INT {
        return Err(validation(
            "animation sample exceeds the exact f64 integer range",
        ));
    }
    let t = exact_u64_to_f64(elapsed) / exact_u64_to_f64(duration);
    let value = f64::from(from) + (f64::from(to) - f64::from(from)) * t;
    if !value.is_finite() {
        return Err(validation("animation sample is non-finite"));
    }
    Ok(f64_to_f32(value))
}

#[allow(clippy::cast_precision_loss)]
fn exact_u64_to_f64(value: u64) -> f64 {
    value as f64
}

#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
fn f64_to_f32(value: f64) -> f32 {
    value as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(left: f32, right: f32) -> bool {
        (left - right).abs() < 0.001
    }

    #[test]
    fn samples_linearly_between_endpoints() -> Result<(), CompositorError> {
        let clock = AnimationClock::new(1_000);
        let animation = ScalarAnimation {
            start_ns: 0,
            duration_ns: 1_000,
            from: 0.0,
            to: 10.0,
        };
        assert!(close(clock.sample(1_000, animation)?, 0.0));
        assert!(close(clock.sample(1_500, animation)?, 5.0));
        assert!(close(clock.sample(2_000, animation)?, 10.0));
        assert!(close(clock.sample(3_000, animation)?, 10.0));
        let held = ScalarAnimation {
            start_ns: 100,
            duration_ns: 0,
            from: 1.0,
            to: 4.0,
        };
        assert!(close(clock.sample(1_050, held)?, 1.0));
        assert!(close(clock.sample(1_100, held)?, 4.0));
        assert!(clock.sample(999, animation).is_err());
        Ok(())
    }
}
