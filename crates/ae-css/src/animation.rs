//! CSS Animations value model: the `animation-*` longhands, the `animation` shorthand,
//! easing functions, and `@keyframes` selectors/names.
//!
//! Spec: W3C CSS Animations Level 1 §3 (Declaring Keyframes) and §4 (Declaring Animations),
//! CSS Animations Level 2 §4 (coordinated list-valued longhands), CSS Easing Functions
//! Level 2 §2 (easing functions), and CSS Values and Units Level 4 §4.2 (`<custom-ident>`).

use std::fmt;

use crate::parser::{
    ComponentValue, parse_component_values_str, split_top_level_commas, trim_whitespace_slice,
};
use crate::tokenizer::Token;
use crate::values::{CalcExpr, CalcType, Time, TimeUnit, parse_time};

/// Errors produced while parsing animation longhands, the shorthand, or keyframe selectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationParseError {
    /// Input was empty where at least one value is required.
    Empty,
    /// Unexpected token or structural shape (including a missing unit on a zero time).
    InvalidSyntax,
    /// Syntactically valid but out of range, or a keyword reserved by the grammar.
    InvalidValue,
    /// A function was given the wrong number of arguments.
    WrongArgCount,
}

impl fmt::Display for AnimationParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("empty CSS animation value"),
            Self::InvalidSyntax => f.write_str("invalid CSS animation value syntax"),
            Self::InvalidValue => f.write_str("invalid CSS animation value"),
            Self::WrongArgCount => f.write_str("wrong argument count in CSS easing function"),
        }
    }
}

impl std::error::Error for AnimationParseError {}

/// A validated `@keyframes` name.
///
/// Names are codepoint-case-sensitive and compare identically whether they were written as a
/// `<custom-ident>` or as a `<string>`: `@keyframes foo` and `@keyframes "foo"` share one name.
///
/// Spec: W3C CSS Animations Level 1 §3 (`<keyframes-name> = <custom-ident> | <string>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct KeyframesName(String);

impl KeyframesName {
    /// Builds a name from an unquoted `<custom-ident>`.
    ///
    /// The `<custom-ident>` excludes the `none` keyword and every CSS-wide keyword (all ASCII
    /// case permutations, per CSS Values Level 4 §4.2), and the reserved `default` keyword.
    ///
    /// Spec: W3C CSS Animations Level 1 §3.
    ///
    /// # Errors
    /// Returns [`AnimationParseError::InvalidValue`] for an empty or excluded identifier.
    pub fn from_ident(ident: &str) -> Result<Self, AnimationParseError> {
        if ident.is_empty() || is_excluded_keyframes_keyword(ident) {
            return Err(AnimationParseError::InvalidValue);
        }
        Ok(Self(ident.to_owned()))
    }

    /// Builds a name from a quoted `<string>` value (the string must not be empty; the value
    /// `"none"` and other excluded keywords are allowed in string form).
    ///
    /// Spec: W3C CSS Animations Level 1 §3.
    ///
    /// # Errors
    /// Returns [`AnimationParseError::InvalidValue`] for the empty string.
    pub fn from_string(value: &str) -> Result<Self, AnimationParseError> {
        if value.is_empty() {
            return Err(AnimationParseError::InvalidValue);
        }
        Ok(Self(value.to_owned()))
    }

    /// Returns the name without quotes.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One `<single-animation-name>` entry.
///
/// Spec: W3C CSS Animations Level 1 §4.1 (`[ none | <keyframes-name> ]#`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnimationName {
    /// The `none` keyword: no animation is generated.
    None,
    /// A reference to a `@keyframes` rule by name.
    Named(KeyframesName),
}

/// The `animation-direction` keyword of one animation.
///
/// Spec: W3C CSS Animations Level 1 §4.5 (`<single-animation-direction>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationDirection {
    /// All iterations play as specified (`normal`).
    Normal,
    /// All iterations play in reverse (`reverse`).
    Reverse,
    /// Odd iterations play normally, even iterations in reverse (`alternate`).
    Alternate,
    /// Odd iterations play in reverse, even iterations normally (`alternate-reverse`).
    AlternateReverse,
}

impl AnimationDirection {
    /// Parses an `animation-direction` keyword (ASCII case-insensitive).
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "normal" => Some(Self::Normal),
            "reverse" => Some(Self::Reverse),
            "alternate" => Some(Self::Alternate),
            "alternate-reverse" => Some(Self::AlternateReverse),
            _ => None,
        }
    }
}

/// The `animation-fill-mode` keyword of one animation.
///
/// Spec: W3C CSS Animations Level 1 §4.8 (`<single-animation-fill-mode>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationFillMode {
    /// No effect outside the active interval (`none`).
    None,
    /// Apply the last keyframe after the animation ends (`forwards`).
    Forwards,
    /// Apply the first keyframe during the delay (`backwards`).
    Backwards,
    /// Both `forwards` and `backwards` fill (`both`).
    Both,
}

impl AnimationFillMode {
    /// Parses an `animation-fill-mode` keyword (ASCII case-insensitive).
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "forwards" => Some(Self::Forwards),
            "backwards" => Some(Self::Backwards),
            "both" => Some(Self::Both),
            _ => None,
        }
    }
}

/// The `animation-play-state` keyword of one animation.
///
/// Spec: W3C CSS Animations Level 1 §4.6 (`<single-animation-play-state>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationPlayState {
    /// The animation advances normally (`running`).
    Running,
    /// The animation is frozen at its current progress (`paused`).
    Paused,
}

impl AnimationPlayState {
    /// Parses an `animation-play-state` keyword (ASCII case-insensitive).
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "running" => Some(Self::Running),
            "paused" => Some(Self::Paused),
            _ => None,
        }
    }
}

/// An `animation-iteration-count` value.
///
/// Spec: W3C CSS Animations Level 1 §4.4
/// (`<single-animation-iteration-count> = infinite | <number [0,∞]>`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IterationCount {
    /// Repeat forever (`infinite`).
    Infinite,
    /// A finite, non-negative iteration count.
    Count(f64),
}

impl IterationCount {
    /// Returns the finite count, or `None` for [`IterationCount::Infinite`].
    #[must_use]
    pub fn finite(self) -> Option<f64> {
        match self {
            Self::Infinite => None,
            Self::Count(value) => Some(value),
        }
    }
}

/// The step position of a `steps()` easing function.
///
/// `Start` and `End` are retained separately from `JumpStart`/`JumpEnd` because CSS Easing
/// serialization distinguishes the specified keyword even though they compute equivalently.
///
/// Spec: W3C CSS Easing Functions Level 2 §2.3 (`<step-position>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepPosition {
    /// `jump-start`: the first rise occurs at input 0.
    JumpStart,
    /// `jump-end`: the last rise occurs at input 1.
    JumpEnd,
    /// `jump-none`: all rises occur inside `(0, 1)`.
    JumpNone,
    /// `jump-both`: rises occur at both input 0 and input 1.
    JumpBoth,
    /// `start`, equivalent to `jump-start`.
    Start,
    /// `end`, equivalent to `jump-end`.
    End,
}

impl StepPosition {
    /// Parses a `<step-position>` keyword (ASCII case-insensitive).
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "jump-start" => Some(Self::JumpStart),
            "jump-end" => Some(Self::JumpEnd),
            "jump-none" => Some(Self::JumpNone),
            "jump-both" => Some(Self::JumpBoth),
            "start" => Some(Self::Start),
            "end" => Some(Self::End),
            _ => None,
        }
    }
}

/// A cubic Bézier easing function's two control points.
///
/// The endpoints `P0 = (0, 0)` and `P3 = (1, 1)` are fixed; only `P1` and `P2` are specified.
///
/// Spec: W3C CSS Easing Functions Level 2 §2.2
/// (`cubic-bezier(<number [0,1]>, <number>, <number [0,1]>, <number>)`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicBezier {
    /// X coordinate of `P1`, in `[0, 1]`.
    pub x1: f64,
    /// Y coordinate of `P1`.
    pub y1: f64,
    /// X coordinate of `P2`, in `[0, 1]`.
    pub x2: f64,
    /// Y coordinate of `P2`.
    pub y2: f64,
}

impl CubicBezier {
    /// Validates and creates a cubic Bézier easing function.
    ///
    /// Both x coordinates must be finite and inside `[0, 1]`; y coordinates must be finite.
    ///
    /// Spec: W3C CSS Easing Functions Level 2 §2.2.
    ///
    /// # Errors
    /// Returns [`AnimationParseError::InvalidValue`] when a coordinate is non-finite or an x
    /// coordinate falls outside `[0, 1]`.
    pub fn new(x1: f64, y1: f64, x2: f64, y2: f64) -> Result<Self, AnimationParseError> {
        let valid = [x1, y1, x2, y2].iter().all(|value| value.is_finite())
            && (0.0..=1.0).contains(&x1)
            && (0.0..=1.0).contains(&x2);
        if !valid {
            return Err(AnimationParseError::InvalidValue);
        }
        Ok(Self { x1, y1, x2, y2 })
    }
}

impl CubicBezier {
    /// Evaluates the easing output for input progress `input`.
    ///
    /// Spec: W3C CSS Easing Functions Level 2 §2.2. The input is the x
    /// coordinate; inversion of the Bézier x curve chooses the parameter whose
    /// y coordinate is the eased output. Newton iteration is used first, with
    /// bisection as the monotone fallback.
    #[must_use]
    pub fn evaluate(&self, input: f64) -> f64 {
        fn sample(a1: f64, a2: f64, t: f64) -> f64 {
            let inverse = 1.0 - t;
            3.0 * inverse * inverse * t * a1 + 3.0 * inverse * t * t * a2 + t * t * t
        }
        fn derivative(a1: f64, a2: f64, t: f64) -> f64 {
            let inverse = 1.0 - t;
            3.0 * inverse * inverse * a1 + 6.0 * inverse * t * (a2 - a1) + 3.0 * t * t * (1.0 - a2)
        }
        if !input.is_finite() {
            return input;
        }
        // Endpoints need no special case: each tangent line passes through its
        // endpoint, so the extended branches are exact at `input` 0 and 1.
        if input <= 0.0 {
            if self.x1 > 0.0 {
                return input * self.y1 / self.x1;
            }
            if self.x2 > 0.0 {
                return input * self.y2 / self.x2;
            }
            return 0.0;
        }
        if input >= 1.0 {
            if self.x2 < 1.0 {
                return 1.0 + (input - 1.0) * (1.0 - self.y2) / (1.0 - self.x2);
            }
            if self.x1 < 1.0 {
                return 1.0 + (input - 1.0) * (1.0 - self.y1) / (1.0 - self.x1);
            }
            return 1.0;
        }
        let mut t = input;
        for _ in 0..8 {
            let x = sample(self.x1, self.x2, t) - input;
            if x.abs() < 1e-7 {
                return sample(self.y1, self.y2, t);
            }
            let slope = derivative(self.x1, self.x2, t);
            if slope.abs() < 1e-7 {
                break;
            }
            let next = t - x / slope;
            if !(0.0..=1.0).contains(&next) {
                break;
            }
            t = next;
        }
        let mut low = 0.0;
        let mut high = 1.0;
        t = input.clamp(0.0, 1.0);
        for _ in 0..40 {
            let x = sample(self.x1, self.x2, t);
            if (x - input).abs() < 1e-7 {
                break;
            }
            if x < input {
                low = t;
            } else {
                high = t;
            }
            t = f64::midpoint(low, high);
        }
        sample(self.y1, self.y2, t)
    }
}

/// A `steps()` easing function.
///
/// Spec: W3C CSS Easing Functions Level 2 §2.3 (`steps(<integer>, <step-position>?)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepsEasing {
    /// Number of intervals; at least 1, or at least 2 for `jump-none`.
    pub steps: u32,
    /// The step position keyword.
    pub position: StepPosition,
}

impl StepsEasing {
    /// Validates `steps()` arguments.
    ///
    /// Spec: W3C CSS Easing Functions Level 2 §2.3.
    ///
    /// # Errors
    /// Returns [`AnimationParseError::InvalidValue`] for zero steps, or for a single step with
    /// `jump-none` (which requires at least two intervals).
    pub fn new(steps: u32, position: StepPosition) -> Result<Self, AnimationParseError> {
        let minimum = if position == StepPosition::JumpNone {
            2
        } else {
            1
        };
        if steps < minimum {
            return Err(AnimationParseError::InvalidValue);
        }
        Ok(Self { steps, position })
    }
}

/// One comma-separated argument of a `linear()` easing function.
///
/// The grammar is `<number> && <percentage>{0,2}`; the number is the output progress value and
/// each percentage (normalized to `0.0..=1.0` in [`Self::inputs`]) supplies an input progress
/// value. Arguments with no percentage initially lack an input progress value, which
/// [`LinearEasing::canonicalized`] fills in.
///
/// Spec: W3C CSS Easing Functions Level 2 §2.1 (`linear( [ <number> && <percentage>{0,2} ]# )`).
#[derive(Debug, Clone, PartialEq)]
pub struct LinearEasingStop {
    /// Output progress value of this control point.
    pub output: f64,
    /// Input progress values in source order (`0.25` for `25%`); may be empty.
    pub inputs: Vec<f64>,
}

impl LinearEasingStop {
    /// Creates a stop from an output value and up to two input progress values.
    ///
    /// # Errors
    /// Returns [`AnimationParseError::InvalidValue`] when the output is non-finite, an input is
    /// non-finite, or more than two inputs are supplied.
    pub fn new(output: f64, inputs: Vec<f64>) -> Result<Self, AnimationParseError> {
        if !output.is_finite() || inputs.len() > 2 || !inputs.iter().all(|value| value.is_finite())
        {
            return Err(AnimationParseError::InvalidValue);
        }
        Ok(Self { output, inputs })
    }
}

/// A single canonicalized control point of a `linear()` easing function.
///
/// Spec: W3C CSS Easing Functions Level 2 §2.1 (`linear()` canonicalization).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinearControlPoint {
    /// Input progress value, `0.0..=1.0` for the first and last point after canonicalization.
    pub input: f64,
    /// Output progress value.
    pub output: f64,
}

/// A `linear()` easing function's specified control-point arguments.
///
/// Spec: W3C CSS Easing Functions Level 2 §2.1.
#[derive(Debug, Clone, PartialEq)]
pub struct LinearEasing {
    /// Specified comma-separated arguments, in source order.
    pub stops: Vec<LinearEasingStop>,
}

impl LinearEasing {
    /// Creates a `linear()` easing function.
    ///
    /// # Errors
    /// Returns [`AnimationParseError::WrongArgCount`] for an empty argument list.
    pub fn new(stops: Vec<LinearEasingStop>) -> Result<Self, AnimationParseError> {
        if stops.is_empty() {
            return Err(AnimationParseError::WrongArgCount);
        }
        Ok(Self { stops })
    }

    /// Expands the stop list into control points and applies the canonicalization steps: the
    /// first and last missing inputs become `0` and `1`, inputs are clamped so they never
    /// decrease, and each contiguous run of missing inputs is evenly spaced between its
    /// neighbors.
    ///
    /// Spec: W3C CSS Easing Functions Level 2 §2.1 (canonicalize a `linear()` function).
    #[must_use]
    pub fn canonicalized(&self) -> Vec<LinearControlPoint> {
        let mut points: Vec<(Option<f64>, f64)> = Vec::new();
        for stop in &self.stops {
            if stop.inputs.is_empty() {
                points.push((None, stop.output));
            } else {
                points.extend(stop.inputs.iter().map(|input| (Some(*input), stop.output)));
            }
        }
        if points.is_empty() {
            return Vec::new();
        }
        points[0].0 = Some(points[0].0.unwrap_or(0.0));
        let last = points.len() - 1;
        points[last].0 = Some(points[last].0.unwrap_or(1.0));

        let mut maximum = f64::NEG_INFINITY;
        for point in &mut points {
            if let Some(input) = point.0 {
                if input < maximum {
                    point.0 = Some(maximum);
                } else {
                    maximum = input;
                }
            }
        }

        let mut index = 0;
        while index < points.len() {
            if points[index].0.is_some() {
                index += 1;
                continue;
            }
            let run_start = index;
            while index < points.len() && points[index].0.is_none() {
                index += 1;
            }
            let previous = points[run_start - 1].0.unwrap_or(0.0);
            let next = points[index].0.unwrap_or(1.0);
            let run_len = index - run_start;
            for offset in 0..run_len {
                points[run_start + offset].0 =
                    Some(previous + (next - previous) * ratio(offset + 1, run_len + 1));
            }
        }

        points
            .into_iter()
            .map(|(input, output)| LinearControlPoint {
                input: input.unwrap_or(0.0),
                output,
            })
            .collect()
    }
}

/// One `<easing-function>` value.
///
/// Spec: W3C CSS Easing Functions Level 2 §2
/// (`<easing-function> = <linear-easing-function> | <cubic-bezier-easing-function> | <step-easing-function>`).
#[derive(Debug, Clone, PartialEq)]
pub enum EasingFunction {
    /// The identity `linear` keyword.
    Linear,
    /// The `ease` keyword (`cubic-bezier(0.25, 0.1, 0.25, 1)`).
    Ease,
    /// The `ease-in` keyword (`cubic-bezier(0.42, 0, 1, 1)`).
    EaseIn,
    /// The `ease-out` keyword (`cubic-bezier(0, 0, 0.58, 1)`).
    EaseOut,
    /// The `ease-in-out` keyword (`cubic-bezier(0.42, 0, 0.58, 1)`).
    EaseInOut,
    /// A `cubic-bezier()` function.
    CubicBezier(CubicBezier),
    /// A `steps()` function (including the `step-start`/`step-end` aliases).
    Steps(StepsEasing),
    /// A `linear()` function with explicit control points.
    LinearStops(LinearEasing),
}

impl EasingFunction {
    /// Evaluates this easing at input progress `input`.
    ///
    /// Spec: W3C CSS Easing Functions Level 2 §2. Step functions are evaluated
    /// with the specification's before flag unset; callers that fill before an
    /// animation interval must account for that flag separately.
    #[must_use]
    pub fn evaluate(&self, input: f64) -> f64 {
        match self {
            Self::Linear => input,
            Self::Ease => CubicBezier {
                x1: 0.25,
                y1: 0.1,
                x2: 0.25,
                y2: 1.0,
            }
            .evaluate(input),
            Self::EaseIn => CubicBezier {
                x1: 0.42,
                y1: 0.0,
                x2: 1.0,
                y2: 1.0,
            }
            .evaluate(input),
            Self::EaseOut => CubicBezier {
                x1: 0.0,
                y1: 0.0,
                x2: 0.58,
                y2: 1.0,
            }
            .evaluate(input),
            Self::EaseInOut => CubicBezier {
                x1: 0.42,
                y1: 0.0,
                x2: 0.58,
                y2: 1.0,
            }
            .evaluate(input),
            Self::CubicBezier(bezier) => bezier.evaluate(input),
            Self::Steps(steps) => evaluate_steps(input, *steps),
            Self::LinearStops(linear) => evaluate_linear_stops(input, &linear.canonicalized()),
        }
    }
}

fn evaluate_steps(input: f64, easing: StepsEasing) -> f64 {
    if !input.is_finite() {
        return input;
    }
    // CSS Easing 1 §2.3.1, with the before flag unset: calculate the current
    // step, apply the position-dependent jump, clamp only at the interval
    // edges, and divide by the number of jumps.
    let count = f64::from(easing.steps);
    let mut current = (input * count).floor();
    if matches!(
        easing.position,
        StepPosition::Start | StepPosition::JumpStart | StepPosition::JumpBoth
    ) {
        current += 1.0;
    }
    if input >= 0.0 && current < 0.0 {
        current = 0.0;
    }
    let jumps = match easing.position {
        StepPosition::Start
        | StepPosition::JumpStart
        | StepPosition::End
        | StepPosition::JumpEnd => count,
        StepPosition::JumpNone => count - 1.0,
        StepPosition::JumpBoth => count + 1.0,
    };
    if input <= 1.0 && current > jumps {
        current = jumps;
    }
    current / jumps
}

fn evaluate_linear_stops(input: f64, stops: &[LinearControlPoint]) -> f64 {
    if stops.is_empty() {
        return input;
    }
    if stops.len() == 1 {
        return stops[0].output;
    }
    let index = stops.partition_point(|point| point.input <= input);
    if index == 0 {
        return stops[0].output;
    }
    if index >= stops.len() {
        return stops[stops.len() - 1].output;
    }
    let a = stops[index - 1];
    let b = stops[index];
    let width = b.input - a.input;
    if width == 0.0 {
        return b.output;
    }
    a.output + (input - a.input) / width * (b.output - a.output)
}

/// The specified timing of one animation, as produced by the `animation` shorthand.
///
/// Every field corresponds to one longhand; absent shorthand components take their initial
/// value. The shorthand in CSS Animations Level 1 does not include `animation-timeline`.
///
/// Spec: W3C CSS Animations Level 1 §4.9 (`<single-animation>`), §4.1–§4.8 (initial values).
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationTiming {
    /// `animation-name` (initial `none`).
    pub name: AnimationName,
    /// `animation-duration` (initial `0s`).
    pub duration: Time,
    /// `animation-delay` (initial `0s`; may be negative).
    pub delay: Time,
    /// `animation-timing-function` (initial `ease`).
    pub timing_function: EasingFunction,
    /// `animation-iteration-count` (initial `1`).
    pub iteration_count: IterationCount,
    /// `animation-direction` (initial `normal`).
    pub direction: AnimationDirection,
    /// `animation-fill-mode` (initial `none`).
    pub fill_mode: AnimationFillMode,
    /// `animation-play-state` (initial `running`).
    pub play_state: AnimationPlayState,
}

impl Default for AnimationTiming {
    fn default() -> Self {
        Self {
            name: AnimationName::None,
            duration: Time {
                value: 0.0,
                unit: TimeUnit::S,
            },
            delay: Time {
                value: 0.0,
                unit: TimeUnit::S,
            },
            timing_function: EasingFunction::Ease,
            iteration_count: IterationCount::Count(1.0),
            direction: AnimationDirection::Normal,
            fill_mode: AnimationFillMode::None,
            play_state: AnimationPlayState::Running,
        }
    }
}

/// Parses `animation-name` (`[ none | <keyframes-name> ]#`).
///
/// Spec: W3C CSS Animations Level 1 §4.1.
///
/// # Errors
/// Returns [`AnimationParseError::Empty`] for an empty value, [`AnimationParseError::InvalidSyntax`]
/// for a malformed list, and [`AnimationParseError::InvalidValue`] for an excluded keyword written
/// as an identifier or an empty string.
pub fn parse_animation_name(
    values: &[ComponentValue],
) -> Result<Vec<AnimationName>, AnimationParseError> {
    let parts = comma_parts(values)?;
    let mut names = Vec::with_capacity(parts.len());
    for part in parts {
        let single = single_component(part)?;
        let name = match single {
            ComponentValue::PreservedToken(Token::Ident(ident)) => {
                if ident.eq_ignore_ascii_case("none") {
                    AnimationName::None
                } else {
                    AnimationName::Named(KeyframesName::from_ident(ident)?)
                }
            }
            ComponentValue::PreservedToken(Token::String(value)) => {
                AnimationName::Named(KeyframesName::from_string(value)?)
            }
            _ => return Err(AnimationParseError::InvalidSyntax),
        };
        names.push(name);
    }
    Ok(names)
}

/// Parses a standalone `<keyframes-name>` (the `@keyframes` prelude).
///
/// Spec: W3C CSS Animations Level 1 §3.
///
/// # Errors
/// Returns [`AnimationParseError::InvalidSyntax`] unless the prelude is exactly one identifier
/// or string, and [`AnimationParseError::InvalidValue`] for an excluded identifier or empty
/// string.
pub fn parse_keyframes_name(
    values: &[ComponentValue],
) -> Result<KeyframesName, AnimationParseError> {
    let single = single_component(values)?;
    match single {
        ComponentValue::PreservedToken(Token::Ident(ident)) => KeyframesName::from_ident(ident),
        ComponentValue::PreservedToken(Token::String(value)) => KeyframesName::from_string(value),
        _ => Err(AnimationParseError::InvalidSyntax),
    }
}

/// Parses `animation-duration` (`<time [0s,∞]>#`).
///
/// Spec: W3C CSS Animations Level 1 §4.2.
///
/// # Errors
/// Returns [`AnimationParseError`] for an empty list, a non-time value, a unitless zero, or a
/// negative duration.
pub fn parse_animation_duration(
    values: &[ComponentValue],
) -> Result<Vec<Time>, AnimationParseError> {
    let parts = comma_parts(values)?;
    let mut durations = Vec::with_capacity(parts.len());
    for part in parts {
        let time = parse_time(part).map_err(|_| AnimationParseError::InvalidSyntax)?;
        let seconds = time.to_seconds();
        if seconds.is_nan() || seconds < 0.0 {
            return Err(AnimationParseError::InvalidValue);
        }
        durations.push(time);
    }
    Ok(durations)
}

/// Parses `animation-delay` (`<time>#`); negative delays are valid.
///
/// Spec: W3C CSS Animations Level 1 §4.7.
///
/// # Errors
/// Returns [`AnimationParseError`] for an empty list or a non-time value.
pub fn parse_animation_delay(values: &[ComponentValue]) -> Result<Vec<Time>, AnimationParseError> {
    let parts = comma_parts(values)?;
    let mut delays = Vec::with_capacity(parts.len());
    for part in parts {
        let time = parse_time(part).map_err(|_| AnimationParseError::InvalidSyntax)?;
        if time.to_seconds().is_nan() {
            return Err(AnimationParseError::InvalidValue);
        }
        delays.push(time);
    }
    Ok(delays)
}

/// Parses `animation-iteration-count` (`<single-animation-iteration-count>#`).
///
/// Spec: W3C CSS Animations Level 1 §4.4.
///
/// # Errors
/// Returns [`AnimationParseError`] for an empty list, a non-number value, or a negative number.
pub fn parse_animation_iteration_count(
    values: &[ComponentValue],
) -> Result<Vec<IterationCount>, AnimationParseError> {
    let parts = comma_parts(values)?;
    let mut counts = Vec::with_capacity(parts.len());
    for part in parts {
        let single = single_component(part)?;
        let count = match single {
            ComponentValue::PreservedToken(Token::Ident(ident))
                if ident.eq_ignore_ascii_case("infinite") =>
            {
                IterationCount::Infinite
            }
            _ => {
                let number = parse_number(part).ok_or(AnimationParseError::InvalidSyntax)?;
                iteration_count_from_number(number)?
            }
        };
        counts.push(count);
    }
    Ok(counts)
}

/// Parses `animation-direction` (`<single-animation-direction>#`).
///
/// Spec: W3C CSS Animations Level 1 §4.5.
///
/// # Errors
/// Returns [`AnimationParseError`] for an empty list or an unknown keyword.
pub fn parse_animation_direction(
    values: &[ComponentValue],
) -> Result<Vec<AnimationDirection>, AnimationParseError> {
    let parts = comma_parts(values)?;
    let mut directions = Vec::with_capacity(parts.len());
    for part in parts {
        let single = single_component(part)?;
        let ComponentValue::PreservedToken(Token::Ident(ident)) = single else {
            return Err(AnimationParseError::InvalidSyntax);
        };
        directions
            .push(AnimationDirection::from_ident(ident).ok_or(AnimationParseError::InvalidValue)?);
    }
    Ok(directions)
}

/// Parses `animation-fill-mode` (`<single-animation-fill-mode>#`).
///
/// Spec: W3C CSS Animations Level 1 §4.8.
///
/// # Errors
/// Returns [`AnimationParseError`] for an empty list or an unknown keyword.
pub fn parse_animation_fill_mode(
    values: &[ComponentValue],
) -> Result<Vec<AnimationFillMode>, AnimationParseError> {
    let parts = comma_parts(values)?;
    let mut modes = Vec::with_capacity(parts.len());
    for part in parts {
        let single = single_component(part)?;
        let ComponentValue::PreservedToken(Token::Ident(ident)) = single else {
            return Err(AnimationParseError::InvalidSyntax);
        };
        modes.push(AnimationFillMode::from_ident(ident).ok_or(AnimationParseError::InvalidValue)?);
    }
    Ok(modes)
}

/// Parses `animation-play-state` (`<single-animation-play-state>#`).
///
/// Spec: W3C CSS Animations Level 1 §4.6.
///
/// # Errors
/// Returns [`AnimationParseError`] for an empty list or an unknown keyword.
pub fn parse_animation_play_state(
    values: &[ComponentValue],
) -> Result<Vec<AnimationPlayState>, AnimationParseError> {
    let parts = comma_parts(values)?;
    let mut states = Vec::with_capacity(parts.len());
    for part in parts {
        let single = single_component(part)?;
        let ComponentValue::PreservedToken(Token::Ident(ident)) = single else {
            return Err(AnimationParseError::InvalidSyntax);
        };
        states
            .push(AnimationPlayState::from_ident(ident).ok_or(AnimationParseError::InvalidValue)?);
    }
    Ok(states)
}

/// Parses `animation-timing-function` (`<easing-function>#`).
///
/// Spec: W3C CSS Animations Level 1 §4.3 and CSS Easing Functions Level 2 §2.
///
/// # Errors
/// Returns [`AnimationParseError`] for an empty list, an unknown keyword or function, invalid
/// control points, or invalid `steps()`/`linear()` arguments.
pub fn parse_animation_timing_function(
    values: &[ComponentValue],
) -> Result<Vec<EasingFunction>, AnimationParseError> {
    let parts = comma_parts(values)?;
    let mut functions = Vec::with_capacity(parts.len());
    for part in parts {
        let single = single_component(part)?;
        functions.push(parse_easing_value(single)?);
    }
    Ok(functions)
}

/// Parses a single `<keyframe-selector>` list (`from`, `to`, or `[0,100]%`).
///
/// Offsets are returned in source order normalized to `0.0..=1.0`. Any invalid component makes
/// the whole selector invalid, which per CSS Animations Level 1 §3 causes the entire
/// `<keyframe-block>` to be ignored (offsets are never clamped).
///
/// Spec: W3C CSS Animations Level 1 §3.
///
/// # Errors
/// Returns [`AnimationParseError`] for an empty list, a unitless number, an unknown keyword, or
/// a percentage outside `[0, 100]`.
pub fn parse_keyframe_offsets(values: &[ComponentValue]) -> Result<Vec<f64>, AnimationParseError> {
    let parts = comma_parts(values)?;
    let mut offsets = Vec::with_capacity(parts.len());
    for part in parts {
        let single = single_component(part)?;
        let offset = match single {
            ComponentValue::PreservedToken(Token::Ident(ident)) => {
                if ident.eq_ignore_ascii_case("from") {
                    0.0
                } else if ident.eq_ignore_ascii_case("to") {
                    1.0
                } else {
                    return Err(AnimationParseError::InvalidValue);
                }
            }
            ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
                validate_keyframe_percentage(*value)?;
                *value / 100.0
            }
            ComponentValue::Function { name, value } => {
                let expression = CalcExpr::parse_function(name, value)
                    .map_err(|_| AnimationParseError::InvalidSyntax)?;
                let percentage = expression
                    .resolve_percentage()
                    .ok_or(AnimationParseError::InvalidValue)?;
                validate_keyframe_percentage(percentage)?;
                percentage / 100.0
            }
            _ => return Err(AnimationParseError::InvalidSyntax),
        };
        offsets.push(offset);
    }
    Ok(offsets)
}

/// Parses the `animation` shorthand into one [`AnimationTiming`] per comma-separated animation.
///
/// Ordering rules follow CSS Animations Level 1 §4.9: the first `<time>` is the duration and the
/// second is the delay; keywords belonging to another longhand are claimed by that longhand before
/// `<keyframes-name>` may treat them as a custom identifier.
///
/// Spec: W3C CSS Animations Level 1 §4.9.
///
/// # Errors
/// Returns [`AnimationParseError`] for an empty list, an empty item, a malformed token, a
/// duplicate scalar, a third `<time>`, a negative duration, or an invalid name.
pub fn parse_animation_shorthand(
    values: &[ComponentValue],
) -> Result<Vec<AnimationTiming>, AnimationParseError> {
    let parts = comma_parts(values)?;
    parts.into_iter().map(parse_single_animation).collect()
}

/// Parses the `animation` shorthand directly from CSS text.
///
/// Spec: W3C CSS Animations Level 1 §4.9.
///
/// # Errors
/// Returns [`AnimationParseError`] under the same conditions as [`parse_animation_shorthand`].
pub fn parse_animation_shorthand_str(
    input: &str,
) -> Result<Vec<AnimationTiming>, AnimationParseError> {
    parse_animation_shorthand(&parse_component_values_str(input))
}

// Each flag tracks one independent shorthand longhand slot; a bitfield would obscure the
// CSS Animations Level 1 §4.9 keyword-claiming order that the parser depends on.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Default)]
struct ShorthandSlots {
    duration: bool,
    delay: bool,
    easing: bool,
    iteration: bool,
    direction: bool,
    fill: bool,
    play: bool,
    name: bool,
}

fn parse_single_animation(
    values: &[ComponentValue],
) -> Result<AnimationTiming, AnimationParseError> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return Err(AnimationParseError::Empty);
    }
    let mut timing = AnimationTiming::default();
    let mut slots = ShorthandSlots::default();
    for item in trimmed {
        if matches!(item, ComponentValue::PreservedToken(Token::Whitespace)) {
            continue;
        }
        if let Some(time) = component_time(item) {
            assign_time(&mut timing, &mut slots, time)?;
            continue;
        }
        match item {
            ComponentValue::PreservedToken(Token::Number { value, .. }) => {
                assign_number(&mut timing, &mut slots, *value)?;
            }
            ComponentValue::PreservedToken(Token::String(value)) => {
                assign_name(
                    &mut timing,
                    &mut slots,
                    AnimationName::Named(KeyframesName::from_string(value)?),
                )?;
            }
            ComponentValue::PreservedToken(Token::Ident(ident)) => {
                assign_keyword(&mut timing, &mut slots, ident)?;
            }
            ComponentValue::Function { name, value } => {
                let lower = name.to_ascii_lowercase();
                if matches!(lower.as_str(), "calc" | "min" | "max" | "clamp") {
                    let expression = CalcExpr::parse_function(name, value)
                        .map_err(|_| AnimationParseError::InvalidSyntax)?;
                    match expression
                        .calc_type()
                        .map_err(|_| AnimationParseError::InvalidSyntax)?
                    {
                        CalcType::Number => {
                            let number = expression
                                .resolve_number()
                                .ok_or(AnimationParseError::InvalidValue)?;
                            assign_number(&mut timing, &mut slots, number)?;
                        }
                        CalcType::Time => {
                            let seconds = expression
                                .resolve_time_seconds()
                                .ok_or(AnimationParseError::InvalidValue)?;
                            assign_time(
                                &mut timing,
                                &mut slots,
                                Time {
                                    value: seconds,
                                    unit: TimeUnit::S,
                                },
                            )?;
                        }
                        _ => return Err(AnimationParseError::InvalidValue),
                    }
                } else {
                    let easing = easing_from_function(&lower, value)?;
                    if slots.easing {
                        return Err(AnimationParseError::InvalidValue);
                    }
                    timing.timing_function = easing;
                    slots.easing = true;
                }
            }
            ComponentValue::PreservedToken(_) | ComponentValue::SimpleBlock { .. } => {
                return Err(AnimationParseError::InvalidSyntax);
            }
        }
    }
    Ok(timing)
}

fn assign_time(
    timing: &mut AnimationTiming,
    slots: &mut ShorthandSlots,
    time: Time,
) -> Result<(), AnimationParseError> {
    let seconds = time.to_seconds();
    if seconds.is_nan() {
        return Err(AnimationParseError::InvalidValue);
    }
    if !slots.duration {
        if seconds < 0.0 {
            return Err(AnimationParseError::InvalidValue);
        }
        timing.duration = time;
        slots.duration = true;
        return Ok(());
    }
    if !slots.delay {
        timing.delay = time;
        slots.delay = true;
        return Ok(());
    }
    Err(AnimationParseError::InvalidValue)
}

fn assign_number(
    timing: &mut AnimationTiming,
    slots: &mut ShorthandSlots,
    value: f64,
) -> Result<(), AnimationParseError> {
    if slots.iteration {
        return Err(AnimationParseError::InvalidValue);
    }
    timing.iteration_count = iteration_count_from_number(value)?;
    slots.iteration = true;
    Ok(())
}

fn assign_name(
    timing: &mut AnimationTiming,
    slots: &mut ShorthandSlots,
    name: AnimationName,
) -> Result<(), AnimationParseError> {
    if slots.name {
        return Err(AnimationParseError::InvalidValue);
    }
    timing.name = name;
    slots.name = true;
    Ok(())
}

fn assign_keyword(
    timing: &mut AnimationTiming,
    slots: &mut ShorthandSlots,
    ident: &str,
) -> Result<(), AnimationParseError> {
    if !slots.easing
        && let Some(easing) = easing_from_ident(ident)
    {
        timing.timing_function = easing;
        slots.easing = true;
        return Ok(());
    }
    if !slots.direction
        && let Some(direction) = AnimationDirection::from_ident(ident)
    {
        timing.direction = direction;
        slots.direction = true;
        return Ok(());
    }
    if !slots.fill
        && let Some(fill) = AnimationFillMode::from_ident(ident)
    {
        timing.fill_mode = fill;
        slots.fill = true;
        return Ok(());
    }
    if !slots.play
        && let Some(play) = AnimationPlayState::from_ident(ident)
    {
        timing.play_state = play;
        slots.play = true;
        return Ok(());
    }
    if !slots.iteration && ident.eq_ignore_ascii_case("infinite") {
        timing.iteration_count = IterationCount::Infinite;
        slots.iteration = true;
        return Ok(());
    }
    assign_name(
        timing,
        slots,
        AnimationName::Named(KeyframesName::from_ident(ident)?),
    )
}

fn parse_easing_value(value: &ComponentValue) -> Result<EasingFunction, AnimationParseError> {
    match value {
        ComponentValue::PreservedToken(Token::Ident(ident)) => {
            easing_from_ident(ident).ok_or(AnimationParseError::InvalidValue)
        }
        ComponentValue::Function { name, value } => {
            easing_from_function(&name.to_ascii_lowercase(), value)
        }
        _ => Err(AnimationParseError::InvalidSyntax),
    }
}

fn easing_from_ident(ident: &str) -> Option<EasingFunction> {
    match ident.to_ascii_lowercase().as_str() {
        "linear" => Some(EasingFunction::Linear),
        "ease" => Some(EasingFunction::Ease),
        "ease-in" => Some(EasingFunction::EaseIn),
        "ease-out" => Some(EasingFunction::EaseOut),
        "ease-in-out" => Some(EasingFunction::EaseInOut),
        "step-start" => Some(EasingFunction::Steps(StepsEasing {
            steps: 1,
            position: StepPosition::Start,
        })),
        "step-end" => Some(EasingFunction::Steps(StepsEasing {
            steps: 1,
            position: StepPosition::End,
        })),
        _ => None,
    }
}

fn easing_from_function(
    name: &str,
    args: &[ComponentValue],
) -> Result<EasingFunction, AnimationParseError> {
    match name {
        "cubic-bezier" => parse_cubic_bezier(args),
        "steps" => parse_steps(args),
        "linear" => parse_linear_stops(args),
        _ => Err(AnimationParseError::InvalidSyntax),
    }
}

fn parse_cubic_bezier(args: &[ComponentValue]) -> Result<EasingFunction, AnimationParseError> {
    let parts = split_top_level_commas(args);
    if parts.len() != 4 {
        return Err(AnimationParseError::WrongArgCount);
    }
    let mut numbers = [0.0_f64; 4];
    for (slot, part) in numbers.iter_mut().zip(parts) {
        *slot = parse_number(part).ok_or(AnimationParseError::InvalidSyntax)?;
    }
    let [x1, y1, x2, y2] = numbers;
    Ok(EasingFunction::CubicBezier(CubicBezier::new(
        x1, y1, x2, y2,
    )?))
}

fn parse_steps(args: &[ComponentValue]) -> Result<EasingFunction, AnimationParseError> {
    let parts = split_top_level_commas(args);
    if parts.is_empty() || parts.len() > 2 {
        return Err(AnimationParseError::WrongArgCount);
    }
    let count = parse_integer(parts[0]).ok_or(AnimationParseError::InvalidSyntax)?;
    if count < 1 {
        return Err(AnimationParseError::InvalidValue);
    }
    let steps = u32::try_from(count).map_err(|_| AnimationParseError::InvalidValue)?;
    let position = match parts.get(1) {
        None => StepPosition::End,
        Some(part) => {
            let single = single_component(part)?;
            let ComponentValue::PreservedToken(Token::Ident(ident)) = single else {
                return Err(AnimationParseError::InvalidSyntax);
            };
            StepPosition::from_ident(ident).ok_or(AnimationParseError::InvalidValue)?
        }
    };
    Ok(EasingFunction::Steps(StepsEasing::new(steps, position)?))
}

fn parse_linear_stops(args: &[ComponentValue]) -> Result<EasingFunction, AnimationParseError> {
    let parts = split_top_level_commas(args);
    let mut stops = Vec::with_capacity(parts.len());
    for part in parts {
        let trimmed = trim_whitespace_slice(part);
        if trimmed.is_empty() {
            return Err(AnimationParseError::InvalidSyntax);
        }
        let mut output: Option<f64> = None;
        let mut inputs = Vec::new();
        for value in trimmed {
            match value {
                ComponentValue::PreservedToken(Token::Whitespace) => {}
                ComponentValue::PreservedToken(Token::Number { value, .. }) if output.is_none() => {
                    if !value.is_finite() {
                        return Err(AnimationParseError::InvalidValue);
                    }
                    output = Some(*value);
                }
                ComponentValue::PreservedToken(Token::Percentage { value, .. })
                    if inputs.len() < 2 =>
                {
                    if !value.is_finite() {
                        return Err(AnimationParseError::InvalidValue);
                    }
                    inputs.push(*value / 100.0);
                }
                ComponentValue::Function { name, value } => {
                    let expression = CalcExpr::parse_function(name, value)
                        .map_err(|_| AnimationParseError::InvalidSyntax)?;
                    match expression
                        .calc_type()
                        .map_err(|_| AnimationParseError::InvalidSyntax)?
                    {
                        CalcType::Number if output.is_none() => {
                            output = Some(
                                expression
                                    .resolve_number()
                                    .ok_or(AnimationParseError::InvalidValue)?,
                            );
                        }
                        CalcType::Percentage if inputs.len() < 2 => {
                            inputs.push(
                                expression
                                    .resolve_percentage()
                                    .ok_or(AnimationParseError::InvalidValue)?,
                            );
                        }
                        _ => return Err(AnimationParseError::InvalidSyntax),
                    }
                }
                ComponentValue::PreservedToken(_) | ComponentValue::SimpleBlock { .. } => {
                    return Err(AnimationParseError::InvalidSyntax);
                }
            }
        }
        let output = output.ok_or(AnimationParseError::InvalidSyntax)?;
        stops.push(LinearEasingStop::new(output, inputs)?);
    }
    Ok(EasingFunction::LinearStops(LinearEasing::new(stops)?))
}

fn parse_number(values: &[ComponentValue]) -> Option<f64> {
    let single = single_component(values).ok()?;
    match single {
        ComponentValue::PreservedToken(Token::Number { value, .. }) => Some(*value),
        ComponentValue::Function { name, value } => {
            let expression = CalcExpr::parse_function(name, value).ok()?;
            expression.resolve_number()
        }
        _ => None,
    }
}

fn parse_integer(values: &[ComponentValue]) -> Option<i64> {
    let single = single_component(values).ok()?;
    match single {
        ComponentValue::PreservedToken(Token::Number {
            int_value: Some(value),
            ..
        }) => Some(*value),
        ComponentValue::Function { name, value } => {
            let expression = CalcExpr::parse_function(name, value).ok()?;
            exact_integer(expression.resolve_number()?)
        }
        _ => None,
    }
}

fn exact_integer(value: f64) -> Option<i64> {
    if !value.is_finite() || value.fract().abs() >= f64::EPSILON {
        return None;
    }
    format!("{value:.0}").parse::<i64>().ok()
}

fn iteration_count_from_number(value: f64) -> Result<IterationCount, AnimationParseError> {
    if value.is_nan() || value < 0.0 {
        return Err(AnimationParseError::InvalidValue);
    }
    if value.is_infinite() {
        return Ok(IterationCount::Infinite);
    }
    Ok(IterationCount::Count(value))
}

fn component_time(value: &ComponentValue) -> Option<Time> {
    parse_time(std::slice::from_ref(value)).ok()
}

fn validate_keyframe_percentage(value: f64) -> Result<(), AnimationParseError> {
    if (0.0..=100.0).contains(&value) {
        Ok(())
    } else {
        Err(AnimationParseError::InvalidValue)
    }
}

fn comma_parts(values: &[ComponentValue]) -> Result<Vec<&[ComponentValue]>, AnimationParseError> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return Err(AnimationParseError::Empty);
    }
    let parts = split_top_level_commas(trimmed);
    if parts
        .iter()
        .any(|part| trim_whitespace_slice(part).is_empty())
    {
        return Err(AnimationParseError::InvalidSyntax);
    }
    Ok(parts)
}

fn single_component(values: &[ComponentValue]) -> Result<&ComponentValue, AnimationParseError> {
    match trim_whitespace_slice(values) {
        [single] => Ok(single),
        [] => Err(AnimationParseError::Empty),
        _ => Err(AnimationParseError::InvalidSyntax),
    }
}

fn is_excluded_keyframes_keyword(ident: &str) -> bool {
    let lower = ident.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "default" | "none"
    )
}

fn ratio(index: usize, total: usize) -> f64 {
    let index = u32::try_from(index).map_or(f64::from(u32::MAX), f64::from);
    let total = u32::try_from(total).map_or(f64::from(u32::MAX), f64::from);
    index / total
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(input: &str) -> Vec<ComponentValue> {
        parse_component_values_str(input)
    }

    fn close(left: f64, right: f64) -> bool {
        (left - right).abs() < 1e-9
    }

    fn seconds(time: Time) -> f64 {
        time.to_seconds()
    }

    fn named(name: &str) -> Result<AnimationName, AnimationParseError> {
        KeyframesName::from_ident(name).map(AnimationName::Named)
    }

    #[test]
    fn parses_animation_name_identifiers_and_strings() -> Result<(), AnimationParseError> {
        let names = parse_animation_name(&values("fade, \"spin wheel\", none"))?;
        assert_eq!(names.len(), 3);
        assert_eq!(names[0], named("fade")?);
        assert_eq!(names[1], named("spin wheel")?);
        assert_eq!(names[2], AnimationName::None);
        Ok(())
    }

    #[test]
    fn keyframes_names_are_case_sensitive_and_none_is_case_insensitive()
    -> Result<(), AnimationParseError> {
        let names = parse_animation_name(&values("Fade, NONE"))?;
        assert_eq!(names[0], named("Fade")?);
        assert_eq!(names[1], AnimationName::None);
        assert_ne!(names[0], named("fade")?);
        Ok(())
    }

    #[test]
    fn rejects_reserved_keyframes_identifiers_but_allows_strings() -> Result<(), AnimationParseError>
    {
        // `none` is a CSS keyword, so it matches ASCII case-insensitively in animation-name,
        // but it stays an excluded <custom-ident> in the @keyframes prelude.
        let none = parse_animation_name(&values("None"))?;
        assert_eq!(none, vec![AnimationName::None]);
        for input in ["initial", "default", "revert-layer", "INHERIT"] {
            assert_eq!(
                parse_animation_name(&values(input)),
                Err(AnimationParseError::InvalidValue),
                "identifier {input} must be rejected"
            );
        }
        for input in ["none", "None", "initial", "default"] {
            assert_eq!(
                parse_keyframes_name(&values(input)),
                Err(AnimationParseError::InvalidValue),
                "@keyframes {input} must be rejected"
            );
        }
        assert!(parse_animation_name(&values("\"none\"")).is_ok());
        assert!(parse_animation_name(&values("\"initial\"")).is_ok());
        assert_eq!(
            parse_animation_name(&values("\"\"")),
            Err(AnimationParseError::InvalidValue)
        );
        Ok(())
    }

    #[test]
    fn parses_animation_names_from_keyframes_prelude() -> Result<(), AnimationParseError> {
        let ident = parse_keyframes_name(&values("fade"))?;
        let quoted = parse_keyframes_name(&values("\"fade\""))?;
        assert_eq!(ident, KeyframesName::from_ident("fade")?);
        assert_eq!(quoted, ident);
        assert_eq!(
            parse_keyframes_name(&values("none")),
            Err(AnimationParseError::InvalidValue)
        );
        assert_eq!(
            parse_keyframes_name(&values("a b")),
            Err(AnimationParseError::InvalidSyntax)
        );
        Ok(())
    }

    #[test]
    fn parses_duration_lists_and_units() -> Result<(), AnimationParseError> {
        let durations = parse_animation_duration(&values("2s, 500ms"))?;
        assert!(close(seconds(durations[0]), 2.0));
        assert!(close(seconds(durations[1]), 0.5));
        assert_eq!(durations[1].unit, TimeUnit::Ms);
        Ok(())
    }

    #[test]
    fn rejects_negative_and_unitless_zero_durations() {
        assert_eq!(
            parse_animation_duration(&values("-1s")),
            Err(AnimationParseError::InvalidValue)
        );
        assert_eq!(
            parse_animation_duration(&values("0")),
            Err(AnimationParseError::InvalidSyntax)
        );
        assert_eq!(
            parse_animation_duration(&values("2px")),
            Err(AnimationParseError::InvalidSyntax)
        );
    }

    #[test]
    fn parses_duration_from_time_math() -> Result<(), AnimationParseError> {
        let durations = parse_animation_duration(&values("calc(1s + 500ms)"))?;
        assert!(close(seconds(durations[0]), 1.5));
        Ok(())
    }

    #[test]
    fn parses_negative_delays() -> Result<(), AnimationParseError> {
        let delays = parse_animation_delay(&values("-1s, 250ms"))?;
        assert!(close(seconds(delays[0]), -1.0));
        assert!(close(seconds(delays[1]), 0.25));
        assert_eq!(
            parse_animation_delay(&values("1")),
            Err(AnimationParseError::InvalidSyntax)
        );
        Ok(())
    }

    #[test]
    fn parses_iteration_counts() -> Result<(), AnimationParseError> {
        let counts = parse_animation_iteration_count(&values("1, 2.5, infinite, 0"))?;
        assert_eq!(counts[0], IterationCount::Count(1.0));
        assert_eq!(counts[1], IterationCount::Count(2.5));
        assert_eq!(counts[2], IterationCount::Infinite);
        assert_eq!(counts[3], IterationCount::Count(0.0));
        Ok(())
    }

    #[test]
    fn parses_iteration_count_from_number_math() -> Result<(), AnimationParseError> {
        let counts = parse_animation_iteration_count(&values("calc(1 + 2)"))?;
        assert_eq!(counts[0], IterationCount::Count(3.0));
        assert_eq!(
            parse_animation_iteration_count(&values("-1")),
            Err(AnimationParseError::InvalidValue)
        );
        assert_eq!(
            parse_animation_iteration_count(&values("infinite, 1s")),
            Err(AnimationParseError::InvalidSyntax)
        );
        Ok(())
    }

    #[test]
    fn parses_all_directions() {
        assert_eq!(
            parse_animation_direction(&values("normal, reverse, alternate, alternate-reverse")),
            Ok(vec![
                AnimationDirection::Normal,
                AnimationDirection::Reverse,
                AnimationDirection::Alternate,
                AnimationDirection::AlternateReverse,
            ])
        );
        assert_eq!(
            parse_animation_direction(&values("sideways")),
            Err(AnimationParseError::InvalidValue)
        );
    }

    #[test]
    fn parses_all_fill_modes_as_a_list() {
        assert_eq!(
            parse_animation_fill_mode(&values("none, forwards, backwards, both")),
            Ok(vec![
                AnimationFillMode::None,
                AnimationFillMode::Forwards,
                AnimationFillMode::Backwards,
                AnimationFillMode::Both,
            ])
        );
        assert_eq!(
            parse_animation_fill_mode(&values("forwards,")),
            Err(AnimationParseError::InvalidSyntax)
        );
    }

    #[test]
    fn parses_play_states() {
        assert_eq!(
            parse_animation_play_state(&values("running, paused")),
            Ok(vec![
                AnimationPlayState::Running,
                AnimationPlayState::Paused
            ])
        );
        assert_eq!(
            parse_animation_play_state(&values("stopped")),
            Err(AnimationParseError::InvalidValue)
        );
    }

    #[test]
    fn parses_easing_keyword_functions() {
        assert_eq!(
            parse_animation_timing_function(&values(
                "linear, ease, ease-in, ease-out, ease-in-out, step-start, step-end"
            )),
            Ok(vec![
                EasingFunction::Linear,
                EasingFunction::Ease,
                EasingFunction::EaseIn,
                EasingFunction::EaseOut,
                EasingFunction::EaseInOut,
                EasingFunction::Steps(StepsEasing {
                    steps: 1,
                    position: StepPosition::Start,
                }),
                EasingFunction::Steps(StepsEasing {
                    steps: 1,
                    position: StepPosition::End,
                }),
            ])
        );
    }

    #[test]
    fn parses_cubic_bezier_and_rejects_invalid_control_points() -> Result<(), AnimationParseError> {
        let easings = parse_animation_timing_function(&values("cubic-bezier(0.1, 0.2, 0.3, 1.5)"))?;
        assert_eq!(
            easings[0],
            EasingFunction::CubicBezier(CubicBezier {
                x1: 0.1,
                y1: 0.2,
                x2: 0.3,
                y2: 1.5,
            })
        );
        for invalid in [
            "cubic-bezier(-0.1, 0, 0.5, 1)",
            "cubic-bezier(1.1, 0, 0.5, 1)",
            "cubic-bezier(0, 0, 0.5)",
            "cubic-bezier(0, 0, 0.5, 1, 2)",
        ] {
            assert!(
                parse_animation_timing_function(&values(invalid)).is_err(),
                "{invalid} must be rejected"
            );
        }
        Ok(())
    }

    #[test]
    fn evaluates_cubic_bezier_by_inverting_x_and_extending_tangents()
    -> Result<(), AnimationParseError> {
        let harness = parse_animation_timing_function(&values(
            "cubic-bezier(0, 0.2333333333333333, 1, 0.2333333333333333)",
        ))?;
        let eased = harness[0].evaluate(0.5);
        assert!(
            (eased - 0.3).abs() < 1e-7,
            "harness easing produced {eased}"
        );

        let tangent = parse_animation_timing_function(&values("cubic-bezier(0.5, 2, 0.5, 2)"))?;
        assert!(close(tangent[0].evaluate(-0.25), -1.0));
        assert!(close(tangent[0].evaluate(2.0), -1.0));
        Ok(())
    }

    #[test]
    fn evaluates_steps_with_the_specification_jump_counts() -> Result<(), AnimationParseError> {
        let easings = parse_animation_timing_function(&values(
            "steps(2, end), steps(2, start), steps(2, jump-none), steps(2, jump-both)",
        ))?;
        assert!(close(easings[0].evaluate(0.49), 0.0));
        assert!(close(easings[0].evaluate(0.5), 0.5));
        assert!(close(easings[0].evaluate(1.0), 1.0));
        assert!(close(easings[1].evaluate(0.0), 0.5));
        assert!(close(easings[1].evaluate(0.5), 1.0));
        assert!(close(easings[1].evaluate(1.0), 1.0));
        assert!(close(easings[2].evaluate(0.5), 1.0));
        assert!(close(easings[3].evaluate(0.0), 1.0 / 3.0));
        Ok(())
    }

    #[test]
    fn parses_steps_and_validates_step_counts() -> Result<(), AnimationParseError> {
        let easings = parse_animation_timing_function(&values(
            "steps(4), steps(2, jump-none), steps(3, start)",
        ))?;
        assert_eq!(
            easings[0],
            EasingFunction::Steps(StepsEasing {
                steps: 4,
                position: StepPosition::End,
            })
        );
        assert_eq!(
            easings[1],
            EasingFunction::Steps(StepsEasing {
                steps: 2,
                position: StepPosition::JumpNone,
            })
        );
        assert_eq!(
            easings[2],
            EasingFunction::Steps(StepsEasing {
                steps: 3,
                position: StepPosition::Start,
            })
        );
        for invalid in [
            "steps(0)",
            "steps(-1)",
            "steps(1, jump-none)",
            "steps(2, sideways)",
            "steps(2, 3)",
            "steps()",
            "steps(2, end, jump-both)",
        ] {
            assert!(
                parse_animation_timing_function(&values(invalid)).is_err(),
                "{invalid} must be rejected"
            );
        }
        Ok(())
    }

    #[test]
    fn parses_linear_easing_stops() -> Result<(), AnimationParseError> {
        let easings = parse_animation_timing_function(&values("linear(0, 0.25 75%, 1)"))?;
        assert!(matches!(
            easings.as_slice(),
            [EasingFunction::LinearStops(_)]
        ));
        let [EasingFunction::LinearStops(linear)] = easings.as_slice() else {
            return Ok(());
        };
        assert_eq!(linear.stops.len(), 3);
        assert!(close(linear.stops[1].output, 0.25));
        assert!(close(linear.stops[1].inputs[0], 0.75));
        for invalid in [
            "linear()",
            "linear(0,)",
            "linear(0 10% 20% 30%)",
            "linear(a)",
        ] {
            assert!(
                parse_animation_timing_function(&values(invalid)).is_err(),
                "{invalid} must be rejected"
            );
        }
        Ok(())
    }

    #[test]
    fn linear_easing_canonicalizes_missing_inputs_evenly() -> Result<(), AnimationParseError> {
        let easings = parse_animation_timing_function(&values("linear(0, 1, 0, 1)"))?;
        assert!(matches!(
            easings.as_slice(),
            [EasingFunction::LinearStops(_)]
        ));
        let [EasingFunction::LinearStops(linear)] = easings.as_slice() else {
            return Ok(());
        };
        let points = linear.canonicalized();
        assert_eq!(points.len(), 4);
        assert!(close(points[0].input, 0.0));
        assert!(close(points[1].input, 1.0 / 3.0));
        assert!(close(points[2].input, 2.0 / 3.0));
        assert!(close(points[3].input, 1.0));
        Ok(())
    }

    #[test]
    fn linear_easing_canonicalizes_pairs_and_clamps_monotonic_inputs()
    -> Result<(), AnimationParseError> {
        let easings = parse_animation_timing_function(&values("linear(0, 0.25 25% 75%, 1)"))?;
        assert!(matches!(
            easings.as_slice(),
            [EasingFunction::LinearStops(_)]
        ));
        let [EasingFunction::LinearStops(linear)] = easings.as_slice() else {
            return Ok(());
        };
        let points = linear.canonicalized();
        assert_eq!(points.len(), 4);
        assert!(close(points[1].input, 0.25));
        assert!(close(points[2].input, 0.75));
        assert!(close(points[1].output, 0.25));
        assert!(close(points[2].output, 0.25));

        let easings = parse_animation_timing_function(&values("linear(0 20%, 0.5 10%, 1)"))?;
        assert!(matches!(
            easings.as_slice(),
            [EasingFunction::LinearStops(_)]
        ));
        let [EasingFunction::LinearStops(clamped)] = easings.as_slice() else {
            return Ok(());
        };
        let points = clamped.canonicalized();
        assert!(close(points[1].input, 0.2));
        assert!(close(points[1].output, 0.5));
        Ok(())
    }

    #[test]
    fn shorthand_populates_every_longhand() -> Result<(), AnimationParseError> {
        let timing =
            parse_animation_shorthand_str("spin 1s ease-in 250ms 3 alternate both paused")?;
        assert_eq!(timing.len(), 1);
        let animation = &timing[0];
        assert_eq!(animation.name, named("spin")?);
        assert!(close(seconds(animation.duration), 1.0));
        assert!(close(seconds(animation.delay), 0.25));
        assert_eq!(animation.timing_function, EasingFunction::EaseIn);
        assert_eq!(animation.iteration_count, IterationCount::Count(3.0));
        assert_eq!(animation.direction, AnimationDirection::Alternate);
        assert_eq!(animation.fill_mode, AnimationFillMode::Both);
        assert_eq!(animation.play_state, AnimationPlayState::Paused);
        Ok(())
    }

    #[test]
    fn shorthand_applies_initial_values() -> Result<(), AnimationParseError> {
        let timing = parse_animation_shorthand_str("fade")?;
        assert_eq!(
            timing[0],
            AnimationTiming {
                name: named("fade")?,
                ..AnimationTiming::default()
            }
        );
        Ok(())
    }

    #[test]
    fn shorthand_claims_fill_mode_before_name() -> Result<(), AnimationParseError> {
        let timing = parse_animation_shorthand_str("3s none backwards")?;
        assert_eq!(timing[0].fill_mode, AnimationFillMode::None);
        assert_eq!(timing[0].name, named("backwards")?);
        Ok(())
    }

    #[test]
    fn shorthand_claims_easing_keywords_before_name() -> Result<(), AnimationParseError> {
        let timing = parse_animation_shorthand_str("ease-in ease-out")?;
        assert_eq!(timing[0].timing_function, EasingFunction::EaseIn);
        assert_eq!(timing[0].name, named("ease-out")?);

        let timing = parse_animation_shorthand_str("linear 2s")?;
        assert_eq!(timing[0].timing_function, EasingFunction::Linear);
        assert!(close(seconds(timing[0].duration), 2.0));
        assert_eq!(timing[0].name, AnimationName::None);
        Ok(())
    }

    #[test]
    fn shorthand_rejects_third_time_and_duplicate_scalars() -> Result<(), AnimationParseError> {
        assert_eq!(
            parse_animation_shorthand_str("1s 2s 3s"),
            Err(AnimationParseError::InvalidValue)
        );
        assert_eq!(
            parse_animation_shorthand_str("1s 2 3"),
            Err(AnimationParseError::InvalidValue)
        );
        assert_eq!(
            parse_animation_shorthand_str("-1s"),
            Err(AnimationParseError::InvalidValue)
        );
        assert_eq!(
            parse_animation_shorthand_str("0s 0 1"),
            Err(AnimationParseError::InvalidValue)
        );
        // A unitless `0` is an iteration count, not a zero duration.
        let timing = parse_animation_shorthand_str("0")?;
        assert_eq!(timing[0].iteration_count, IterationCount::Count(0.0));
        assert!(close(seconds(timing[0].duration), 0.0));
        Ok(())
    }

    #[test]
    fn shorthand_parses_multiple_animations() -> Result<(), AnimationParseError> {
        let timing = parse_animation_shorthand_str("fade 1s, spin 2s linear infinite")?;
        assert_eq!(timing.len(), 2);
        assert_eq!(timing[0].name, named("fade")?);
        assert_eq!(timing[1].name, named("spin")?);
        assert_eq!(timing[1].timing_function, EasingFunction::Linear);
        assert_eq!(timing[1].iteration_count, IterationCount::Infinite);
        assert!(close(seconds(timing[1].duration), 2.0));
        Ok(())
    }

    #[test]
    fn shorthand_parses_calc_time_and_number() -> Result<(), AnimationParseError> {
        let timing = parse_animation_shorthand_str("fade calc(1s + 2s) calc(2 * 1)")?;
        assert!(close(seconds(timing[0].duration), 3.0));
        assert_eq!(timing[0].iteration_count, IterationCount::Count(2.0));
        Ok(())
    }

    #[test]
    fn shorthand_rejects_empty_items() {
        assert_eq!(
            parse_animation_shorthand_str(""),
            Err(AnimationParseError::Empty)
        );
        assert_eq!(
            parse_animation_shorthand_str("1s,"),
            Err(AnimationParseError::InvalidSyntax)
        );
        assert_eq!(
            parse_animation_shorthand_str(",1s"),
            Err(AnimationParseError::InvalidSyntax)
        );
    }

    #[test]
    fn parses_keyframe_offsets_keywords_and_percentages() -> Result<(), AnimationParseError> {
        let offsets = parse_keyframe_offsets(&values("from, 25%, 87.5%, to"))?;
        assert_eq!(offsets.len(), 4);
        assert!(close(offsets[0], 0.0));
        assert!(close(offsets[1], 0.25));
        assert!(close(offsets[2], 0.875));
        assert!(close(offsets[3], 1.0));
        let bound_offsets = parse_keyframe_offsets(&values("0%, 100%"))?;
        assert!(close(bound_offsets[0], 0.0));
        assert!(close(bound_offsets[1], 1.0));
        Ok(())
    }

    #[test]
    fn rejects_invalid_keyframe_offsets() {
        for invalid in ["0", "-10%", "100.1%", "from, sideways", "25%, 50, 75%", ""] {
            assert!(
                parse_keyframe_offsets(&values(invalid)).is_err(),
                "{invalid} must be rejected"
            );
        }
    }

    #[test]
    fn keyframe_offsets_accept_percentage_math() -> Result<(), AnimationParseError> {
        let offsets = parse_keyframe_offsets(&values("calc(50% / 2), 50%"))?;
        assert!(close(offsets[0], 0.25));
        assert!(close(offsets[1], 0.5));
        Ok(())
    }

    #[test]
    fn steps_easing_rejects_single_jump_none_but_accepts_two() {
        assert_eq!(
            StepsEasing::new(1, StepPosition::JumpNone),
            Err(AnimationParseError::InvalidValue)
        );
        assert!(StepsEasing::new(2, StepPosition::JumpNone).is_ok());
        assert!(StepsEasing::new(1, StepPosition::JumpEnd).is_ok());
    }

    #[test]
    fn linear_easing_stop_rejects_more_than_two_inputs() {
        assert!(LinearEasingStop::new(0.5, vec![0.1, 0.2, 0.3]).is_err());
        assert!(LinearEasingStop::new(f64::NAN, Vec::new()).is_err());
    }

    #[test]
    fn iteration_count_finite_helper_reports_infinite() {
        assert_eq!(IterationCount::Infinite.finite(), None);
        assert_eq!(IterationCount::Count(2.0).finite(), Some(2.0));
    }
}
