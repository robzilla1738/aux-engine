//! Web Audio `AudioParam` automation timeline.
//!
//! Spec: W3C Web Audio API §1.6 (`AudioParam`), §1.6.1 (computed value), and
//! §1.6.2 (automation methods). Events are stored sorted by their nominal
//! time; values are a-rate by default and can be set to k-rate, in which case
//! the value is sampled once at the start of each 128-frame render quantum.

use crate::AudioError;

/// Whether a parameter is sampled per frame or once per render quantum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutomationRate {
    /// Audio-rate: evaluated at every sample frame.
    ARate,
    /// Control-rate: evaluated at the first frame of each 128-frame quantum.
    KRate,
}

/// One scheduled `AudioParam` automation event.
#[derive(Debug, Clone, PartialEq)]
pub enum ParamEvent {
    /// `setValueAtTime`.
    SetValue {
        /// Event time in seconds.
        time: f64,
        /// New value.
        value: f32,
    },
    /// `linearRampToValueAtTime`.
    LinearRamp {
        /// Ramp end time in seconds.
        end_time: f64,
        /// Value reached at `end_time`.
        value: f32,
    },
    /// `exponentialRampToValueAtTime`.
    ExponentialRamp {
        /// Ramp end time in seconds.
        end_time: f64,
        /// Value reached at `end_time`; same sign as the ramp start.
        value: f32,
    },
    /// `setTargetAtTime`.
    SetTarget {
        /// Time the exponential approach starts.
        start_time: f64,
        /// Target value.
        target: f32,
        /// Exponential time constant in seconds.
        time_constant: f64,
    },
    /// `setValueCurveAtTime`.
    SetValueCurve {
        /// Curve start time in seconds.
        start_time: f64,
        /// Total curve duration in seconds.
        duration: f64,
        /// At least two finite sample points spanning the curve.
        curve: Vec<f32>,
    },
}

impl ParamEvent {
    /// Nominal start time of the event and the start of its blocking interval.
    fn start_time(&self) -> f64 {
        match self {
            Self::SetValue { time, .. } => *time,
            Self::LinearRamp { end_time, .. } | Self::ExponentialRamp { end_time, .. } => *end_time,
            Self::SetTarget { start_time, .. } | Self::SetValueCurve { start_time, .. } => {
                *start_time
            }
        }
    }

    fn value_finite(&self) -> bool {
        match self {
            Self::SetValue { value, .. }
            | Self::LinearRamp { value, .. }
            | Self::ExponentialRamp { value, .. } => value.is_finite(),
            Self::SetTarget {
                target,
                time_constant,
                ..
            } => target.is_finite() && time_constant.is_finite() && *time_constant > 0.0,
            Self::SetValueCurve { curve, .. } => {
                curve.len() >= 2 && curve.iter().all(|value| value.is_finite())
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum State {
    Constant {
        time: f64,
        value: f64,
    },
    Target {
        start: f64,
        start_value: f64,
        target: f64,
        time_constant: f64,
    },
}

/// Scalar `AudioParam` with its intrinsic value and automation timeline.
#[derive(Debug, Clone)]
pub struct AudioParam {
    intrinsic: f32,
    min_value: f32,
    max_value: f32,
    rate: AutomationRate,
    events: Vec<ParamEvent>,
}

impl AudioParam {
    /// Creates a parameter with `default` clamped to `min_value..=max_value`.
    ///
    /// # Errors
    /// Returns [`AudioError::NonFinite`] for non-finite values and
    /// [`AudioError::Param`] when `min_value > max_value`.
    pub fn new(default: f32, min_value: f32, max_value: f32) -> Result<Self, AudioError> {
        if !default.is_finite() || !min_value.is_finite() || !max_value.is_finite() {
            return Err(AudioError::NonFinite);
        }
        if min_value > max_value {
            return Err(AudioError::Param);
        }
        Ok(Self {
            intrinsic: default.clamp(min_value, max_value),
            min_value,
            max_value,
            rate: AutomationRate::ARate,
            events: Vec::new(),
        })
    }

    /// Current intrinsic value (before automation).
    #[must_use]
    pub const fn value(&self) -> f32 {
        self.intrinsic
    }

    /// Lower nominal bound applied to computed values.
    #[must_use]
    pub const fn min_value(&self) -> f32 {
        self.min_value
    }

    /// Upper nominal bound applied to computed values.
    #[must_use]
    pub const fn max_value(&self) -> f32 {
        self.max_value
    }

    /// Automation rate of this parameter.
    #[must_use]
    pub const fn automation_rate(&self) -> AutomationRate {
        self.rate
    }

    /// Sets the automation rate.
    pub fn set_automation_rate(&mut self, rate: AutomationRate) {
        self.rate = rate;
    }

    /// Sets the intrinsic value, clamped to the nominal range.
    ///
    /// # Errors
    /// Returns [`AudioError::NonFinite`] when `value` is NaN or infinite.
    pub fn set_value(&mut self, value: f32) -> Result<(), AudioError> {
        if !value.is_finite() {
            return Err(AudioError::NonFinite);
        }
        self.intrinsic = value.clamp(self.min_value, self.max_value);
        Ok(())
    }

    /// Scheduled events in chronological order.
    #[must_use]
    pub fn events(&self) -> &[ParamEvent] {
        &self.events
    }

    /// Schedules `setValueAtTime(value, time)`.
    ///
    /// # Errors
    /// Returns [`AudioError::Time`], [`AudioError::NonFinite`], or
    /// [`AudioError::Overlap`] when an event already occupies `time`.
    pub fn set_value_at_time(&mut self, value: f32, time: f64) -> Result<(), AudioError> {
        self.insert(ParamEvent::SetValue { time, value }, time, None)
    }

    /// Schedules `linearRampToValueAtTime(value, end_time)`.
    ///
    /// # Errors
    /// Returns [`AudioError::Time`], [`AudioError::NonFinite`], or
    /// [`AudioError::Overlap`] when the ramp cannot follow the previous event.
    pub fn linear_ramp_to_value_at_time(
        &mut self,
        value: f32,
        end_time: f64,
    ) -> Result<(), AudioError> {
        validate_ramp(value, end_time)?;
        self.insert(ParamEvent::LinearRamp { end_time, value }, end_time, None)
    }

    /// Schedules `exponentialRampToValueAtTime(value, end_time)`.
    ///
    /// Spec: Web Audio API §1.6.2.4 requires the ramp start and end values to
    /// be non-zero with the same sign.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::linear_ramp_to_value_at_time`] plus
    /// [`AudioError::Param`] for an invalid exponential start or end value.
    pub fn exponential_ramp_to_value_at_time(
        &mut self,
        value: f32,
        end_time: f64,
    ) -> Result<(), AudioError> {
        validate_ramp(value, end_time)?;
        let (_, start_value) = self.ramp_anchor(end_time);
        let target = f64::from(value);
        if start_value == 0.0
            || target == 0.0
            || start_value.is_sign_positive() != target.is_sign_positive()
            || !start_value.is_finite()
        {
            return Err(AudioError::Param);
        }
        self.insert(
            ParamEvent::ExponentialRamp { end_time, value },
            end_time,
            None,
        )
    }

    /// Schedules `setTargetAtTime(target, start_time, time_constant)`.
    ///
    /// # Errors
    /// Returns [`AudioError::Time`], [`AudioError::NonFinite`], or
    /// [`AudioError::Param`] when `time_constant <= 0` or `target` is not
    /// finite, and [`AudioError::Overlap`] for a duplicate time.
    pub fn set_target_at_time(
        &mut self,
        target: f32,
        start_time: f64,
        time_constant: f64,
    ) -> Result<(), AudioError> {
        if !start_time.is_finite() || start_time < 0.0 {
            return Err(AudioError::Time);
        }
        if !target.is_finite() || !time_constant.is_finite() || time_constant <= 0.0 {
            return Err(AudioError::Param);
        }
        self.insert(
            ParamEvent::SetTarget {
                start_time,
                target,
                time_constant,
            },
            start_time,
            None,
        )
    }

    /// Schedules `setValueCurveAtTime(curve, start_time, duration)`.
    ///
    /// # Errors
    /// Returns [`AudioError::Time`] or [`AudioError::Param`] for an empty,
    /// short, or non-finite curve or non-positive duration, and
    /// [`AudioError::Overlap`] when another event intersects the curve.
    pub fn set_value_curve_at_time(
        &mut self,
        curve: &[f32],
        start_time: f64,
        duration: f64,
    ) -> Result<(), AudioError> {
        if !start_time.is_finite() || start_time < 0.0 {
            return Err(AudioError::Time);
        }
        if !duration.is_finite()
            || duration <= 0.0
            || curve.len() < 2
            || curve.iter().any(|value| !value.is_finite())
        {
            return Err(AudioError::Param);
        }
        let event = ParamEvent::SetValueCurve {
            start_time,
            duration,
            curve: curve.to_vec(),
        };
        self.insert(event, start_time, Some(duration))
    }

    /// Removes every event whose nominal time is at or after `cancel_time`.
    ///
    /// # Errors
    /// Returns [`AudioError::Time`] when `cancel_time` is negative or not finite.
    pub fn cancel_scheduled_values(&mut self, cancel_time: f64) -> Result<(), AudioError> {
        if !cancel_time.is_finite() || cancel_time < 0.0 {
            return Err(AudioError::Time);
        }
        self.events.retain(|event| event.start_time() < cancel_time);
        Ok(())
    }

    /// Computed parameter value at `time`, clamped to the nominal range.
    #[must_use]
    pub fn value_at(&self, time: f64) -> f32 {
        self.clamp_value(self.raw_value_at(time))
    }

    /// Computes `len` values starting at absolute frame `start_frame`.
    ///
    /// K-rate parameters evaluate once at `start_frame` and repeat that value
    /// for the block; a-rate parameters evaluate at each frame's timestamp.
    #[must_use]
    pub fn render_block(&self, start_frame: usize, len: usize, sample_rate: u32) -> Vec<f32> {
        let rate = f64::from(sample_rate.max(1));
        let start_time = frames_to_seconds(start_frame, rate);
        match self.rate {
            AutomationRate::KRate => {
                let value = self.value_at(start_time);
                vec![value; len]
            }
            AutomationRate::ARate => (0..len)
                .map(|offset| {
                    let time = frames_to_seconds(start_frame.saturating_add(offset), rate);
                    self.value_at(time)
                })
                .collect(),
        }
    }

    fn raw_value_at(&self, time: f64) -> f64 {
        let mut state = State::Constant {
            time: 0.0,
            value: f64::from(self.intrinsic),
        };
        for event in &self.events {
            match event {
                ParamEvent::SetValue {
                    time: event_time,
                    value,
                } => {
                    if time < *event_time {
                        return eval_state(state, time);
                    }
                    state = State::Constant {
                        time: *event_time,
                        value: f64::from(*value),
                    };
                }
                ParamEvent::LinearRamp { end_time, value } => {
                    let target = f64::from(*value);
                    let (start_time, start_value) = event_anchor(state);
                    if time <= *end_time {
                        if time <= start_time {
                            return eval_state(state, time);
                        }
                        if *end_time <= start_time {
                            return target;
                        }
                        let frac = (time - start_time) / (*end_time - start_time);
                        return start_value + (target - start_value) * frac;
                    }
                    state = State::Constant {
                        time: *end_time,
                        value: target,
                    };
                }
                ParamEvent::ExponentialRamp { end_time, value } => {
                    let target = f64::from(*value);
                    let (start_time, start_value) = event_anchor(state);
                    if time <= *end_time {
                        if time <= start_time {
                            return eval_state(state, time);
                        }
                        if *end_time <= start_time || start_value == 0.0 {
                            return target;
                        }
                        let frac = (time - start_time) / (*end_time - start_time);
                        return start_value * (target / start_value).powf(frac);
                    }
                    state = State::Constant {
                        time: *end_time,
                        value: target,
                    };
                }
                ParamEvent::SetTarget {
                    start_time,
                    target,
                    time_constant,
                } => {
                    if time < *start_time {
                        return eval_state(state, time);
                    }
                    let start_value = eval_state(state, *start_time);
                    state = State::Target {
                        start: *start_time,
                        start_value,
                        target: f64::from(*target),
                        time_constant: *time_constant,
                    };
                }
                ParamEvent::SetValueCurve {
                    start_time,
                    duration,
                    curve,
                } => {
                    let end_time = start_time + duration;
                    if time < *start_time {
                        return eval_state(state, time);
                    }
                    if time <= end_time {
                        return eval_curve(curve, *start_time, *duration, time);
                    }
                    let last = curve.last().copied().unwrap_or(0.0);
                    state = State::Constant {
                        time: end_time,
                        value: f64::from(last),
                    };
                }
            }
        }
        eval_state(state, time)
    }

    fn clamp_value(&self, value: f64) -> f32 {
        let bounded = if value.is_nan() {
            f64::from(self.intrinsic)
        } else if value > f64::from(self.max_value) {
            f64::from(self.max_value)
        } else if value < f64::from(self.min_value) {
            f64::from(self.min_value)
        } else {
            value
        };
        #[allow(clippy::cast_possible_truncation)]
        let value = bounded as f32;
        value.clamp(self.min_value, self.max_value)
    }

    fn ramp_anchor(&self, end_time: f64) -> (f64, f64) {
        let mut state = State::Constant {
            time: 0.0,
            value: f64::from(self.intrinsic),
        };
        for event in &self.events {
            if event.start_time() >= end_time {
                break;
            }
            match event {
                ParamEvent::SetValue { time, value } => {
                    state = State::Constant {
                        time: *time,
                        value: f64::from(*value),
                    };
                }
                ParamEvent::LinearRamp { end_time: t, value }
                | ParamEvent::ExponentialRamp { end_time: t, value } => {
                    state = State::Constant {
                        time: *t,
                        value: f64::from(*value),
                    };
                }
                ParamEvent::SetTarget {
                    start_time,
                    target,
                    time_constant,
                } => {
                    let start_value = eval_state(state, *start_time);
                    state = State::Target {
                        start: *start_time,
                        start_value,
                        target: f64::from(*target),
                        time_constant: *time_constant,
                    };
                }
                ParamEvent::SetValueCurve {
                    start_time,
                    duration,
                    curve,
                } => {
                    let end = start_time + duration;
                    let last = curve.last().copied().unwrap_or(0.0);
                    state = State::Constant {
                        time: end,
                        value: f64::from(last),
                    };
                }
            }
        }
        event_anchor(state)
    }

    fn event_at(&self, time: f64) -> bool {
        self.events
            .iter()
            .any(|event| event.start_time().to_bits() == time.to_bits())
    }

    fn inside_curve(&self, time: f64, include_end: bool) -> bool {
        self.events.iter().any(|event| match event {
            ParamEvent::SetValueCurve {
                start_time,
                duration,
                ..
            } => {
                let end = start_time + duration;
                if include_end {
                    *start_time <= time && time <= end
                } else {
                    *start_time <= time && time < end
                }
            }
            _ => false,
        })
    }

    fn curve_overlaps(&self, start: f64, duration: f64) -> bool {
        let end = start + duration;
        self.events.iter().any(|event| {
            if let ParamEvent::SetValueCurve {
                start_time,
                duration: existing_duration,
                ..
            } = event
            {
                let existing_end = start_time + existing_duration;
                start <= existing_end && *start_time <= end
            } else {
                let time = event.start_time();
                start <= time && time <= end
            }
        })
    }

    fn previous_event_time(&self, end_time: f64) -> Option<f64> {
        self.events
            .iter()
            .map(ParamEvent::start_time)
            .filter(|time| *time < end_time)
            .max_by(f64::total_cmp)
    }

    fn insert(
        &mut self,
        event: ParamEvent,
        start: f64,
        duration: Option<f64>,
    ) -> Result<(), AudioError> {
        if !start.is_finite() || start < 0.0 {
            return Err(AudioError::Time);
        }
        if !event.value_finite() {
            return Err(AudioError::Param);
        }
        if duration.is_none() && self.inside_curve(start, true) {
            return Err(AudioError::Overlap);
        }
        if let Some(duration) = duration {
            if self.curve_overlaps(start, duration) {
                return Err(AudioError::Overlap);
            }
        } else if self.event_at(start) {
            return Err(AudioError::Overlap);
        }
        if matches!(
            event,
            ParamEvent::LinearRamp { .. } | ParamEvent::ExponentialRamp { .. }
        ) && self
            .previous_event_time(start)
            .is_some_and(|previous| previous >= start)
        {
            return Err(AudioError::Overlap);
        }
        let order = start;
        let index = self
            .events
            .iter()
            .position(|existing| existing.start_time() > order)
            .unwrap_or(self.events.len());
        self.events.insert(index, event);
        Ok(())
    }
}

fn validate_ramp(value: f32, end_time: f64) -> Result<(), AudioError> {
    if !end_time.is_finite() || end_time < 0.0 {
        return Err(AudioError::Time);
    }
    if !value.is_finite() {
        return Err(AudioError::NonFinite);
    }
    Ok(())
}

fn eval_state(state: State, time: f64) -> f64 {
    match state {
        State::Constant { value, .. } => value,
        State::Target {
            start,
            start_value,
            target,
            time_constant,
        } => {
            let elapsed = (time - start).max(0.0);
            target + (start_value - target) * (-elapsed / time_constant).exp()
        }
    }
}

fn event_anchor(state: State) -> (f64, f64) {
    match state {
        State::Constant { time, value } => (time, value),
        State::Target {
            start, start_value, ..
        } => (start, start_value),
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
fn eval_curve(curve: &[f32], start_time: f64, duration: f64, time: f64) -> f64 {
    if curve.is_empty() {
        return 0.0;
    }
    if curve.len() == 1 {
        return f64::from(curve[0]);
    }
    let position = ((time - start_time) / duration).clamp(0.0, 1.0);
    let scaled = position * (curve.len() - 1) as f64;
    let lower = scaled.floor() as usize;
    let upper = scaled.ceil() as usize;
    let low = f64::from(curve[lower.min(curve.len() - 1)]);
    let high = f64::from(curve[upper.min(curve.len() - 1)]);
    low + (high - low) * (scaled - lower as f64)
}

#[allow(clippy::cast_precision_loss)]
fn frames_to_seconds(frame: usize, sample_rate: f64) -> f64 {
    frame as f64 / sample_rate
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(actual: f32, expected: f32, tolerance: f32) -> bool {
        (actual - expected).abs() <= tolerance
    }

    #[test]
    fn linear_and_exponential_ramps_interpolate() -> Result<(), AudioError> {
        let mut param = AudioParam::new(0.0, -10.0, 10.0)?;
        param.set_value_at_time(0.0, 0.0)?;
        param.linear_ramp_to_value_at_time(2.0, 2.0)?;
        assert!(close(param.value_at(1.0), 1.0, 1e-6));
        assert!(close(param.value_at(2.0), 2.0, 1e-6));
        assert!(close(param.value_at(3.0), 2.0, 1e-6));

        let mut exponential = AudioParam::new(1.0, 0.0, 10.0)?;
        exponential.set_value_at_time(1.0, 0.0)?;
        exponential.exponential_ramp_to_value_at_time(4.0, 1.0)?;
        assert!(close(exponential.value_at(0.5), 2.0, 1e-6));
        assert!(close(exponential.value_at(1.0), 4.0, 1e-6));

        let mut zero = AudioParam::new(0.0, -10.0, 10.0)?;
        assert_eq!(
            zero.exponential_ramp_to_value_at_time(1.0, 1.0),
            Err(AudioError::Param)
        );
        Ok(())
    }

    #[test]
    fn set_target_approaches_target_exponentially() -> Result<(), AudioError> {
        let mut param = AudioParam::new(1.0, 0.0, 10.0)?;
        param.set_target_at_time(0.0, 0.0, 1.0)?;
        assert!(close(param.value_at(0.0), 1.0, 1e-6));
        assert!(close(param.value_at(1.0), (-1.0_f32).exp(), 1e-5));
        assert_eq!(
            param.set_target_at_time(0.0, 1.0, 0.0),
            Err(AudioError::Param)
        );
        Ok(())
    }

    #[test]
    fn value_curve_interpolates_and_holds_last_value() -> Result<(), AudioError> {
        let mut param = AudioParam::new(0.0, -1.0, 1.0)?;
        param.set_value_curve_at_time(&[0.0, 1.0, 0.0], 1.0, 2.0)?;
        assert!(close(param.value_at(0.5), 0.0, 1e-6));
        assert!(close(param.value_at(1.5), 0.5, 1e-6));
        assert!(close(param.value_at(2.0), 1.0, 1e-6));
        assert!(close(param.value_at(2.5), 0.5, 1e-6));
        assert!(close(param.value_at(4.0), 0.0, 1e-6));
        assert_eq!(param.set_value_at_time(0.5, 2.0), Err(AudioError::Overlap));
        assert_eq!(
            param.set_value_curve_at_time(&[0.0, 1.0], 3.0, 1.0),
            Err(AudioError::Overlap)
        );
        assert_eq!(
            param.set_value_curve_at_time(&[0.0], 5.0, 1.0),
            Err(AudioError::Param)
        );
        Ok(())
    }

    #[test]
    fn cancel_removes_later_events_and_clamping_applies() -> Result<(), AudioError> {
        let mut param = AudioParam::new(0.0, -1.0, 1.0)?;
        param.set_value_at_time(0.5, 0.25)?;
        param.set_value_at_time(0.75, 1.0)?;
        param.cancel_scheduled_values(0.5)?;
        assert_eq!(param.events().len(), 1);
        assert!(close(param.value_at(2.0), 0.5, 1e-6));
        assert!(close(param.value_at(0.0), 0.0, 1e-6));
        assert!(close(param.value_at(0.25), 0.5, 1e-6));

        let mut clamped = AudioParam::new(0.0, -1.0, 1.0)?;
        clamped.set_value(5.0)?;
        assert_eq!(clamped.value(), 1.0);
        assert_eq!(clamped.set_value(f32::NAN), Err(AudioError::NonFinite));
        clamped.set_value_at_time(2.0, 0.0)?;
        assert!(close(clamped.value_at(0.0), 1.0, 1e-6));
        assert_eq!(
            clamped.set_value_at_time(0.0, 0.0),
            Err(AudioError::Overlap)
        );
        assert_eq!(clamped.set_value_at_time(0.0, -1.0), Err(AudioError::Time));
        Ok(())
    }

    #[test]
    fn k_rate_holds_one_value_per_render_block() -> Result<(), AudioError> {
        let mut param = AudioParam::new(0.0, 0.0, 1.0)?;
        param.set_value_at_time(0.0, 0.0)?;
        param.linear_ramp_to_value_at_time(1.0, 1.0)?;
        let audio_rate = param.render_block(32, 4, 128);
        assert!(close(audio_rate[0], 0.25, 1e-6));
        assert!(close(audio_rate[3], 35.0 / 128.0, 1e-6));
        param.set_automation_rate(AutomationRate::KRate);
        let control_rate = param.render_block(32, 4, 128);
        assert!(control_rate.iter().all(|&value| close(value, 0.25, 1e-6)));
        Ok(())
    }

    #[test]
    fn rejects_overlapping_and_invalid_schedules() -> Result<(), AudioError> {
        let mut param = AudioParam::new(1.0, 0.0, 10.0)?;
        param.set_value_at_time(1.0, 1.0)?;
        assert_eq!(param.set_value_at_time(2.0, 1.0), Err(AudioError::Overlap));
        assert_eq!(
            param.linear_ramp_to_value_at_time(2.0, 1.0),
            Err(AudioError::Overlap)
        );
        assert_eq!(
            param.linear_ramp_to_value_at_time(f32::INFINITY, 2.0),
            Err(AudioError::NonFinite)
        );
        assert_eq!(
            param.linear_ramp_to_value_at_time(1.0, f64::NAN),
            Err(AudioError::Time)
        );
        assert_eq!(param.set_value_at_time(1.0, -1.0), Err(AudioError::Time));
        Ok(())
    }
}
