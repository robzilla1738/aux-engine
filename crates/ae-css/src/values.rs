//! CSS Values & Units Level 4: lengths, angles, times, resolutions, and math functions
//! (`calc()`, `min()`, `max()`, `clamp()`).
//!
//! Spec: W3C CSS Values and Units Module Level 4 §5–§10.

use std::fmt;

use crate::parser::{
    BlockKind, ComponentValue, parse_component_values_str, split_top_level_commas,
    trim_whitespace_slice,
};
use crate::tokenizer::Token;

/// All CSS Values & Units Level 4 length units.
///
/// Spec: W3C CSS Values and Units Module Level 4 §6 & CSS Containment Module Level 3 §5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LengthUnit {
    // Absolute lengths (§6.2)
    /// Pixels (`px`).
    Px,
    /// Centimeters (`cm`).
    Cm,
    /// Millimeters (`mm`).
    Mm,
    /// Quarter-millimeters (`Q`).
    Q,
    /// Inches (`in`).
    In,
    /// Picas (`pc`).
    Pc,
    /// Points (`pt`).
    Pt,

    // Font-relative lengths (§6.1.1)
    /// Element font size (`em`).
    Em,
    /// Root element font size (`rem`).
    Rem,
    /// x-height of element font (`ex`).
    Ex,
    /// Advance measure of `0` glyph (`ch`).
    Ch,
    /// Cap height of element font (`cap`).
    Cap,
    /// Ideographic advance measure (`ic`).
    Ic,
    /// Line height of element (`lh`).
    Lh,
    /// Line height of root element (`rlh`).
    Rlh,

    // Viewport-percentage lengths (§6.1.2)
    /// 1% of viewport width (`vw`).
    Vw,
    /// 1% of viewport height (`vh`).
    Vh,
    /// 1% of viewport inline size (`vi`).
    Vi,
    /// 1% of viewport block size (`vb`).
    Vb,
    /// 1% of smaller viewport dimension (`vmin`).
    Vmin,
    /// 1% of larger viewport dimension (`vmax`).
    Vmax,
    /// 1% of small viewport width (`svw`).
    Svw,
    /// 1% of small viewport height (`svh`).
    Svh,
    /// 1% of large viewport width (`lvw`).
    Lvw,
    /// 1% of large viewport height (`lvh`).
    Lvh,
    /// 1% of dynamic viewport width (`dvw`).
    Dvw,
    /// 1% of dynamic viewport height (`dvh`).
    Dvh,

    // Container query lengths (CSS Containment Level 3 §5)
    /// 1% of query container width (`cqw`).
    Cqw,
    /// 1% of query container height (`cqh`).
    Cqh,
    /// 1% of query container inline size (`cqi`).
    Cqi,
    /// 1% of query container block size (`cqb`).
    Cqb,
    /// 1% of smaller container dimension (`cqmin`).
    Cqmin,
    /// 1% of larger container dimension (`cqmax`).
    Cqmax,
}

impl LengthUnit {
    /// Parses a CSS length unit identifier (ASCII case-insensitive).
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "px" => Some(Self::Px),
            "cm" => Some(Self::Cm),
            "mm" => Some(Self::Mm),
            "q" => Some(Self::Q),
            "in" => Some(Self::In),
            "pc" => Some(Self::Pc),
            "pt" => Some(Self::Pt),
            "em" => Some(Self::Em),
            "rem" => Some(Self::Rem),
            "ex" => Some(Self::Ex),
            "ch" => Some(Self::Ch),
            "cap" => Some(Self::Cap),
            "ic" => Some(Self::Ic),
            "lh" => Some(Self::Lh),
            "rlh" => Some(Self::Rlh),
            "vw" => Some(Self::Vw),
            "vh" => Some(Self::Vh),
            "vi" => Some(Self::Vi),
            "vb" => Some(Self::Vb),
            "vmin" => Some(Self::Vmin),
            "vmax" => Some(Self::Vmax),
            "svw" => Some(Self::Svw),
            "svh" => Some(Self::Svh),
            "lvw" => Some(Self::Lvw),
            "lvh" => Some(Self::Lvh),
            "dvw" => Some(Self::Dvw),
            "dvh" => Some(Self::Dvh),
            "cqw" => Some(Self::Cqw),
            "cqh" => Some(Self::Cqh),
            "cqi" => Some(Self::Cqi),
            "cqb" => Some(Self::Cqb),
            "cqmin" => Some(Self::Cqmin),
            "cqmax" => Some(Self::Cqmax),
            _ => None,
        }
    }

    /// Converts an absolute length value into CSS pixels; returns `None` for relative units.
    ///
    /// Spec: W3C CSS Values and Units Module Level 4 §6.2.
    #[must_use]
    pub fn to_px_absolute(self, value: f64) -> Option<f64> {
        match self {
            Self::Px => Some(value),
            Self::In => Some(value * 96.0),
            Self::Cm => Some(value * (96.0 / 2.54)),
            Self::Mm => Some(value * (96.0 / 25.4)),
            Self::Q => Some(value * (96.0 / 101.6)),
            Self::Pt => Some(value * (96.0 / 72.0)),
            Self::Pc => Some(value * 16.0),
            _ => None,
        }
    }

    /// Resolves a length in this unit to CSS pixels against the given [`ValueContext`].
    ///
    /// Spec: W3C CSS Values and Units Module Level 4 §6.
    #[must_use]
    pub fn resolve_px(self, value: f64, ctx: &ValueContext) -> f64 {
        if let Some(abs) = self.to_px_absolute(value) {
            return abs;
        }
        match self {
            Self::Em | Self::Ic => value * ctx.font_size,
            Self::Rem => value * ctx.root_font_size,
            Self::Ex | Self::Ch => value * (ctx.font_size * 0.5),
            Self::Cap => value * (ctx.font_size * 0.7),
            Self::Lh => value * ctx.line_height,
            Self::Rlh => value * ctx.root_line_height,
            Self::Vw => value * (ctx.viewport_width / 100.0),
            Self::Vh => value * (ctx.viewport_height / 100.0),
            Self::Vi => {
                let basis = if ctx.is_vertical_writing_mode {
                    ctx.viewport_height
                } else {
                    ctx.viewport_width
                };
                value * (basis / 100.0)
            }
            Self::Vb => {
                let basis = if ctx.is_vertical_writing_mode {
                    ctx.viewport_width
                } else {
                    ctx.viewport_height
                };
                value * (basis / 100.0)
            }
            Self::Vmin => value * (ctx.viewport_width.min(ctx.viewport_height) / 100.0),
            Self::Vmax => value * (ctx.viewport_width.max(ctx.viewport_height) / 100.0),
            Self::Svw => value * (ctx.small_viewport_width / 100.0),
            Self::Svh => value * (ctx.small_viewport_height / 100.0),
            Self::Lvw => value * (ctx.large_viewport_width / 100.0),
            Self::Lvh => value * (ctx.large_viewport_height / 100.0),
            Self::Dvw => value * (ctx.dynamic_viewport_width / 100.0),
            Self::Dvh => value * (ctx.dynamic_viewport_height / 100.0),
            Self::Cqw => value * (ctx.container_width.unwrap_or(ctx.small_viewport_width) / 100.0),
            Self::Cqh => {
                value * (ctx.container_height.unwrap_or(ctx.small_viewport_height) / 100.0)
            }
            Self::Cqi => {
                let w = ctx.container_width.unwrap_or(ctx.small_viewport_width);
                let h = ctx.container_height.unwrap_or(ctx.small_viewport_height);
                let basis = if ctx.is_vertical_writing_mode { h } else { w };
                value * (basis / 100.0)
            }
            Self::Cqb => {
                let w = ctx.container_width.unwrap_or(ctx.small_viewport_width);
                let h = ctx.container_height.unwrap_or(ctx.small_viewport_height);
                let basis = if ctx.is_vertical_writing_mode { w } else { h };
                value * (basis / 100.0)
            }
            Self::Cqmin => {
                let w = ctx.container_width.unwrap_or(ctx.small_viewport_width);
                let h = ctx.container_height.unwrap_or(ctx.small_viewport_height);
                value * (w.min(h) / 100.0)
            }
            Self::Cqmax => {
                let w = ctx.container_width.unwrap_or(ctx.small_viewport_width);
                let h = ctx.container_height.unwrap_or(ctx.small_viewport_height);
                value * (w.max(h) / 100.0)
            }
            Self::Px | Self::Cm | Self::Mm | Self::Q | Self::In | Self::Pc | Self::Pt => {
                self.to_px_absolute(value).unwrap_or(value)
            }
        }
    }

    /// Returns `true` if this is a font-relative unit (`em`, `ex`, `ch`, `cap`, `ic`, `lh`).
    #[must_use]
    pub const fn is_element_font_relative(self) -> bool {
        matches!(
            self,
            Self::Em | Self::Ex | Self::Ch | Self::Cap | Self::Ic | Self::Lh
        )
    }
}

/// Angle units.
///
/// Spec: W3C CSS Values and Units Module Level 4 §7.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AngleUnit {
    /// Degrees (`deg`), 360 per full circle.
    Deg,
    /// Gradians (`grad`), 400 per full circle.
    Grad,
    /// Radians (`rad`), `2*PI` per full circle.
    Rad,
    /// Turns (`turn`), 1 per full circle.
    Turn,
}

impl AngleUnit {
    /// Parses a CSS angle unit identifier.
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "deg" => Some(Self::Deg),
            "grad" => Some(Self::Grad),
            "rad" => Some(Self::Rad),
            "turn" => Some(Self::Turn),
            _ => None,
        }
    }
}

/// A CSS `<angle>` value.
///
/// Spec: W3C CSS Values and Units Module Level 4 §7.1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Angle {
    /// Numeric value in `unit`.
    pub value: f64,
    /// Angle unit.
    pub unit: AngleUnit,
}

impl Angle {
    /// Creates an angle in degrees.
    #[must_use]
    pub const fn deg(value: f64) -> Self {
        Self {
            value,
            unit: AngleUnit::Deg,
        }
    }

    /// Converts this angle to degrees.
    #[must_use]
    pub fn to_degrees(self) -> f64 {
        match self.unit {
            AngleUnit::Deg => self.value,
            AngleUnit::Grad => self.value * 0.9,
            AngleUnit::Rad => self.value.to_degrees(),
            AngleUnit::Turn => self.value * 360.0,
        }
    }

    /// Converts this angle to radians.
    #[must_use]
    pub fn to_radians(self) -> f64 {
        self.to_degrees().to_radians()
    }

    /// Converts this angle to turns.
    #[must_use]
    pub fn to_turns(self) -> f64 {
        self.to_degrees() / 360.0
    }
}

/// Time units.
///
/// Spec: W3C CSS Values and Units Module Level 4 §7.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimeUnit {
    /// Seconds (`s`).
    S,
    /// Milliseconds (`ms`).
    Ms,
}

impl TimeUnit {
    /// Parses a CSS time unit identifier.
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "s" => Some(Self::S),
            "ms" => Some(Self::Ms),
            _ => None,
        }
    }
}

/// A CSS `<time>` value.
///
/// Spec: W3C CSS Values and Units Module Level 4 §7.2.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Time {
    /// Numeric value in `unit`.
    pub value: f64,
    /// Time unit.
    pub unit: TimeUnit,
}

impl Time {
    /// Converts this duration to seconds.
    #[must_use]
    pub fn to_seconds(self) -> f64 {
        match self.unit {
            TimeUnit::S => self.value,
            TimeUnit::Ms => self.value / 1000.0,
        }
    }

    /// Converts this duration to milliseconds.
    #[must_use]
    pub fn to_millis(self) -> f64 {
        match self.unit {
            TimeUnit::S => self.value * 1000.0,
            TimeUnit::Ms => self.value,
        }
    }
}

/// Resolution units.
///
/// Spec: W3C CSS Values and Units Module Level 4 §7.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResolutionUnit {
    /// Dots per inch (`dpi`).
    Dpi,
    /// Dots per centimeter (`dpcm`).
    Dpcm,
    /// Dots per CSS pixel (`dppx`).
    Dppx,
    /// Alias for `dppx` (`x`).
    X,
}

impl ResolutionUnit {
    /// Parses a CSS resolution unit identifier.
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "dpi" => Some(Self::Dpi),
            "dpcm" => Some(Self::Dpcm),
            "dppx" => Some(Self::Dppx),
            "x" => Some(Self::X),
            _ => None,
        }
    }
}

/// A CSS `<resolution>` value.
///
/// Spec: W3C CSS Values and Units Module Level 4 §7.4.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Resolution {
    /// Numeric value in `unit`.
    pub value: f64,
    /// Resolution unit.
    pub unit: ResolutionUnit,
}

impl Resolution {
    /// Converts this resolution to dots per CSS pixel (`dppx`).
    #[must_use]
    pub fn to_dppx(self) -> f64 {
        match self.unit {
            ResolutionUnit::Dppx | ResolutionUnit::X => self.value,
            ResolutionUnit::Dpi => self.value / 96.0,
            ResolutionUnit::Dpcm => self.value * (2.54 / 96.0),
        }
    }
}

/// Context for resolving relative CSS lengths, percentages, and math expressions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ValueContext {
    /// Layout viewport width in CSS px.
    pub viewport_width: f64,
    /// Layout viewport height in CSS px.
    pub viewport_height: f64,
    /// Small viewport width in CSS px (`svw`).
    pub small_viewport_width: f64,
    /// Small viewport height in CSS px (`svh`).
    pub small_viewport_height: f64,
    /// Large viewport width in CSS px (`lvw`).
    pub large_viewport_width: f64,
    /// Large viewport height in CSS px (`lvh`).
    pub large_viewport_height: f64,
    /// Dynamic viewport width in CSS px (`dvw`).
    pub dynamic_viewport_width: f64,
    /// Dynamic viewport height in CSS px (`dvh`).
    pub dynamic_viewport_height: f64,
    /// Current element computed `font-size` in CSS px.
    pub font_size: f64,
    /// Root element computed `font-size` in CSS px.
    pub root_font_size: f64,
    /// Current element used `line-height` in CSS px.
    pub line_height: f64,
    /// Root element used `line-height` in CSS px.
    pub root_line_height: f64,
    /// Optional percentage resolution basis in CSS px.
    pub percentage_basis: Option<f64>,
    /// Optional nearest query container width in CSS px.
    pub container_width: Option<f64>,
    /// Optional nearest query container height in CSS px.
    pub container_height: Option<f64>,
    /// Whether the element's writing mode is vertical (`vertical-rl` / `vertical-lr` / etc.).
    pub is_vertical_writing_mode: bool,
}

impl Default for ValueContext {
    fn default() -> Self {
        Self {
            viewport_width: 1280.0,
            viewport_height: 720.0,
            small_viewport_width: 1280.0,
            small_viewport_height: 720.0,
            large_viewport_width: 1280.0,
            large_viewport_height: 720.0,
            dynamic_viewport_width: 1280.0,
            dynamic_viewport_height: 720.0,
            font_size: 16.0,
            root_font_size: 16.0,
            line_height: 19.2,
            root_line_height: 19.2,
            percentage_basis: None,
            container_width: None,
            container_height: None,
            is_vertical_writing_mode: false,
        }
    }
}

impl ValueContext {
    /// Creates a `ValueContext` for the given viewport dimensions with default 16px typography.
    #[must_use]
    pub fn with_viewport(width: f64, height: f64) -> Self {
        Self {
            viewport_width: width,
            viewport_height: height,
            small_viewport_width: width,
            small_viewport_height: height,
            large_viewport_width: width,
            large_viewport_height: height,
            dynamic_viewport_width: width,
            dynamic_viewport_height: height,
            ..Self::default()
        }
    }
}

/// Errors produced when parsing CSS values or math expressions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueParseError {
    /// Input was empty where a value was expected.
    Empty,
    /// Unrecognized or unexpected token / syntax.
    InvalidSyntax,
    /// Missing required whitespace around `+` or `-` in `calc()` (CSS Values 4 §10.2).
    MissingOperatorWhitespace,
    /// Incompatible operand types (e.g. `calc(10px + 5)` or `calc(10px * 2px)`).
    TypeMismatch,
    /// Wrong argument count for a math function (e.g. `clamp()` requires 3 arguments).
    WrongArgCount,
    /// Unrecognized math function name.
    UnknownFunction,
}

impl fmt::Display for ValueParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("empty CSS value"),
            Self::InvalidSyntax => f.write_str("invalid CSS value syntax"),
            Self::MissingOperatorWhitespace => {
                f.write_str("missing whitespace around '+' or '-' in CSS math expression")
            }
            Self::TypeMismatch => f.write_str("incompatible types in CSS math expression"),
            Self::WrongArgCount => f.write_str("wrong argument count in CSS math function"),
            Self::UnknownFunction => f.write_str("unknown CSS math function"),
        }
    }
}

impl std::error::Error for ValueParseError {}

/// Static type inferred for a CSS math expression.
///
/// Spec: W3C CSS Values and Units Module Level 4 §10.7 (Type Checking).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CalcType {
    /// Unitless `<number>`.
    Number,
    /// Pure `<percentage>`.
    Percentage,
    /// Pure `<length>`.
    Length,
    /// Combined `<length-percentage>`.
    LengthPercentage,
    /// `<angle>`.
    Angle,
    /// `<time>`.
    Time,
    /// `<resolution>`.
    Resolution,
}

impl CalcType {
    /// Returns the unified type for `+`, `-`, `min()`, `max()`, and `clamp()`, if compatible.
    ///
    /// Spec: W3C CSS Values and Units Module Level 4 §10.7.1 (Adding types).
    #[must_use]
    pub const fn add_type(self, other: Self) -> Option<Self> {
        match (self, other) {
            (Self::Number, Self::Number) => Some(Self::Number),
            (Self::Percentage, Self::Percentage) => Some(Self::Percentage),
            (Self::Length, Self::Length) => Some(Self::Length),
            (
                Self::Length | Self::Percentage | Self::LengthPercentage,
                Self::Length | Self::Percentage | Self::LengthPercentage,
            ) => Some(Self::LengthPercentage),
            (Self::Angle, Self::Angle) => Some(Self::Angle),
            (Self::Time, Self::Time) => Some(Self::Time),
            (Self::Resolution, Self::Resolution) => Some(Self::Resolution),
            _ => None,
        }
    }

    /// Returns the resulting type for `*` (Values 4 §10.7.1: at least one operand is `<number>`).
    #[must_use]
    pub const fn mul_type(self, other: Self) -> Option<Self> {
        match (self, other) {
            (Self::Number, t) | (t, Self::Number) => Some(t),
            _ => None,
        }
    }

    /// Returns the resulting type for `/` (Values 4 §10.7.1: divisor is `<number>`, or equal pure
    /// units dividing to `<number>`).
    #[must_use]
    pub const fn div_type(self, other: Self) -> Option<Self> {
        match (self, other) {
            (t, Self::Number) => Some(t),
            (Self::Length, Self::Length)
            | (Self::Angle, Self::Angle)
            | (Self::Time, Self::Time)
            | (Self::Resolution, Self::Resolution)
            | (Self::Percentage, Self::Percentage) => Some(Self::Number),
            _ => None,
        }
    }
}

/// Evaluates a single `calc()`/`min()`/`max()`/`clamp()` function whose result
/// type is a pure `<number>` or a pure `<percentage>`.
///
/// Returns `(value, is_percentage)` where `value` is the raw evaluated scalar
/// (a percentage value such as `50.0` for `50%`, not yet divided by 100), or
/// `None` when the tokens are not exactly one such math function, the type
/// check fails, evaluation cannot complete, or the result is not finite.
/// Callers apply their own property policy (no clamping, clamping, scaling)
/// to the returned scalar.
///
/// Spec: CSS Values Level 4 §10 (math functions), §10.7 (type checking).
#[must_use]
pub fn resolve_math_number_or_percentage(values: &[ComponentValue]) -> Option<(f64, bool)> {
    let [ComponentValue::Function { name, value }] = trim_whitespace_slice(values) else {
        return None;
    };
    if !matches!(
        name.to_ascii_lowercase().as_str(),
        "calc" | "min" | "max" | "clamp"
    ) {
        return None;
    }
    let expr = CalcExpr::parse_function(name, value).ok()?;
    let (resolved, is_percentage) = match expr.calc_type().ok()? {
        CalcType::Number => (expr.resolve_number()?, false),
        CalcType::Percentage => (expr.resolve_percentage()?, true),
        _ => return None,
    };
    resolved.is_finite().then_some((resolved, is_percentage))
}

/// Abstract syntax tree for CSS Values Level 4 math functions (`calc`, `min`, `max`, `clamp`).
///
/// Spec: W3C CSS Values and Units Module Level 4 §10.
#[derive(Debug, Clone, PartialEq)]
pub enum CalcExpr {
    /// Unitless numeric literal.
    Number(f64),
    /// Percentage literal (e.g. `50.0` for `50%`).
    Percentage(f64),
    /// Length literal.
    Length(f64, LengthUnit),
    /// Angle literal.
    Angle(Angle),
    /// Time literal.
    Time(Time),
    /// Resolution literal.
    Resolution(Resolution),
    /// Addition (`lhs + rhs`).
    Add(Box<Self>, Box<Self>),
    /// Subtraction (`lhs - rhs`).
    Sub(Box<Self>, Box<Self>),
    /// Multiplication (`lhs * rhs`).
    Mul(Box<Self>, Box<Self>),
    /// Division (`lhs / rhs`).
    Div(Box<Self>, Box<Self>),
    /// `min(e1, e2, ...)`
    Min(Vec<Self>),
    /// `max(e1, e2, ...)`
    Max(Vec<Self>),
    /// `clamp(min, val, max)`
    Clamp {
        /// Lower bound.
        min: Box<Self>,
        /// Preferred value.
        val: Box<Self>,
        /// Upper bound.
        max: Box<Self>,
    },
}

impl CalcExpr {
    /// Parses a CSS math function (`calc`, `min`, `max`, `clamp`) from a string.
    ///
    /// # Errors
    /// Returns a [`ValueParseError`] if syntax or types are invalid.
    pub fn parse_str(input: &str) -> Result<Self, ValueParseError> {
        let values = parse_component_values_str(input);
        let trimmed = trim_whitespace_slice(&values);
        let [ComponentValue::Function { name, value }] = trimmed else {
            return Err(ValueParseError::InvalidSyntax);
        };
        Self::parse_function(name, value)
    }

    /// Parses a CSS math function from its function name and argument component values.
    ///
    /// Spec: W3C CSS Values and Units Module Level 4 §10.2–§10.3.
    ///
    /// # Errors
    /// Returns a [`ValueParseError`] if syntax or types fail type-checking.
    pub fn parse_function(name: &str, args: &[ComponentValue]) -> Result<Self, ValueParseError> {
        let lower = name.to_ascii_lowercase();
        let expr = match lower.as_str() {
            "calc" => parse_calc_sum(args)?,
            "min" => {
                let items = parse_comma_arg_list(args)?;
                if items.is_empty() {
                    return Err(ValueParseError::WrongArgCount);
                }
                Self::Min(items)
            }
            "max" => {
                let items = parse_comma_arg_list(args)?;
                if items.is_empty() {
                    return Err(ValueParseError::WrongArgCount);
                }
                Self::Max(items)
            }
            "clamp" => {
                let items = parse_comma_arg_list(args)?;
                if items.len() != 3 {
                    return Err(ValueParseError::WrongArgCount);
                }
                let mut iter = items.into_iter();
                let min = iter.next().ok_or(ValueParseError::WrongArgCount)?;
                let val = iter.next().ok_or(ValueParseError::WrongArgCount)?;
                let max = iter.next().ok_or(ValueParseError::WrongArgCount)?;
                Self::Clamp {
                    min: Box::new(min),
                    val: Box::new(val),
                    max: Box::new(max),
                }
            }
            "sibling-index" | "sibling-count" => {
                if !trim_whitespace_slice(args).is_empty() {
                    return Err(ValueParseError::WrongArgCount);
                }
                Self::Number(1.0)
            }
            _ => return Err(ValueParseError::UnknownFunction),
        };
        // Validate expression types per CSS Values 4 §10.7.
        let _ = expr.calc_type()?;
        Ok(expr)
    }

    /// Computes and validates the [`CalcType`] of this expression.
    ///
    /// Spec: W3C CSS Values and Units Module Level 4 §10.7.
    ///
    /// # Errors
    /// Returns [`ValueParseError::TypeMismatch`] if operands have incompatible types.
    pub fn calc_type(&self) -> Result<CalcType, ValueParseError> {
        match self {
            Self::Number(_) => Ok(CalcType::Number),
            Self::Percentage(_) => Ok(CalcType::Percentage),
            Self::Length(_, _) => Ok(CalcType::Length),
            Self::Angle(_) => Ok(CalcType::Angle),
            Self::Time(_) => Ok(CalcType::Time),
            Self::Resolution(_) => Ok(CalcType::Resolution),
            Self::Add(a, b) | Self::Sub(a, b) => a
                .calc_type()?
                .add_type(b.calc_type()?)
                .ok_or(ValueParseError::TypeMismatch),
            Self::Mul(a, b) => a
                .calc_type()?
                .mul_type(b.calc_type()?)
                .ok_or(ValueParseError::TypeMismatch),
            Self::Div(a, b) => a
                .calc_type()?
                .div_type(b.calc_type()?)
                .ok_or(ValueParseError::TypeMismatch),
            Self::Min(items) | Self::Max(items) => {
                let mut iter = items.iter();
                let first = iter.next().ok_or(ValueParseError::WrongArgCount)?;
                let mut acc = first.calc_type()?;
                for item in iter {
                    acc = acc
                        .add_type(item.calc_type()?)
                        .ok_or(ValueParseError::TypeMismatch)?;
                }
                Ok(acc)
            }
            Self::Clamp { min, val, max } => {
                let t = min
                    .calc_type()?
                    .add_type(val.calc_type()?)
                    .ok_or(ValueParseError::TypeMismatch)?;
                t.add_type(max.calc_type()?)
                    .ok_or(ValueParseError::TypeMismatch)
            }
        }
    }

    /// Simplifies constant subexpressions and folds canonical absolute units where possible.
    ///
    /// Spec: W3C CSS Values and Units Module Level 4 §10.8 (Simplification).
    #[must_use]
    pub fn simplify(&self) -> Self {
        match self {
            Self::Length(v, unit) => {
                if let Some(px) = unit.to_px_absolute(*v) {
                    Self::Length(px, LengthUnit::Px)
                } else {
                    Self::Length(*v, *unit)
                }
            }
            Self::Angle(a) => Self::Angle(Angle::deg(a.to_degrees())),
            Self::Time(t) => Self::Time(Time {
                value: t.to_seconds(),
                unit: TimeUnit::S,
            }),
            Self::Resolution(r) => Self::Resolution(Resolution {
                value: r.to_dppx(),
                unit: ResolutionUnit::Dppx,
            }),
            Self::Add(a, b) => simplify_add_sub(a.simplify(), b.simplify(), true),
            Self::Sub(a, b) => simplify_add_sub(a.simplify(), b.simplify(), false),
            Self::Mul(a, b) => simplify_mul(a.simplify(), b.simplify()),
            Self::Div(a, b) => simplify_div(a.simplify(), b.simplify()),
            Self::Min(items) => simplify_min_max(items, true),
            Self::Max(items) => simplify_min_max(items, false),
            Self::Clamp { min, val, max } => {
                let min_s = min.simplify();
                let val_s = val.simplify();
                let max_s = max.simplify();
                match (&min_s, &val_s, &max_s) {
                    (Self::Number(lo), Self::Number(v), Self::Number(hi)) => {
                        Self::Number(v.min(*hi).max(*lo))
                    }
                    (
                        Self::Length(lo, LengthUnit::Px),
                        Self::Length(v, LengthUnit::Px),
                        Self::Length(hi, LengthUnit::Px),
                    ) => Self::Length(v.min(*hi).max(*lo), LengthUnit::Px),
                    (Self::Percentage(lo), Self::Percentage(v), Self::Percentage(hi)) => {
                        Self::Percentage(v.min(*hi).max(*lo))
                    }
                    _ => Self::Clamp {
                        min: Box::new(min_s),
                        val: Box::new(val_s),
                        max: Box::new(max_s),
                    },
                }
            }
            other => other.clone(),
        }
    }

    /// Resolves a `<length>` or `<length-percentage>` math expression to CSS pixels.
    #[must_use]
    pub fn resolve_length(&self, ctx: &ValueContext) -> Option<f64> {
        let ty = self.calc_type().ok()?;
        if !matches!(
            ty,
            CalcType::Length | CalcType::Percentage | CalcType::LengthPercentage
        ) {
            return None;
        }
        self.eval_length_px(ctx)
    }

    /// Resolves a pure `<number>` math expression.
    #[must_use]
    pub fn resolve_number(&self) -> Option<f64> {
        if self.calc_type().ok()? != CalcType::Number {
            return None;
        }
        self.eval_scalar(EvalMode::Number)
    }

    /// Resolves a pure `<percentage>` math expression (returns percentage value, e.g. `50.0`).
    #[must_use]
    pub fn resolve_percentage(&self) -> Option<f64> {
        if self.calc_type().ok()? != CalcType::Percentage {
            return None;
        }
        self.eval_scalar(EvalMode::Percentage)
    }

    /// Resolves an `<angle>` math expression to degrees.
    #[must_use]
    pub fn resolve_angle_deg(&self) -> Option<f64> {
        if self.calc_type().ok()? != CalcType::Angle {
            return None;
        }
        self.eval_scalar(EvalMode::AngleDeg)
    }

    /// Resolves a `<time>` math expression to seconds.
    #[must_use]
    pub fn resolve_time_seconds(&self) -> Option<f64> {
        if self.calc_type().ok()? != CalcType::Time {
            return None;
        }
        self.eval_scalar(EvalMode::TimeSec)
    }

    /// Returns `true` if this expression contains any percentage literal.
    #[must_use]
    pub fn contains_percentage(&self) -> bool {
        match self {
            Self::Percentage(_) => true,
            Self::Add(a, b) | Self::Sub(a, b) | Self::Mul(a, b) | Self::Div(a, b) => {
                a.contains_percentage() || b.contains_percentage()
            }
            Self::Min(items) | Self::Max(items) => items.iter().any(Self::contains_percentage),
            Self::Clamp { min, val, max } => {
                min.contains_percentage() || val.contains_percentage() || max.contains_percentage()
            }
            Self::Number(_)
            | Self::Length(_, _)
            | Self::Angle(_)
            | Self::Time(_)
            | Self::Resolution(_) => false,
        }
    }

    fn eval_length_px(&self, ctx: &ValueContext) -> Option<f64> {
        match self {
            Self::Number(v) => Some(*v),
            Self::Length(v, unit) => Some(unit.resolve_px(*v, ctx)),
            Self::Percentage(p) => ctx.percentage_basis.map(|basis| basis * (*p / 100.0)),
            Self::Add(a, b) => Some(a.eval_length_px(ctx)? + b.eval_length_px(ctx)?),
            Self::Sub(a, b) => Some(a.eval_length_px(ctx)? - b.eval_length_px(ctx)?),
            Self::Mul(a, b) => Some(a.eval_length_px(ctx)? * b.eval_length_px(ctx)?),
            Self::Div(a, b) => Some(a.eval_length_px(ctx)? / b.eval_length_px(ctx)?),
            Self::Min(items) => {
                let mut best = f64::INFINITY;
                for item in items {
                    let v = item.eval_length_px(ctx)?;
                    if v < best {
                        best = v;
                    }
                }
                Some(best)
            }
            Self::Max(items) => {
                let mut best = f64::NEG_INFINITY;
                for item in items {
                    let v = item.eval_length_px(ctx)?;
                    if v > best {
                        best = v;
                    }
                }
                Some(best)
            }
            Self::Clamp { min, val, max } => {
                let lo = min.eval_length_px(ctx)?;
                let v = val.eval_length_px(ctx)?;
                let hi = max.eval_length_px(ctx)?;
                // Spec CSS Values 4 §10.3: clamp(MIN, VAL, MAX) == max(MIN, min(VAL, MAX))
                Some(v.min(hi).max(lo))
            }
            Self::Angle(_) | Self::Time(_) | Self::Resolution(_) => None,
        }
    }

    fn eval_scalar(&self, mode: EvalMode) -> Option<f64> {
        match self {
            Self::Number(v) => Some(*v),
            Self::Percentage(p) if matches!(mode, EvalMode::Percentage | EvalMode::Number) => {
                Some(*p)
            }
            Self::Angle(a) if matches!(mode, EvalMode::AngleDeg | EvalMode::Number) => {
                Some(a.to_degrees())
            }
            Self::Time(t) if matches!(mode, EvalMode::TimeSec | EvalMode::Number) => {
                Some(t.to_seconds())
            }
            Self::Length(v, u) if matches!(mode, EvalMode::Number) => u.to_px_absolute(*v),
            Self::Resolution(r) if matches!(mode, EvalMode::Number) => Some(r.to_dppx()),
            Self::Add(a, b) => Some(a.eval_scalar(mode)? + b.eval_scalar(mode)?),
            Self::Sub(a, b) => Some(a.eval_scalar(mode)? - b.eval_scalar(mode)?),
            Self::Mul(a, b) => Some(a.eval_scalar(mode)? * b.eval_scalar(mode)?),
            Self::Div(a, b) => {
                let lhs = a
                    .eval_scalar(EvalMode::Number)
                    .or_else(|| a.eval_scalar(mode))?;
                let rhs = b
                    .eval_scalar(EvalMode::Number)
                    .or_else(|| b.eval_scalar(mode))?;
                Some(lhs / rhs)
            }
            Self::Min(items) => {
                let mut best = f64::INFINITY;
                for item in items {
                    let v = item.eval_scalar(mode)?;
                    if v < best {
                        best = v;
                    }
                }
                Some(best)
            }
            Self::Max(items) => {
                let mut best = f64::NEG_INFINITY;
                for item in items {
                    let v = item.eval_scalar(mode)?;
                    if v > best {
                        best = v;
                    }
                }
                Some(best)
            }
            Self::Clamp { min, val, max } => {
                let lo = min.eval_scalar(mode)?;
                let v = val.eval_scalar(mode)?;
                let hi = max.eval_scalar(mode)?;
                Some(v.min(hi).max(lo))
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum EvalMode {
    Number,
    Percentage,
    AngleDeg,
    TimeSec,
}

fn simplify_add_sub(a: CalcExpr, b: CalcExpr, is_add: bool) -> CalcExpr {
    let op = |x: f64, y: f64| if is_add { x + y } else { x - y };
    match (a, b) {
        (CalcExpr::Number(x), CalcExpr::Number(y)) => CalcExpr::Number(op(x, y)),
        (CalcExpr::Percentage(x), CalcExpr::Percentage(y)) => CalcExpr::Percentage(op(x, y)),
        (CalcExpr::Length(x, ux), CalcExpr::Length(y, uy)) if ux == uy => {
            CalcExpr::Length(op(x, y), ux)
        }
        (CalcExpr::Angle(ax), CalcExpr::Angle(ay)) => {
            CalcExpr::Angle(Angle::deg(op(ax.to_degrees(), ay.to_degrees())))
        }
        (CalcExpr::Time(tx), CalcExpr::Time(ty)) => CalcExpr::Time(Time {
            value: op(tx.to_seconds(), ty.to_seconds()),
            unit: TimeUnit::S,
        }),
        (lhs, rhs) => {
            if is_add {
                CalcExpr::Add(Box::new(lhs), Box::new(rhs))
            } else {
                CalcExpr::Sub(Box::new(lhs), Box::new(rhs))
            }
        }
    }
}

fn simplify_mul(left: CalcExpr, right: CalcExpr) -> CalcExpr {
    match (left, right) {
        (CalcExpr::Number(lhs), CalcExpr::Number(rhs)) => CalcExpr::Number(lhs * rhs),
        (CalcExpr::Number(num), CalcExpr::Length(val, unit))
        | (CalcExpr::Length(val, unit), CalcExpr::Number(num)) => CalcExpr::Length(val * num, unit),
        (CalcExpr::Number(num), CalcExpr::Percentage(pct))
        | (CalcExpr::Percentage(pct), CalcExpr::Number(num)) => CalcExpr::Percentage(pct * num),
        (CalcExpr::Number(num), CalcExpr::Angle(ang))
        | (CalcExpr::Angle(ang), CalcExpr::Number(num)) => {
            CalcExpr::Angle(Angle::deg(ang.to_degrees() * num))
        }
        (CalcExpr::Number(num), CalcExpr::Time(time))
        | (CalcExpr::Time(time), CalcExpr::Number(num)) => CalcExpr::Time(Time {
            value: time.to_seconds() * num,
            unit: TimeUnit::S,
        }),
        (lhs, rhs) => CalcExpr::Mul(Box::new(lhs), Box::new(rhs)),
    }
}

fn simplify_div(left: CalcExpr, right: CalcExpr) -> CalcExpr {
    match (left, right) {
        (CalcExpr::Number(lhs), CalcExpr::Number(rhs)) => CalcExpr::Number(lhs / rhs),
        (CalcExpr::Length(val, unit), CalcExpr::Number(num)) => CalcExpr::Length(val / num, unit),
        (CalcExpr::Percentage(pct), CalcExpr::Number(num)) => CalcExpr::Percentage(pct / num),
        (CalcExpr::Length(lhs, unit_lhs), CalcExpr::Length(rhs, unit_rhs))
            if unit_lhs == unit_rhs =>
        {
            CalcExpr::Number(lhs / rhs)
        }
        (CalcExpr::Angle(ang), CalcExpr::Number(num)) => {
            CalcExpr::Angle(Angle::deg(ang.to_degrees() / num))
        }
        (CalcExpr::Time(time), CalcExpr::Number(num)) => CalcExpr::Time(Time {
            value: time.to_seconds() / num,
            unit: TimeUnit::S,
        }),
        (lhs, rhs) => CalcExpr::Div(Box::new(lhs), Box::new(rhs)),
    }
}

fn simplify_min_max(items: &[CalcExpr], is_min: bool) -> CalcExpr {
    let simplified: Vec<CalcExpr> = items.iter().map(CalcExpr::simplify).collect();
    if simplified.iter().all(|e| matches!(e, CalcExpr::Number(_))) {
        let mut acc = if is_min {
            f64::INFINITY
        } else {
            f64::NEG_INFINITY
        };
        for item in &simplified {
            if let CalcExpr::Number(v) = item {
                acc = if is_min { acc.min(*v) } else { acc.max(*v) };
            }
        }
        return CalcExpr::Number(acc);
    }
    if simplified
        .iter()
        .all(|e| matches!(e, CalcExpr::Length(_, LengthUnit::Px)))
    {
        let mut acc = if is_min {
            f64::INFINITY
        } else {
            f64::NEG_INFINITY
        };
        for item in &simplified {
            if let CalcExpr::Length(v, LengthUnit::Px) = item {
                acc = if is_min { acc.min(*v) } else { acc.max(*v) };
            }
        }
        return CalcExpr::Length(acc, LengthUnit::Px);
    }
    if simplified
        .iter()
        .all(|e| matches!(e, CalcExpr::Percentage(_)))
    {
        let mut acc = if is_min {
            f64::INFINITY
        } else {
            f64::NEG_INFINITY
        };
        for item in &simplified {
            if let CalcExpr::Percentage(v) = item {
                acc = if is_min { acc.min(*v) } else { acc.max(*v) };
            }
        }
        return CalcExpr::Percentage(acc);
    }
    if is_min {
        CalcExpr::Min(simplified)
    } else {
        CalcExpr::Max(simplified)
    }
}

fn parse_comma_arg_list(args: &[ComponentValue]) -> Result<Vec<CalcExpr>, ValueParseError> {
    let parts = split_top_level_commas(args);
    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        out.push(parse_calc_sum(part)?);
    }
    Ok(out)
}

/// Parses `<calc-sum> = <calc-product> [ [ '+' | '-' ] <calc-product> ]*`
/// enforcing required whitespace around `+` and `-` (CSS Values 4 §10.2).
fn parse_calc_sum(slice: &[ComponentValue]) -> Result<CalcExpr, ValueParseError> {
    let trimmed = trim_whitespace_slice(slice);
    if trimmed.is_empty() {
        return Err(ValueParseError::Empty);
    }

    // Split on top-level `+` or `-` Delim tokens, checking whitespace rules.
    let mut segments: Vec<(&[ComponentValue], Option<char>)> = Vec::new();
    let mut seg_start = 0;
    let mut pending_op: Option<char> = None;

    for (idx, cv) in trimmed.iter().enumerate() {
        if let ComponentValue::PreservedToken(Token::Delim(op @ ('+' | '-'))) = cv {
            // Spec §10.2: whitespace required before AND after '+' or '-'.
            let has_ws_before = idx > seg_start
                && matches!(
                    trimmed[idx - 1],
                    ComponentValue::PreservedToken(Token::Whitespace)
                );
            let has_ws_after = idx + 1 < trimmed.len()
                && matches!(
                    trimmed[idx + 1],
                    ComponentValue::PreservedToken(Token::Whitespace)
                );
            if !has_ws_before || !has_ws_after {
                return Err(ValueParseError::MissingOperatorWhitespace);
            }
            segments.push((&trimmed[seg_start..idx], pending_op));
            pending_op = Some(*op);
            seg_start = idx + 1;
        }
    }
    segments.push((&trimmed[seg_start..], pending_op));

    let mut iter = segments.into_iter();
    let (first_slice, _) = iter.next().ok_or(ValueParseError::Empty)?;
    let mut acc = parse_calc_product(first_slice)?;
    for (seg_slice, op) in iter {
        let rhs = parse_calc_product(seg_slice)?;
        acc = match op {
            Some('+') => CalcExpr::Add(Box::new(acc), Box::new(rhs)),
            Some('-') => CalcExpr::Sub(Box::new(acc), Box::new(rhs)),
            _ => return Err(ValueParseError::InvalidSyntax),
        };
    }
    Ok(acc)
}

/// Parses `<calc-product> = <calc-value> [ [ '*' | '/' ] <calc-value> ]*`.
fn parse_calc_product(slice: &[ComponentValue]) -> Result<CalcExpr, ValueParseError> {
    let trimmed = trim_whitespace_slice(slice);
    if trimmed.is_empty() {
        return Err(ValueParseError::Empty);
    }

    let mut segments: Vec<(&[ComponentValue], Option<char>)> = Vec::new();
    let mut seg_start = 0;
    let mut pending_op: Option<char> = None;

    for (idx, cv) in trimmed.iter().enumerate() {
        if let ComponentValue::PreservedToken(Token::Delim(op @ ('*' | '/'))) = cv {
            segments.push((&trimmed[seg_start..idx], pending_op));
            pending_op = Some(*op);
            seg_start = idx + 1;
        }
    }
    segments.push((&trimmed[seg_start..], pending_op));

    let mut iter = segments.into_iter();
    let (first_slice, _) = iter.next().ok_or(ValueParseError::Empty)?;
    let mut acc = parse_calc_value(first_slice)?;
    for (seg_slice, op) in iter {
        let rhs = parse_calc_value(seg_slice)?;
        acc = match op {
            Some('*') => CalcExpr::Mul(Box::new(acc), Box::new(rhs)),
            Some('/') => CalcExpr::Div(Box::new(acc), Box::new(rhs)),
            _ => return Err(ValueParseError::InvalidSyntax),
        };
    }
    Ok(acc)
}

/// Parses `<calc-value>` (number, percentage, dimension, math constant, nested parens, math fn).
fn parse_calc_value(slice: &[ComponentValue]) -> Result<CalcExpr, ValueParseError> {
    let trimmed = trim_whitespace_slice(slice);
    let [single] = trimmed else {
        return Err(ValueParseError::InvalidSyntax);
    };
    match single {
        ComponentValue::PreservedToken(Token::Number { value, .. }) => Ok(CalcExpr::Number(*value)),
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
            Ok(CalcExpr::Percentage(*value))
        }
        ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) => {
            if let Some(lu) = LengthUnit::from_ident(unit) {
                Ok(CalcExpr::Length(*value, lu))
            } else if let Some(au) = AngleUnit::from_ident(unit) {
                Ok(CalcExpr::Angle(Angle {
                    value: *value,
                    unit: au,
                }))
            } else if let Some(tu) = TimeUnit::from_ident(unit) {
                Ok(CalcExpr::Time(Time {
                    value: *value,
                    unit: tu,
                }))
            } else if let Some(ru) = ResolutionUnit::from_ident(unit) {
                Ok(CalcExpr::Resolution(Resolution {
                    value: *value,
                    unit: ru,
                }))
            } else {
                Err(ValueParseError::InvalidSyntax)
            }
        }
        ComponentValue::PreservedToken(Token::Ident(ident)) => {
            // Spec: W3C CSS Values and Units Level 4 §10.6 (Mathematical constants).
            match ident.to_ascii_lowercase().as_str() {
                "pi" => Ok(CalcExpr::Number(std::f64::consts::PI)),
                "e" => Ok(CalcExpr::Number(std::f64::consts::E)),
                "infinity" => Ok(CalcExpr::Number(f64::INFINITY)),
                "-infinity" => Ok(CalcExpr::Number(f64::NEG_INFINITY)),
                "nan" => Ok(CalcExpr::Number(f64::NAN)),
                _ => Err(ValueParseError::InvalidSyntax),
            }
        }
        ComponentValue::SimpleBlock {
            kind: BlockKind::Paren,
            value,
        } => parse_calc_sum(value),
        ComponentValue::Function { name, value } => CalcExpr::parse_function(name, value),
        _ => Err(ValueParseError::InvalidSyntax),
    }
}

/// A CSS `<length-percentage>` value (length, percentage, or math expression).
#[derive(Debug, Clone, PartialEq)]
pub enum LengthPercentage {
    /// Explicit length with unit.
    Length(f64, LengthUnit),
    /// Percentage (`50.0` = `50%`).
    Percentage(f64),
    /// Math function (`calc()`, `min()`, `max()`, `clamp()`).
    Calc(CalcExpr),
}

impl LengthPercentage {
    /// Parses a `<length-percentage>` from a slice of component values.
    ///
    /// # Errors
    /// Returns [`ValueParseError`] if the slice is not a valid length, percentage, or math expr.
    pub fn parse(values: &[ComponentValue]) -> Result<Self, ValueParseError> {
        let trimmed = trim_whitespace_slice(values);
        let [single] = trimmed else {
            return Err(ValueParseError::InvalidSyntax);
        };
        match single {
            ComponentValue::PreservedToken(Token::Number { value, .. }) if *value == 0.0 => {
                Ok(Self::Length(0.0, LengthUnit::Px))
            }
            ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) => {
                let lu = LengthUnit::from_ident(unit).ok_or(ValueParseError::InvalidSyntax)?;
                Ok(Self::Length(*value, lu))
            }
            ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
                Ok(Self::Percentage(*value))
            }
            ComponentValue::Function { name, value } => {
                let expr = CalcExpr::parse_function(name, value)?;
                match expr.calc_type()? {
                    CalcType::Length | CalcType::Percentage | CalcType::LengthPercentage => {
                        Ok(Self::Calc(expr.simplify()))
                    }
                    _ => Err(ValueParseError::TypeMismatch),
                }
            }
            _ => Err(ValueParseError::InvalidSyntax),
        }
    }

    /// Resolves this value to CSS pixels using `ctx`.
    #[must_use]
    pub fn resolve(&self, ctx: &ValueContext) -> Option<f64> {
        match self {
            Self::Length(v, unit) => Some(unit.resolve_px(*v, ctx)),
            Self::Percentage(p) => ctx.percentage_basis.map(|b| b * (*p / 100.0)),
            Self::Calc(expr) => expr.resolve_length(ctx),
        }
    }
}

/// Parses a single CSS `<length>` (including unitless `0` and length `calc()`).
///
/// # Errors
/// Returns [`ValueParseError`] if not a valid `<length>`.
pub fn parse_length(values: &[ComponentValue]) -> Result<LengthPercentage, ValueParseError> {
    let lp = LengthPercentage::parse(values)?;
    match &lp {
        LengthPercentage::Length(_, _) => Ok(lp),
        LengthPercentage::Calc(expr) if expr.calc_type()? == CalcType::Length => Ok(lp),
        _ => Err(ValueParseError::TypeMismatch),
    }
}

/// Parses a single CSS `<angle>` (or angle math function).
///
/// # Errors
/// Returns [`ValueParseError`] if not a valid `<angle>`.
pub fn parse_angle(values: &[ComponentValue]) -> Result<Angle, ValueParseError> {
    let trimmed = trim_whitespace_slice(values);
    let [single] = trimmed else {
        return Err(ValueParseError::InvalidSyntax);
    };
    match single {
        ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) => {
            let au = AngleUnit::from_ident(unit).ok_or(ValueParseError::InvalidSyntax)?;
            Ok(Angle {
                value: *value,
                unit: au,
            })
        }
        ComponentValue::Function { name, value } => {
            let expr = CalcExpr::parse_function(name, value)?;
            let deg = expr
                .resolve_angle_deg()
                .ok_or(ValueParseError::TypeMismatch)?;
            Ok(Angle::deg(deg))
        }
        _ => Err(ValueParseError::InvalidSyntax),
    }
}

/// Parses a single CSS `<time>` (or time math function).
///
/// # Errors
/// Returns [`ValueParseError`] if not a valid `<time>`.
pub fn parse_time(values: &[ComponentValue]) -> Result<Time, ValueParseError> {
    let trimmed = trim_whitespace_slice(values);
    let [single] = trimmed else {
        return Err(ValueParseError::InvalidSyntax);
    };
    match single {
        ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) => {
            let tu = TimeUnit::from_ident(unit).ok_or(ValueParseError::InvalidSyntax)?;
            Ok(Time {
                value: *value,
                unit: tu,
            })
        }
        ComponentValue::Function { name, value } => {
            let expr = CalcExpr::parse_function(name, value)?;
            let secs = expr
                .resolve_time_seconds()
                .ok_or(ValueParseError::TypeMismatch)?;
            Ok(Time {
                value: secs,
                unit: TimeUnit::S,
            })
        }
        _ => Err(ValueParseError::InvalidSyntax),
    }
}

/// Parses a single CSS `<resolution>`.
///
/// # Errors
/// Returns [`ValueParseError`] if not a valid `<resolution>`.
pub fn parse_resolution(values: &[ComponentValue]) -> Result<Resolution, ValueParseError> {
    let trimmed = trim_whitespace_slice(values);
    let [single] = trimmed else {
        return Err(ValueParseError::InvalidSyntax);
    };
    match single {
        ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) if *value >= 0.0 => {
            let ru = ResolutionUnit::from_ident(unit).ok_or(ValueParseError::InvalidSyntax)?;
            Ok(Resolution {
                value: *value,
                unit: ru,
            })
        }
        _ => Err(ValueParseError::InvalidSyntax),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx_eq(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn resolves_all_length_unit_families() {
        let mut ctx = ValueContext::with_viewport(1000.0, 500.0);
        ctx.font_size = 20.0;
        ctx.root_font_size = 16.0;
        ctx.line_height = 30.0;
        ctx.root_line_height = 24.0;
        ctx.container_width = Some(400.0);
        ctx.container_height = Some(200.0);

        assert!(approx_eq(LengthUnit::In.resolve_px(1.0, &ctx), 96.0));
        assert!(approx_eq(LengthUnit::Pt.resolve_px(72.0, &ctx), 96.0));
        assert!(approx_eq(LengthUnit::Pc.resolve_px(1.0, &ctx), 16.0));
        assert!(approx_eq(LengthUnit::Em.resolve_px(2.0, &ctx), 40.0));
        assert!(approx_eq(LengthUnit::Rem.resolve_px(2.0, &ctx), 32.0));
        assert!(approx_eq(LengthUnit::Lh.resolve_px(1.0, &ctx), 30.0));
        assert!(approx_eq(LengthUnit::Rlh.resolve_px(1.0, &ctx), 24.0));
        assert!(approx_eq(LengthUnit::Vw.resolve_px(10.0, &ctx), 100.0));
        assert!(approx_eq(LengthUnit::Vh.resolve_px(10.0, &ctx), 50.0));
        assert!(approx_eq(LengthUnit::Vmin.resolve_px(10.0, &ctx), 50.0));
        assert!(approx_eq(LengthUnit::Vmax.resolve_px(10.0, &ctx), 100.0));
        assert!(approx_eq(LengthUnit::Cqw.resolve_px(50.0, &ctx), 200.0));
        assert!(approx_eq(LengthUnit::Cqh.resolve_px(50.0, &ctx), 100.0));
        assert!(approx_eq(LengthUnit::Cqmin.resolve_px(50.0, &ctx), 100.0));
        assert!(approx_eq(LengthUnit::Cqmax.resolve_px(50.0, &ctx), 200.0));
    }

    #[test]
    fn parses_simplifies_and_resolves_calc_min_max_clamp() -> Result<(), ValueParseError> {
        let mut ctx = ValueContext::with_viewport(1000.0, 800.0);
        ctx.percentage_basis = Some(500.0);

        let calc = CalcExpr::parse_str("calc(50% - 20px * 2 + 1rem)")?;
        let val = calc.resolve_length(&ctx);
        // 250 - 40 + 16 = 226
        assert!(val.is_some_and(|v| approx_eq(v, 226.0)));

        let clamped = CalcExpr::parse_str("clamp(100px, 50%, 200px)")?;
        assert!(
            clamped
                .resolve_length(&ctx)
                .is_some_and(|v| approx_eq(v, 200.0))
        );

        let mn = CalcExpr::parse_str("min(10vw, 80px)")?;
        assert!(mn.resolve_length(&ctx).is_some_and(|v| approx_eq(v, 80.0)));

        let mx = CalcExpr::parse_str("max(10vw, 80px)")?;
        assert!(mx.resolve_length(&ctx).is_some_and(|v| approx_eq(v, 100.0)));

        // Constant folding
        let folded = CalcExpr::parse_str("calc(1in + 4px)")?.simplify();
        assert_eq!(folded, CalcExpr::Length(100.0, LengthUnit::Px));

        // Type mismatch & whitespace enforcement
        assert_eq!(
            CalcExpr::parse_str("calc(10px + 5)"),
            Err(ValueParseError::TypeMismatch)
        );
        assert_eq!(
            CalcExpr::parse_str("calc(10px+ 5px)"),
            Err(ValueParseError::MissingOperatorWhitespace)
        );
        Ok(())
    }

    #[test]
    fn converts_angles_times_and_resolutions() {
        assert!(approx_eq(
            Angle {
                value: 0.5,
                unit: AngleUnit::Turn
            }
            .to_degrees(),
            180.0
        ));
        assert!(approx_eq(
            Angle {
                value: 200.0,
                unit: AngleUnit::Grad
            }
            .to_degrees(),
            180.0
        ));
        assert!(approx_eq(
            Time {
                value: 250.0,
                unit: TimeUnit::Ms
            }
            .to_seconds(),
            0.25
        ));
        assert!(approx_eq(
            Resolution {
                value: 192.0,
                unit: ResolutionUnit::Dpi
            }
            .to_dppx(),
            2.0
        ));
    }
}
