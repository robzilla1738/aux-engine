//! CSS Values & Units Level 4: lengths, angles, times, resolutions, and math functions
//! (`calc()`, `min()`, `max()`, `clamp()`, trigonometric, exponential, sign-related,
//! stepped-value, and tree-counting functions).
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
    /// x-height of the root element's font (`rex`).
    Rex,
    /// Cap height of the root element's font (`rcap`).
    Rcap,
    /// Advance measure of the root element's font zero glyph (`rch`).
    Rch,
    /// Ideographic advance measure of the root element's font (`ric`).
    Ric,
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
            "rex" => Some(Self::Rex),
            "rcap" => Some(Self::Rcap),
            "rch" => Some(Self::Rch),
            "ric" => Some(Self::Ric),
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

    /// Canonical lowercase CSS unit identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Px => "px",
            Self::Cm => "cm",
            Self::Mm => "mm",
            Self::Q => "q",
            Self::In => "in",
            Self::Pc => "pc",
            Self::Pt => "pt",
            Self::Em => "em",
            Self::Rem => "rem",
            Self::Ex => "ex",
            Self::Ch => "ch",
            Self::Cap => "cap",
            Self::Ic => "ic",
            Self::Rex => "rex",
            Self::Rcap => "rcap",
            Self::Rch => "rch",
            Self::Ric => "ric",
            Self::Lh => "lh",
            Self::Rlh => "rlh",
            Self::Vw => "vw",
            Self::Vh => "vh",
            Self::Vi => "vi",
            Self::Vb => "vb",
            Self::Vmin => "vmin",
            Self::Vmax => "vmax",
            Self::Svw => "svw",
            Self::Svh => "svh",
            Self::Lvw => "lvw",
            Self::Lvh => "lvh",
            Self::Dvw => "dvw",
            Self::Dvh => "dvh",
            Self::Cqw => "cqw",
            Self::Cqh => "cqh",
            Self::Cqi => "cqi",
            Self::Cqb => "cqb",
            Self::Cqmin => "cqmin",
            Self::Cqmax => "cqmax",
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
            Self::Em => value * ctx.font_size,
            Self::Ic => value * (ctx.font_size * ctx.element_metrics.ic_advance.unwrap_or(1.0)),
            Self::Rem => value * ctx.root_font_size,
            Self::Ric => value * (ctx.root_font_size * ctx.root_metrics.ic_advance.unwrap_or(1.0)),
            Self::Ex => value * (ctx.font_size * ctx.element_metrics.x_height.unwrap_or(0.5)),
            Self::Ch => value * (ctx.font_size * ctx.element_metrics.ch_advance.unwrap_or(0.5)),
            Self::Cap => value * (ctx.font_size * ctx.element_metrics.cap_height.unwrap_or(0.7)),
            Self::Rex => value * (ctx.root_font_size * ctx.root_metrics.x_height.unwrap_or(0.5)),
            Self::Rch => value * (ctx.root_font_size * ctx.root_metrics.ch_advance.unwrap_or(0.5)),
            Self::Rcap => value * (ctx.root_font_size * ctx.root_metrics.cap_height.unwrap_or(0.7)),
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

    /// Returns `true` for the units whose size comes from glyph metrics
    /// (CSS Values 4 §6.1.1).
    #[must_use]
    pub const fn is_font_metric(self) -> bool {
        matches!(
            self,
            Self::Ex
                | Self::Cap
                | Self::Ch
                | Self::Ic
                | Self::Rex
                | Self::Rcap
                | Self::Rch
                | Self::Ric
        )
    }

    /// Returns `true` for root font-relative metric units (`rex`, `rcap`,
    /// `rch`, `ric`) that measure the root element's font.
    ///
    /// Spec: CSS Values 4 §6.1.1.
    #[must_use]
    pub const fn is_root_font_relative(self) -> bool {
        matches!(self, Self::Rex | Self::Rcap | Self::Rch | Self::Ric)
    }

    /// Returns `true` if this is a viewport-percentage length unit (CSS Values 4 §5.1.2).
    #[must_use]
    pub const fn is_viewport_relative(self) -> bool {
        matches!(
            self,
            Self::Vw
                | Self::Vh
                | Self::Vi
                | Self::Vb
                | Self::Vmin
                | Self::Vmax
                | Self::Svw
                | Self::Svh
                | Self::Lvw
                | Self::Lvh
                | Self::Dvw
                | Self::Dvh
        )
    }

    /// Returns `true` if this unit requires layout/typography context to resolve to `px`.
    #[must_use]
    pub const fn is_relative(self) -> bool {
        !matches!(
            self,
            Self::Px | Self::Cm | Self::Mm | Self::Q | Self::In | Self::Pc | Self::Pt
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
        match self.unit {
            AngleUnit::Rad => self.value,
            _ => self.to_degrees().to_radians(),
        }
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

/// Ratios of the root element's font metrics to its computed font size.
///
/// Spec: CSS Values and Units 4 §6.1.1. Layout and style pass these measured
/// ratios to [`ValueContext`] so `rex`, `rcap`, `rch`, and `ric` resolve
/// against the root element's first available font rather than fixed fallback
/// ratios. `None` means the metric was unmeasurable and uses the spec fallback.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RootFontMetrics {
    /// Root `x-height` as a fraction of the root font size (`rex`).
    pub x_height: Option<f64>,
    /// Root cap height as a fraction of the root font size (`rcap`).
    pub cap_height: Option<f64>,
    /// Root `0` glyph advance as a fraction of the root font size (`rch`).
    pub ch_advance: Option<f64>,
    /// Root ideographic advance as a fraction of the root font size (`ric`).
    pub ic_advance: Option<f64>,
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
    /// Measured metrics of the root element's font for root-relative units.
    pub root_metrics: RootFontMetrics,
    /// Measured metrics of the current element's font for element-relative
    /// units (`ex`, `cap`, `ch`, `ic`). `None` fields keep initial fallback ratios.
    pub element_metrics: RootFontMetrics,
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
            root_metrics: RootFontMetrics::default(),
            element_metrics: RootFontMetrics::default(),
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

/// Rounding strategy for CSS Values Level 4 `round()`.
///
/// Spec: W3C CSS Values and Units Module Level 4 §10.3 (Stepped Value Functions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RoundingStrategy {
    /// Round to nearest multiple of B, ties toward `+∞` (`nearest`, default).
    #[default]
    Nearest,
    /// Round toward `+∞` (`up`).
    Up,
    /// Round toward `-∞` (`down`).
    Down,
    /// Round toward `0` (`to-zero`).
    ToZero,
}

impl RoundingStrategy {
    /// Parses a rounding-strategy keyword.
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "nearest" => Some(Self::Nearest),
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            "to-zero" => Some(Self::ToZero),
            _ => None,
        }
    }

    /// Canonical CSS keyword for this strategy.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nearest => "nearest",
            Self::Up => "up",
            Self::Down => "down",
            Self::ToZero => "to-zero",
        }
    }
}

/// Tree-counting math functions (`sibling-index()`, `sibling-count()`).
///
/// Spec: W3C CSS Values and Units Module Level 5 §9.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TreeCountFn {
    /// `sibling-index()`
    SiblingIndex,
    /// `sibling-count()`
    SiblingCount,
}

impl TreeCountFn {
    /// Canonical CSS function name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SiblingIndex => "sibling-index",
            Self::SiblingCount => "sibling-count",
        }
    }
}

/// Returns `true` if `name` is a recognized CSS math function name.
#[must_use]
pub fn is_math_function_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "calc"
            | "min"
            | "max"
            | "clamp"
            | "sin"
            | "cos"
            | "tan"
            | "asin"
            | "acos"
            | "atan"
            | "atan2"
            | "pow"
            | "sqrt"
            | "hypot"
            | "log"
            | "exp"
            | "abs"
            | "sign"
            | "round"
            | "mod"
            | "rem"
            | "sibling-index"
            | "sibling-count"
    )
}

/// Evaluates a single CSS math function whose result type is a pure `<number>`
/// or a pure `<percentage>` and has no unresolved context dependency.
///
/// Spec: CSS Values Level 4 §10 (math functions), §10.7 (type checking).
#[must_use]
pub fn resolve_math_number_or_percentage(values: &[ComponentValue]) -> Option<(f64, bool)> {
    let [ComponentValue::Function { name, value }] = trim_whitespace_slice(values) else {
        return None;
    };
    if !is_math_function_name(name) {
        return None;
    }
    let expr = CalcExpr::parse_function(name, value).ok()?;
    if expr.has_context_dependency() {
        return None;
    }
    let (resolved, is_percentage) = match expr.calc_type().ok()? {
        CalcType::Number => (expr.resolve_number()?, false),
        CalcType::Percentage => (expr.resolve_percentage()?, true),
        _ => return None,
    };
    resolved.is_finite().then_some((resolved, is_percentage))
}

/// Abstract syntax tree for CSS Values Level 4/5 math functions.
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
    /// `sin(x)`
    Sin(Box<Self>),
    /// `cos(x)`
    Cos(Box<Self>),
    /// `tan(x)`
    Tan(Box<Self>),
    /// `asin(x)`
    Asin(Box<Self>),
    /// `acos(x)`
    Acos(Box<Self>),
    /// `atan(x)`
    Atan(Box<Self>),
    /// `atan2(y, x)`
    Atan2(Box<Self>, Box<Self>),
    /// `pow(x, y)`
    Pow(Box<Self>, Box<Self>),
    /// `sqrt(x)`
    Sqrt(Box<Self>),
    /// `hypot(e1, e2, ...)`
    Hypot(Vec<Self>),
    /// `log(x [, base])`
    Log(Box<Self>, Option<Box<Self>>),
    /// `exp(x)`
    Exp(Box<Self>),
    /// `abs(x)`
    Abs(Box<Self>),
    /// `sign(x)`
    Sign(Box<Self>),
    /// `round([strategy,] a [, b])`
    Round(RoundingStrategy, Box<Self>, Option<Box<Self>>),
    /// `mod(a, b)`
    Mod(Box<Self>, Box<Self>),
    /// `rem(a, b)`
    Rem(Box<Self>, Box<Self>),
    /// `sibling-index()` or `sibling-count()`
    TreeCount(TreeCountFn),
    /// Bound contextual variable (e.g. relative-color channel keyword `r`, `g`, `b`, `l`, `alpha`).
    ChannelVar(String),
}

impl CalcExpr {
    /// Parses a CSS math function from a string.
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
    /// Spec: W3C CSS Values and Units Module Level 4 §10.2–§10.6.
    ///
    /// # Errors
    /// Returns a [`ValueParseError`] if syntax or types fail type-checking.
    pub fn parse_function(name: &str, args: &[ComponentValue]) -> Result<Self, ValueParseError> {
        Self::parse_function_with_vars(name, args, &[])
    }

    /// Parses a CSS math function allowing contextual numeric channel keywords (such as
    /// CSS Color Level 5 relative-color channel identifiers `r`, `g`, `b`, `h`, `s`, `l`, `alpha`).
    ///
    /// Spec: W3C CSS Values and Units Module Level 4 §10 & CSS Color Module Level 5 §4.1.
    ///
    /// # Errors
    /// Returns a [`ValueParseError`] if syntax or types fail type-checking.
    #[allow(clippy::too_many_lines)]
    pub fn parse_function_with_vars(
        name: &str,
        args: &[ComponentValue],
        allowed_vars: &[&str],
    ) -> Result<Self, ValueParseError> {
        let lower = name.to_ascii_lowercase();
        let parse_one = |slice: &[ComponentValue]| -> Result<Self, ValueParseError> {
            let parts = split_top_level_commas(slice);
            if parts.len() != 1 {
                return Err(ValueParseError::WrongArgCount);
            }
            parse_calc_sum(parts[0], allowed_vars)
        };
        let parse_two = |slice: &[ComponentValue]| -> Result<(Self, Self), ValueParseError> {
            let parts = split_top_level_commas(slice);
            if parts.len() != 2 {
                return Err(ValueParseError::WrongArgCount);
            }
            Ok((
                parse_calc_sum(parts[0], allowed_vars)?,
                parse_calc_sum(parts[1], allowed_vars)?,
            ))
        };
        let expr = match lower.as_str() {
            "calc" => parse_one(args)?,
            "min" => {
                let items = parse_comma_arg_list(args, allowed_vars)?;
                if items.is_empty() {
                    return Err(ValueParseError::WrongArgCount);
                }
                Self::Min(items)
            }
            "max" => {
                let items = parse_comma_arg_list(args, allowed_vars)?;
                if items.is_empty() {
                    return Err(ValueParseError::WrongArgCount);
                }
                Self::Max(items)
            }
            "clamp" => {
                let items = parse_comma_arg_list(args, allowed_vars)?;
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
            "sin" => Self::Sin(Box::new(parse_one(args)?)),
            "cos" => Self::Cos(Box::new(parse_one(args)?)),
            "tan" => Self::Tan(Box::new(parse_one(args)?)),
            "asin" => Self::Asin(Box::new(parse_one(args)?)),
            "acos" => Self::Acos(Box::new(parse_one(args)?)),
            "atan" => Self::Atan(Box::new(parse_one(args)?)),
            "atan2" => {
                let (y, x) = parse_two(args)?;
                Self::Atan2(Box::new(y), Box::new(x))
            }
            "pow" => {
                let (x, y) = parse_two(args)?;
                Self::Pow(Box::new(x), Box::new(y))
            }
            "sqrt" => Self::Sqrt(Box::new(parse_one(args)?)),
            "exp" => Self::Exp(Box::new(parse_one(args)?)),
            "log" => {
                let parts = split_top_level_commas(args);
                match parts.as_slice() {
                    [only] => Self::Log(Box::new(parse_calc_sum(only, allowed_vars)?), None),
                    [first, second] => Self::Log(
                        Box::new(parse_calc_sum(first, allowed_vars)?),
                        Some(Box::new(parse_calc_sum(second, allowed_vars)?)),
                    ),
                    _ => return Err(ValueParseError::WrongArgCount),
                }
            }
            "hypot" => {
                let items = parse_comma_arg_list(args, allowed_vars)?;
                if items.is_empty() {
                    return Err(ValueParseError::WrongArgCount);
                }
                Self::Hypot(items)
            }
            "abs" => Self::Abs(Box::new(parse_one(args)?)),
            "sign" => Self::Sign(Box::new(parse_one(args)?)),
            "round" => parse_round_fn(args, allowed_vars)?,
            "mod" => {
                let (a, b) = parse_two(args)?;
                Self::Mod(Box::new(a), Box::new(b))
            }
            "rem" => {
                let (a, b) = parse_two(args)?;
                Self::Rem(Box::new(a), Box::new(b))
            }
            "sibling-index" => {
                if !trim_whitespace_slice(args).is_empty() {
                    return Err(ValueParseError::WrongArgCount);
                }
                Self::TreeCount(TreeCountFn::SiblingIndex)
            }
            "sibling-count" => {
                if !trim_whitespace_slice(args).is_empty() {
                    return Err(ValueParseError::WrongArgCount);
                }
                Self::TreeCount(TreeCountFn::SiblingCount)
            }
            _ => return Err(ValueParseError::UnknownFunction),
        };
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
            Self::Number(_) | Self::TreeCount(_) | Self::ChannelVar(_) => Ok(CalcType::Number),
            Self::Percentage(_) => Ok(CalcType::Percentage),
            Self::Length(_, _) => Ok(CalcType::Length),
            Self::Angle(_) => Ok(CalcType::Angle),
            Self::Time(_) => Ok(CalcType::Time),
            Self::Resolution(_) => Ok(CalcType::Resolution),
            Self::Add(a, b) | Self::Sub(a, b) | Self::Mod(a, b) | Self::Rem(a, b) => a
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
            Self::Min(items) | Self::Max(items) | Self::Hypot(items) => {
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
            Self::Sin(x) | Self::Cos(x) | Self::Tan(x) => match x.calc_type()? {
                CalcType::Number | CalcType::Angle => Ok(CalcType::Number),
                _ => Err(ValueParseError::TypeMismatch),
            },
            Self::Asin(x) | Self::Acos(x) | Self::Atan(x) => match x.calc_type()? {
                CalcType::Number => Ok(CalcType::Angle),
                _ => Err(ValueParseError::TypeMismatch),
            },
            Self::Atan2(y, x) => {
                let _ = y
                    .calc_type()?
                    .add_type(x.calc_type()?)
                    .ok_or(ValueParseError::TypeMismatch)?;
                Ok(CalcType::Angle)
            }
            Self::Pow(x, y) => match (x.calc_type()?, y.calc_type()?) {
                (CalcType::Number, CalcType::Number) => Ok(CalcType::Number),
                _ => Err(ValueParseError::TypeMismatch),
            },
            Self::Sqrt(x) | Self::Exp(x) => match x.calc_type()? {
                CalcType::Number => Ok(CalcType::Number),
                _ => Err(ValueParseError::TypeMismatch),
            },
            Self::Log(x, base) => {
                if x.calc_type()? != CalcType::Number {
                    return Err(ValueParseError::TypeMismatch);
                }
                if let Some(b) = base
                    && b.calc_type()? != CalcType::Number
                {
                    return Err(ValueParseError::TypeMismatch);
                }
                Ok(CalcType::Number)
            }
            Self::Abs(x) => x.calc_type(),
            Self::Sign(x) => {
                let _ = x.calc_type()?;
                Ok(CalcType::Number)
            }
            Self::Round(_, a, b_opt) => {
                let ta = a.calc_type()?;
                match b_opt {
                    None => {
                        if ta == CalcType::Number {
                            Ok(CalcType::Number)
                        } else {
                            Err(ValueParseError::TypeMismatch)
                        }
                    }
                    Some(b) => ta
                        .add_type(b.calc_type()?)
                        .ok_or(ValueParseError::TypeMismatch),
                }
            }
        }
    }

    /// Returns `true` if evaluating this expression depends on layout, font, tree, or channel context
    /// (so specified-value serialization cannot fold it eagerly).
    #[must_use]
    pub fn has_context_dependency(&self) -> bool {
        match self {
            Self::Number(_)
            | Self::Percentage(_)
            | Self::Angle(_)
            | Self::Time(_)
            | Self::Resolution(_) => false,
            Self::Length(_, unit) => unit.is_relative(),
            Self::TreeCount(_) | Self::ChannelVar(_) => true,
            Self::Add(a, b)
            | Self::Sub(a, b)
            | Self::Mul(a, b)
            | Self::Div(a, b)
            | Self::Atan2(a, b)
            | Self::Pow(a, b)
            | Self::Mod(a, b)
            | Self::Rem(a, b) => a.has_context_dependency() || b.has_context_dependency(),
            Self::Min(items) | Self::Max(items) | Self::Hypot(items) => {
                items.iter().any(Self::has_context_dependency)
            }
            Self::Clamp { min, val, max } => {
                min.has_context_dependency()
                    || val.has_context_dependency()
                    || max.has_context_dependency()
            }
            Self::Sin(x)
            | Self::Cos(x)
            | Self::Tan(x)
            | Self::Asin(x)
            | Self::Acos(x)
            | Self::Atan(x)
            | Self::Sqrt(x)
            | Self::Exp(x)
            | Self::Abs(x)
            | Self::Sign(x) => x.has_context_dependency(),
            Self::Log(x, b) | Self::Round(_, x, b) => {
                x.has_context_dependency() || b.as_deref().is_some_and(Self::has_context_dependency)
            }
        }
    }

    /// Simplifies constant subexpressions and folds canonical absolute units where possible.
    ///
    /// Spec: W3C CSS Values and Units Module Level 4 §10.8 (Simplification).
    #[must_use]
    pub fn simplify(&self) -> Self {
        if !self.has_context_dependency()
            && let Some((v, ty)) = self.eval_typed(&ValueContext::default(), &|_| 0.0)
        {
            match ty {
                CalcType::Number => return Self::Number(v),
                CalcType::Percentage => return Self::Percentage(v),
                CalcType::Length => return Self::Length(v, LengthUnit::Px),
                CalcType::Angle => return Self::Angle(Angle::deg(v)),
                CalcType::Time => {
                    return Self::Time(Time {
                        value: v,
                        unit: TimeUnit::S,
                    });
                }
                CalcType::Resolution => {
                    return Self::Resolution(Resolution {
                        value: v,
                        unit: ResolutionUnit::Dppx,
                    });
                }
                CalcType::LengthPercentage => {}
            }
        }
        match self {
            Self::Add(a, b) => simplify_add_sub(a.simplify(), b.simplify(), true),
            Self::Sub(a, b) => simplify_add_sub(a.simplify(), b.simplify(), false),
            Self::Mul(a, b) => simplify_mul(a.simplify(), b.simplify()),
            Self::Div(a, b) => simplify_div(a.simplify(), b.simplify()),
            Self::Min(items) => Self::Min(items.iter().map(Self::simplify).collect()),
            Self::Max(items) => Self::Max(items.iter().map(Self::simplify).collect()),
            Self::Hypot(items) => Self::Hypot(items.iter().map(Self::simplify).collect()),
            Self::Clamp { min, val, max } => Self::Clamp {
                min: Box::new(min.simplify()),
                val: Box::new(val.simplify()),
                max: Box::new(max.simplify()),
            },
            Self::Sin(x) => Self::Sin(Box::new(x.simplify())),
            Self::Cos(x) => Self::Cos(Box::new(x.simplify())),
            Self::Tan(x) => Self::Tan(Box::new(x.simplify())),
            Self::Asin(x) => Self::Asin(Box::new(x.simplify())),
            Self::Acos(x) => Self::Acos(Box::new(x.simplify())),
            Self::Atan(x) => Self::Atan(Box::new(x.simplify())),
            Self::Atan2(y, x) => Self::Atan2(Box::new(y.simplify()), Box::new(x.simplify())),
            Self::Pow(x, y) => Self::Pow(Box::new(x.simplify()), Box::new(y.simplify())),
            Self::Sqrt(x) => Self::Sqrt(Box::new(x.simplify())),
            Self::Exp(x) => Self::Exp(Box::new(x.simplify())),
            Self::Log(x, b) => Self::Log(
                Box::new(x.simplify()),
                b.as_ref().map(|e| Box::new(e.simplify())),
            ),
            Self::Abs(x) => Self::Abs(Box::new(x.simplify())),
            Self::Sign(x) => Self::Sign(Box::new(x.simplify())),
            Self::Round(s, a, b) => Self::Round(
                *s,
                Box::new(a.simplify()),
                b.as_ref().map(|e| Box::new(e.simplify())),
            ),
            Self::Mod(a, b) => Self::Mod(Box::new(a.simplify()), Box::new(b.simplify())),
            Self::Rem(a, b) => Self::Rem(Box::new(a.simplify()), Box::new(b.simplify())),
            other => other.clone(),
        }
    }

    /// Serializes this math expression into canonical CSSOM specified-value `calc(...)` form
    /// (or bare `sibling-index()` / `sibling-count()` when authored as a direct tree-counting fn).
    ///
    /// Spec: W3C CSS Values and Units Module Level 4 §10.8 & §10.10.
    #[must_use]
    pub fn serialize_canonical(&self) -> String {
        if let Self::TreeCount(tc) = self {
            return format!("{}()", tc.as_str());
        }
        if !self.has_context_dependency()
            && let Some((v, ty)) = self.eval_typed(&ValueContext::default(), &|_| 0.0)
        {
            let num = format_calc_scalar(v);
            let inner = match ty {
                CalcType::Number => num,
                CalcType::Percentage => {
                    if v.is_finite() {
                        format!("{num}%")
                    } else {
                        format!("{num} * 1%")
                    }
                }
                CalcType::Angle => {
                    if v.is_finite() {
                        format!("{num}deg")
                    } else {
                        format!("{num} * 1deg")
                    }
                }
                CalcType::Length => {
                    if v.is_finite() {
                        format!("{num}px")
                    } else {
                        format!("{num} * 1px")
                    }
                }
                CalcType::Time => {
                    if v.is_finite() {
                        format!("{num}s")
                    } else {
                        format!("{num} * 1s")
                    }
                }
                CalcType::Resolution => {
                    if v.is_finite() {
                        format!("{num}dppx")
                    } else {
                        format!("{num} * 1dppx")
                    }
                }
                CalcType::LengthPercentage => return format!("calc({})", self.format_node(false)),
            };
            return format!("calc({inner})");
        }
        let canon = self.canonicalize_for_serialization();
        match canon {
            Self::Min(_) | Self::Max(_) | Self::Clamp { .. } => canon.format_node(false),
            other => format!("calc({})", other.format_node(false)),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn canonicalize_for_serialization(&self) -> Self {
        if !self.has_context_dependency() {
            return self.simplify();
        }
        match self {
            Self::Div(a, b) => {
                let ca = a.canonicalize_for_serialization();
                let cb = b.canonicalize_for_serialization();
                if let Self::Number(k) = cb
                    && k.is_finite()
                    && k != 0.0
                {
                    return Self::Mul(Box::new(Self::Number(1.0 / k)), Box::new(ca))
                        .canonicalize_for_serialization();
                }
                Self::Div(Box::new(ca), Box::new(cb))
            }
            Self::Mul(a, b) => {
                let ca = a.canonicalize_for_serialization();
                let cb = b.canonicalize_for_serialization();
                if cb.is_literal_atom() && !ca.is_number_literal() {
                    Self::Mul(Box::new(cb), Box::new(ca))
                } else {
                    Self::Mul(Box::new(ca), Box::new(cb))
                }
            }
            Self::Add(a, b) => {
                let ca = a.canonicalize_for_serialization();
                let cb = b.canonicalize_for_serialization();
                if cb.is_pure_numeric_or_pct_literal() && !ca.is_pure_numeric_or_pct_literal() {
                    Self::Add(Box::new(cb), Box::new(ca))
                } else {
                    Self::Add(Box::new(ca), Box::new(cb))
                }
            }
            Self::Sub(a, b) => {
                let ca = a.canonicalize_for_serialization();
                let cb = b.canonicalize_for_serialization();
                if let Some(neg_b) = cb.negate_pure_numeric_or_pct_literal()
                    && !ca.is_pure_numeric_or_pct_literal()
                {
                    Self::Add(Box::new(neg_b), Box::new(ca))
                } else {
                    Self::Sub(Box::new(ca), Box::new(cb))
                }
            }
            Self::Min(items) => Self::Min(
                items
                    .iter()
                    .map(Self::canonicalize_for_serialization)
                    .collect(),
            ),
            Self::Max(items) => Self::Max(
                items
                    .iter()
                    .map(Self::canonicalize_for_serialization)
                    .collect(),
            ),
            Self::Hypot(items) => Self::Hypot(
                items
                    .iter()
                    .map(Self::canonicalize_for_serialization)
                    .collect(),
            ),
            Self::Clamp { min, val, max } => Self::Clamp {
                min: Box::new(min.canonicalize_for_serialization()),
                val: Box::new(val.canonicalize_for_serialization()),
                max: Box::new(max.canonicalize_for_serialization()),
            },
            Self::Sin(x) => Self::Sin(Box::new(x.canonicalize_for_serialization())),
            Self::Cos(x) => Self::Cos(Box::new(x.canonicalize_for_serialization())),
            Self::Tan(x) => Self::Tan(Box::new(x.canonicalize_for_serialization())),
            Self::Asin(x) => Self::Asin(Box::new(x.canonicalize_for_serialization())),
            Self::Acos(x) => Self::Acos(Box::new(x.canonicalize_for_serialization())),
            Self::Atan(x) => Self::Atan(Box::new(x.canonicalize_for_serialization())),
            Self::Atan2(y, x) => Self::Atan2(
                Box::new(y.canonicalize_for_serialization()),
                Box::new(x.canonicalize_for_serialization()),
            ),
            Self::Pow(x, y) => Self::Pow(
                Box::new(x.canonicalize_for_serialization()),
                Box::new(y.canonicalize_for_serialization()),
            ),
            Self::Sqrt(x) => Self::Sqrt(Box::new(x.canonicalize_for_serialization())),
            Self::Exp(x) => Self::Exp(Box::new(x.canonicalize_for_serialization())),
            Self::Log(x, b) => Self::Log(
                Box::new(x.canonicalize_for_serialization()),
                b.as_ref()
                    .map(|e| Box::new(e.canonicalize_for_serialization())),
            ),
            Self::Abs(x) => Self::Abs(Box::new(x.canonicalize_for_serialization())),
            Self::Sign(x) => Self::Sign(Box::new(x.canonicalize_for_serialization())),
            Self::Round(s, a, b) => Self::Round(
                *s,
                Box::new(a.canonicalize_for_serialization()),
                b.as_ref()
                    .map(|e| Box::new(e.canonicalize_for_serialization())),
            ),
            Self::Mod(a, b) => Self::Mod(
                Box::new(a.canonicalize_for_serialization()),
                Box::new(b.canonicalize_for_serialization()),
            ),
            Self::Rem(a, b) => Self::Rem(
                Box::new(a.canonicalize_for_serialization()),
                Box::new(b.canonicalize_for_serialization()),
            ),
            other => other.clone(),
        }
    }

    const fn is_number_literal(&self) -> bool {
        matches!(self, Self::Number(_))
    }

    const fn is_literal_atom(&self) -> bool {
        matches!(
            self,
            Self::Number(_)
                | Self::Percentage(_)
                | Self::Length(_, _)
                | Self::Angle(_)
                | Self::Time(_)
                | Self::Resolution(_)
        )
    }

    const fn is_pure_numeric_or_pct_literal(&self) -> bool {
        matches!(self, Self::Number(_) | Self::Percentage(_) | Self::Angle(_))
    }

    fn negate_pure_numeric_or_pct_literal(&self) -> Option<Self> {
        match self {
            Self::Number(v) => Some(Self::Number(-*v)),
            Self::Percentage(v) => Some(Self::Percentage(-*v)),
            Self::Angle(a) => Some(Self::Angle(Angle::deg(-a.to_degrees()))),
            _ => None,
        }
    }

    fn format_node(&self, parenthesize_compound: bool) -> String {
        let wrap = |s: String| {
            if parenthesize_compound {
                format!("({s})")
            } else {
                s
            }
        };
        match self {
            Self::Number(v) => format_calc_scalar(*v),
            Self::Percentage(p) => format!("{}%", format_calc_scalar(*p)),
            Self::Length(v, unit) => {
                if let Some(px) = unit.to_px_absolute(*v) {
                    format!("{}px", format_calc_scalar(px))
                } else {
                    format!("{}{}", format_calc_scalar(*v), unit.as_str())
                }
            }
            Self::Angle(a) => format!("{}deg", format_calc_scalar(a.to_degrees())),
            Self::Time(t) => format!("{}s", format_calc_scalar(t.to_seconds())),
            Self::Resolution(r) => format!("{}dppx", format_calc_scalar(r.to_dppx())),
            Self::ChannelVar(name) => name.clone(),
            Self::TreeCount(tc) => format!("{}()", tc.as_str()),
            Self::Add(a, b) => wrap(format!("{} + {}", a.format_node(true), b.format_node(true))),
            Self::Sub(a, b) => wrap(format!("{} - {}", a.format_node(true), b.format_node(true))),
            Self::Mul(a, b) => wrap(format!("{} * {}", a.format_node(true), b.format_node(true))),
            Self::Div(a, b) => wrap(format!("{} / {}", a.format_node(true), b.format_node(true))),
            Self::Min(items) => format!("min({})", join_nodes(items)),
            Self::Max(items) => format!("max({})", join_nodes(items)),
            Self::Hypot(items) => format!("hypot({})", join_nodes(items)),
            Self::Clamp { min, val, max } => format!(
                "clamp({}, {}, {})",
                min.format_node(false),
                val.format_node(false),
                max.format_node(false)
            ),
            Self::Sin(x) => format!("sin({})", x.format_node(false)),
            Self::Cos(x) => format!("cos({})", x.format_node(false)),
            Self::Tan(x) => format!("tan({})", x.format_node(false)),
            Self::Asin(x) => format!("asin({})", x.format_node(false)),
            Self::Acos(x) => format!("acos({})", x.format_node(false)),
            Self::Atan(x) => format!("atan({})", x.format_node(false)),
            Self::Atan2(y, x) => {
                format!("atan2({}, {})", y.format_node(false), x.format_node(false))
            }
            Self::Pow(x, y) => format!("pow({}, {})", x.format_node(false), y.format_node(false)),
            Self::Sqrt(x) => format!("sqrt({})", x.format_node(false)),
            Self::Exp(x) => format!("exp({})", x.format_node(false)),
            Self::Log(x, None) => format!("log({})", x.format_node(false)),
            Self::Log(x, Some(b)) => {
                format!("log({}, {})", x.format_node(false), b.format_node(false))
            }
            Self::Abs(x) => format!("abs({})", x.format_node(false)),
            Self::Sign(x) => format!("sign({})", x.format_node(false)),
            Self::Round(strategy, a, b_opt) => {
                let mut out = String::from("round(");
                if *strategy != RoundingStrategy::Nearest {
                    out.push_str(strategy.as_str());
                    out.push_str(", ");
                }
                out.push_str(&a.format_node(false));
                if let Some(b) = b_opt {
                    out.push_str(", ");
                    out.push_str(&b.format_node(false));
                }
                out.push(')');
                out
            }
            Self::Mod(a, b) => format!("mod({}, {})", a.format_node(false), b.format_node(false)),
            Self::Rem(a, b) => format!("rem({}, {})", a.format_node(false), b.format_node(false)),
        }
    }

    /// Resolves a `<length>` or `<length-percentage>` math expression to CSS pixels.
    #[must_use]
    pub fn resolve_length(&self, ctx: &ValueContext) -> Option<f64> {
        let (val, ty) = self.eval_typed(ctx, &|_| 0.0)?;
        match ty {
            CalcType::Length | CalcType::LengthPercentage => Some(val),
            CalcType::Percentage => ctx.percentage_basis.map(|basis| basis * (val / 100.0)),
            _ => None,
        }
    }

    /// Resolves a pure `<number>` math expression using default typography/viewport context.
    #[must_use]
    pub fn resolve_number(&self) -> Option<f64> {
        self.resolve_number_with(&ValueContext::default(), &|_| 0.0)
    }

    /// Resolves a pure `<number>` math expression against `ctx` and `vars`.
    #[must_use]
    pub fn resolve_number_with(
        &self,
        ctx: &ValueContext,
        vars: &dyn Fn(&str) -> f64,
    ) -> Option<f64> {
        let (val, ty) = self.eval_typed(ctx, vars)?;
        (ty == CalcType::Number).then_some(val)
    }

    /// Resolves a pure `<percentage>` math expression (returns percentage value, e.g. `50.0`).
    #[must_use]
    pub fn resolve_percentage(&self) -> Option<f64> {
        self.resolve_percentage_with(&ValueContext::default(), &|_| 0.0)
    }

    /// Resolves a pure `<percentage>` math expression against `ctx` and `vars`.
    #[must_use]
    pub fn resolve_percentage_with(
        &self,
        ctx: &ValueContext,
        vars: &dyn Fn(&str) -> f64,
    ) -> Option<f64> {
        let (val, ty) = self.eval_typed(ctx, vars)?;
        (ty == CalcType::Percentage).then_some(val)
    }

    /// Resolves an `<angle>` math expression to degrees.
    #[must_use]
    pub fn resolve_angle_deg(&self) -> Option<f64> {
        self.resolve_angle_deg_with(&ValueContext::default(), &|_| 0.0)
    }

    /// Resolves an `<angle>` math expression to degrees against `ctx` and `vars`.
    #[must_use]
    pub fn resolve_angle_deg_with(
        &self,
        ctx: &ValueContext,
        vars: &dyn Fn(&str) -> f64,
    ) -> Option<f64> {
        let (val, ty) = self.eval_typed(ctx, vars)?;
        (ty == CalcType::Angle).then_some(val)
    }

    /// Resolves a `<time>` math expression to seconds.
    #[must_use]
    pub fn resolve_time_seconds(&self) -> Option<f64> {
        let (val, ty) = self.eval_typed(&ValueContext::default(), &|_| 0.0)?;
        (ty == CalcType::Time).then_some(val)
    }

    /// Returns `true` if this expression contains any percentage literal.
    #[must_use]
    pub fn contains_percentage(&self) -> bool {
        match self {
            Self::Percentage(_) => true,
            Self::Add(a, b)
            | Self::Sub(a, b)
            | Self::Mul(a, b)
            | Self::Div(a, b)
            | Self::Atan2(a, b)
            | Self::Pow(a, b)
            | Self::Mod(a, b)
            | Self::Rem(a, b) => a.contains_percentage() || b.contains_percentage(),
            Self::Min(items) | Self::Max(items) | Self::Hypot(items) => {
                items.iter().any(Self::contains_percentage)
            }
            Self::Clamp { min, val, max } => {
                min.contains_percentage() || val.contains_percentage() || max.contains_percentage()
            }
            Self::Sin(x)
            | Self::Cos(x)
            | Self::Tan(x)
            | Self::Asin(x)
            | Self::Acos(x)
            | Self::Atan(x)
            | Self::Sqrt(x)
            | Self::Exp(x)
            | Self::Abs(x)
            | Self::Sign(x) => x.contains_percentage(),
            Self::Log(x, b) | Self::Round(_, x, b) => {
                x.contains_percentage() || b.as_deref().is_some_and(Self::contains_percentage)
            }
            Self::Number(_)
            | Self::Length(_, _)
            | Self::Angle(_)
            | Self::Time(_)
            | Self::Resolution(_)
            | Self::TreeCount(_)
            | Self::ChannelVar(_) => false,
        }
    }

    #[allow(clippy::too_many_lines)]
    fn eval_typed(
        &self,
        ctx: &ValueContext,
        vars: &dyn Fn(&str) -> f64,
    ) -> Option<(f64, CalcType)> {
        match self {
            Self::Number(v) => Some((*v, CalcType::Number)),
            Self::Percentage(p) => Some((*p, CalcType::Percentage)),
            Self::Length(v, unit) => Some((unit.resolve_px(*v, ctx), CalcType::Length)),
            Self::Angle(a) => Some((a.to_degrees(), CalcType::Angle)),
            Self::Time(t) => Some((t.to_seconds(), CalcType::Time)),
            Self::Resolution(r) => Some((r.to_dppx(), CalcType::Resolution)),
            Self::TreeCount(_) => Some((1.0, CalcType::Number)),
            Self::ChannelVar(name) => Some((vars(name), CalcType::Number)),
            Self::Add(a, b) => {
                let (lv, lt) = a.eval_typed(ctx, vars)?;
                let (rv, rt) = b.eval_typed(ctx, vars)?;
                let out_ty = lt.add_type(rt)?;
                let (l_coerced, r_coerced) = coerce_additive_pair((lv, lt), (rv, rt), out_ty, ctx)?;
                Some((l_coerced + r_coerced, out_ty))
            }
            Self::Sub(a, b) => {
                let (lv, lt) = a.eval_typed(ctx, vars)?;
                let (rv, rt) = b.eval_typed(ctx, vars)?;
                let out_ty = lt.add_type(rt)?;
                let (l_coerced, r_coerced) = coerce_additive_pair((lv, lt), (rv, rt), out_ty, ctx)?;
                Some((l_coerced - r_coerced, out_ty))
            }
            Self::Mul(a, b) => {
                let (lv, lt) = a.eval_typed(ctx, vars)?;
                let (rv, rt) = b.eval_typed(ctx, vars)?;
                let out_ty = lt.mul_type(rt)?;
                Some((lv * rv, out_ty))
            }
            Self::Div(a, b) => {
                let (lv, lt) = a.eval_typed(ctx, vars)?;
                let (rv, rt) = b.eval_typed(ctx, vars)?;
                let out_ty = lt.div_type(rt)?;
                Some((lv / rv, out_ty))
            }
            Self::Min(items) => eval_variadic_extrema(items, ctx, vars, true),
            Self::Max(items) => eval_variadic_extrema(items, ctx, vars, false),
            Self::Clamp { min, val, max } => {
                let out_ty = self.calc_type().ok()?;
                let lo = coerce_to_type(min.eval_typed(ctx, vars)?, out_ty, ctx)?;
                let v = coerce_to_type(val.eval_typed(ctx, vars)?, out_ty, ctx)?;
                let hi = coerce_to_type(max.eval_typed(ctx, vars)?, out_ty, ctx)?;
                if lo.is_nan() || v.is_nan() || hi.is_nan() {
                    return Some((f64::NAN, out_ty));
                }
                Some((v.min(hi).max(lo), out_ty))
            }
            Self::Sin(x) => {
                let (v, ty) = x.eval_typed(ctx, vars)?;
                let rad = match ty {
                    CalcType::Number => v,
                    CalcType::Angle => v.to_radians(),
                    _ => return None,
                };
                Some((rad.sin(), CalcType::Number))
            }
            Self::Cos(x) => {
                let (v, ty) = x.eval_typed(ctx, vars)?;
                let rad = match ty {
                    CalcType::Number => v,
                    CalcType::Angle => v.to_radians(),
                    _ => return None,
                };
                Some((rad.cos(), CalcType::Number))
            }
            Self::Tan(x) => {
                let (v, ty) = x.eval_typed(ctx, vars)?;
                let rad = match ty {
                    CalcType::Number => v,
                    CalcType::Angle => v.to_radians(),
                    _ => return None,
                };
                Some((rad.tan(), CalcType::Number))
            }
            Self::Asin(x) => {
                let (v, ty) = x.eval_typed(ctx, vars)?;
                (ty == CalcType::Number).then(|| (v.asin().to_degrees(), CalcType::Angle))
            }
            Self::Acos(x) => {
                let (v, ty) = x.eval_typed(ctx, vars)?;
                (ty == CalcType::Number).then(|| (v.acos().to_degrees(), CalcType::Angle))
            }
            Self::Atan(x) => {
                let (v, ty) = x.eval_typed(ctx, vars)?;
                (ty == CalcType::Number).then(|| (v.atan().to_degrees(), CalcType::Angle))
            }
            Self::Atan2(y, x) => {
                let (yv, yt) = y.eval_typed(ctx, vars)?;
                let (xv, xt) = x.eval_typed(ctx, vars)?;
                let unified = yt.add_type(xt)?;
                let (yc, xc) = coerce_additive_pair((yv, yt), (xv, xt), unified, ctx)?;
                Some((yc.atan2(xc).to_degrees(), CalcType::Angle))
            }
            Self::Pow(x, y) => {
                let (xv, xt) = x.eval_typed(ctx, vars)?;
                let (yv, yt) = y.eval_typed(ctx, vars)?;
                if xt != CalcType::Number || yt != CalcType::Number {
                    return None;
                }
                Some((xv.powf(yv), CalcType::Number))
            }
            Self::Sqrt(x) => {
                let (v, ty) = x.eval_typed(ctx, vars)?;
                (ty == CalcType::Number).then(|| (v.sqrt(), CalcType::Number))
            }
            Self::Exp(x) => {
                let (v, ty) = x.eval_typed(ctx, vars)?;
                (ty == CalcType::Number).then(|| (v.exp(), CalcType::Number))
            }
            Self::Log(x, base) => {
                let (xv, xt) = x.eval_typed(ctx, vars)?;
                if xt != CalcType::Number {
                    return None;
                }
                if let Some(b) = base {
                    let (bv, bt) = b.eval_typed(ctx, vars)?;
                    if bt != CalcType::Number {
                        return None;
                    }
                    Some((xv.ln() / bv.ln(), CalcType::Number))
                } else {
                    Some((xv.ln(), CalcType::Number))
                }
            }
            Self::Hypot(items) => {
                let out_ty = self.calc_type().ok()?;
                let mut sum_sq = 0.0_f64;
                let mut saw_inf = false;
                let mut saw_nan = false;
                for item in items {
                    let v = coerce_to_type(item.eval_typed(ctx, vars)?, out_ty, ctx)?;
                    if v.is_infinite() {
                        saw_inf = true;
                    } else if v.is_nan() {
                        saw_nan = true;
                    } else {
                        sum_sq += v * v;
                    }
                }
                let res = if saw_inf {
                    f64::INFINITY
                } else if saw_nan {
                    f64::NAN
                } else {
                    sum_sq.sqrt()
                };
                Some((res, out_ty))
            }
            Self::Abs(x) => {
                let (v, ty) = x.eval_typed(ctx, vars)?;
                Some((v.abs(), ty))
            }
            Self::Sign(x) => {
                let (v, _) = x.eval_typed(ctx, vars)?;
                let s = if v.is_nan() || v == 0.0 {
                    v
                } else if v > 0.0 {
                    1.0
                } else {
                    -1.0
                };
                Some((s, CalcType::Number))
            }
            Self::Round(strategy, a, b_opt) => {
                let out_ty = self.calc_type().ok()?;
                let av = coerce_to_type(a.eval_typed(ctx, vars)?, out_ty, ctx)?;
                let bv = match b_opt {
                    Some(b) => coerce_to_type(b.eval_typed(ctx, vars)?, out_ty, ctx)?,
                    None => 1.0,
                };
                Some((eval_css_round(*strategy, av, bv), out_ty))
            }
            Self::Mod(a, b) => {
                let out_ty = self.calc_type().ok()?;
                let av = coerce_to_type(a.eval_typed(ctx, vars)?, out_ty, ctx)?;
                let bv = coerce_to_type(b.eval_typed(ctx, vars)?, out_ty, ctx)?;
                Some((eval_css_mod(av, bv), out_ty))
            }
            Self::Rem(a, b) => {
                let out_ty = self.calc_type().ok()?;
                let av = coerce_to_type(a.eval_typed(ctx, vars)?, out_ty, ctx)?;
                let bv = coerce_to_type(b.eval_typed(ctx, vars)?, out_ty, ctx)?;
                Some((av % bv, out_ty))
            }
        }
    }
}

fn join_nodes(items: &[CalcExpr]) -> String {
    items
        .iter()
        .map(|e| e.format_node(false))
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_calc_scalar(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_owned();
    }
    if value == f64::INFINITY {
        return "infinity".to_owned();
    }
    if value == f64::NEG_INFINITY {
        return "-infinity".to_owned();
    }
    if value.abs() < 1e-9 {
        return "0".to_owned();
    }
    let rounded = (value * 1_000_000.0).round() / 1_000_000.0;
    if (rounded - rounded.round()).abs() < 1e-9 {
        return format!("{:.0}", rounded.round());
    }
    let mut text = format!("{rounded:.6}");
    while text.contains('.') && (text.ends_with('0') || text.ends_with('.')) {
        text.pop();
    }
    text
}

fn coerce_to_type((val, ty): (f64, CalcType), target: CalcType, ctx: &ValueContext) -> Option<f64> {
    if ty == target {
        return Some(val);
    }
    match (ty, target) {
        (CalcType::Length, CalcType::LengthPercentage) => Some(val),
        (CalcType::Percentage, CalcType::LengthPercentage) => {
            ctx.percentage_basis.map(|b| b * (val / 100.0))
        }
        _ => None,
    }
}

fn coerce_additive_pair(
    lhs: (f64, CalcType),
    rhs: (f64, CalcType),
    out_ty: CalcType,
    ctx: &ValueContext,
) -> Option<(f64, f64)> {
    Some((
        coerce_to_type(lhs, out_ty, ctx)?,
        coerce_to_type(rhs, out_ty, ctx)?,
    ))
}

fn eval_variadic_extrema(
    items: &[CalcExpr],
    ctx: &ValueContext,
    vars: &dyn Fn(&str) -> f64,
    is_min: bool,
) -> Option<(f64, CalcType)> {
    let mut iter = items.iter();
    let first = iter.next()?;
    let mut out_ty = first.calc_type().ok()?;
    for item in iter {
        out_ty = out_ty.add_type(item.calc_type().ok()?)?;
    }
    let mut best = if is_min {
        f64::INFINITY
    } else {
        f64::NEG_INFINITY
    };
    for item in items {
        let v = coerce_to_type(item.eval_typed(ctx, vars)?, out_ty, ctx)?;
        if v.is_nan() {
            return Some((f64::NAN, out_ty));
        }
        if (is_min && v < best) || (!is_min && v > best) {
            best = v;
        }
    }
    Some((best, out_ty))
}

/// Spec: CSS Values and Units Module Level 4 §10.3 (`round()`).
fn eval_css_round(strategy: RoundingStrategy, a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() || b == 0.0 || (a.is_infinite() && b.is_infinite()) {
        return f64::NAN;
    }
    if a.is_infinite() || a == 0.0 {
        return a;
    }
    if b.is_infinite() {
        return match strategy {
            RoundingStrategy::Up if a > 0.0 => f64::INFINITY,
            RoundingStrategy::Down if a < 0.0 => f64::NEG_INFINITY,
            _ => 0.0_f64.copysign(a),
        };
    }
    let step = b.abs();
    let lower = (a / step).floor() * step;
    let upper = (a / step).ceil() * step;
    match strategy {
        RoundingStrategy::Up => upper,
        RoundingStrategy::Down => lower,
        RoundingStrategy::ToZero => {
            if a < 0.0 {
                upper
            } else {
                lower
            }
        }
        RoundingStrategy::Nearest => {
            let dl = (a - lower).abs();
            let du = (upper - a).abs();
            if dl < du { lower } else { upper }
        }
    }
}

/// Spec: CSS Values and Units Module Level 4 §10.3 (`mod()`).
fn eval_css_mod(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() || a.is_infinite() || b == 0.0 {
        return f64::NAN;
    }
    let opposite_signs = a.is_sign_negative() != b.is_sign_negative();
    if b.is_infinite() && opposite_signs {
        return f64::NAN;
    }
    let remainder = a % b;
    if remainder == 0.0 {
        0.0_f64.copysign(b)
    } else if opposite_signs {
        remainder + b
    } else {
        remainder
    }
}

fn parse_round_fn(
    args: &[ComponentValue],
    allowed_vars: &[&str],
) -> Result<CalcExpr, ValueParseError> {
    let parts = split_top_level_commas(args);
    if parts.is_empty() || parts.len() > 3 {
        return Err(ValueParseError::WrongArgCount);
    }
    if let [ComponentValue::PreservedToken(Token::Ident(ident))] = trim_whitespace_slice(parts[0]) {
        let lower = ident.to_ascii_lowercase();
        if !allowed_vars.iter().any(|v| v.eq_ignore_ascii_case(&lower))
            && let Some(strategy) = RoundingStrategy::from_ident(&lower)
        {
            return match parts.len() {
                2 => Ok(CalcExpr::Round(
                    strategy,
                    Box::new(parse_calc_sum(parts[1], allowed_vars)?),
                    None,
                )),
                3 => Ok(CalcExpr::Round(
                    strategy,
                    Box::new(parse_calc_sum(parts[1], allowed_vars)?),
                    Some(Box::new(parse_calc_sum(parts[2], allowed_vars)?)),
                )),
                _ => Err(ValueParseError::WrongArgCount),
            };
        }
    }
    match parts.len() {
        1 => Ok(CalcExpr::Round(
            RoundingStrategy::Nearest,
            Box::new(parse_calc_sum(parts[0], allowed_vars)?),
            None,
        )),
        2 => Ok(CalcExpr::Round(
            RoundingStrategy::Nearest,
            Box::new(parse_calc_sum(parts[0], allowed_vars)?),
            Some(Box::new(parse_calc_sum(parts[1], allowed_vars)?)),
        )),
        _ => Err(ValueParseError::WrongArgCount),
    }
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

fn parse_comma_arg_list(
    args: &[ComponentValue],
    allowed_vars: &[&str],
) -> Result<Vec<CalcExpr>, ValueParseError> {
    let parts = split_top_level_commas(args);
    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        out.push(parse_calc_sum(part, allowed_vars)?);
    }
    Ok(out)
}

/// Parses `<calc-sum> = <calc-product> [ [ '+' | '-' ] <calc-product> ]*`
/// enforcing required whitespace around `+` and `-` (CSS Values 4 §10.2).
fn parse_calc_sum(
    slice: &[ComponentValue],
    allowed_vars: &[&str],
) -> Result<CalcExpr, ValueParseError> {
    let trimmed = trim_whitespace_slice(slice);
    if trimmed.is_empty() {
        return Err(ValueParseError::Empty);
    }

    let mut segments: Vec<(&[ComponentValue], Option<char>)> = Vec::new();
    let mut seg_start = 0;
    let mut pending_op: Option<char> = None;

    for (idx, cv) in trimmed.iter().enumerate() {
        if let ComponentValue::PreservedToken(Token::Delim(op @ ('+' | '-'))) = cv {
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
    let mut acc = parse_calc_product(first_slice, allowed_vars)?;
    for (seg_slice, op) in iter {
        let rhs = parse_calc_product(seg_slice, allowed_vars)?;
        acc = match op {
            Some('+') => CalcExpr::Add(Box::new(acc), Box::new(rhs)),
            Some('-') => CalcExpr::Sub(Box::new(acc), Box::new(rhs)),
            _ => return Err(ValueParseError::InvalidSyntax),
        };
    }
    Ok(acc)
}

/// Parses `<calc-product> = <calc-value> [ [ '*' | '/' ] <calc-value> ]*`.
fn parse_calc_product(
    slice: &[ComponentValue],
    allowed_vars: &[&str],
) -> Result<CalcExpr, ValueParseError> {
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
    let mut acc = parse_calc_value(first_slice, allowed_vars)?;
    for (seg_slice, op) in iter {
        let rhs = parse_calc_value(seg_slice, allowed_vars)?;
        acc = match op {
            Some('*') => CalcExpr::Mul(Box::new(acc), Box::new(rhs)),
            Some('/') => CalcExpr::Div(Box::new(acc), Box::new(rhs)),
            _ => return Err(ValueParseError::InvalidSyntax),
        };
    }
    Ok(acc)
}

/// Parses `<calc-value>` (number, percentage, dimension, math constant, channel var, parens, fn).
fn parse_calc_value(
    slice: &[ComponentValue],
    allowed_vars: &[&str],
) -> Result<CalcExpr, ValueParseError> {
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
            let lower = ident.to_ascii_lowercase();
            match lower.as_str() {
                "pi" => Ok(CalcExpr::Number(std::f64::consts::PI)),
                "e" => Ok(CalcExpr::Number(std::f64::consts::E)),
                "infinity" => Ok(CalcExpr::Number(f64::INFINITY)),
                "-infinity" => Ok(CalcExpr::Number(f64::NEG_INFINITY)),
                "nan" => Ok(CalcExpr::Number(f64::NAN)),
                _ if allowed_vars.iter().any(|v| v.eq_ignore_ascii_case(&lower)) => {
                    Ok(CalcExpr::ChannelVar(lower))
                }
                _ => Err(ValueParseError::InvalidSyntax),
            }
        }
        ComponentValue::SimpleBlock {
            kind: BlockKind::Paren,
            value,
        } => parse_calc_sum(value, allowed_vars),
        ComponentValue::Function { name, value } => {
            CalcExpr::parse_function_with_vars(name, value, allowed_vars)
        }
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
    /// Math function (`calc()`, `min()`, `max()`, `clamp()`, etc.).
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

    /// Resolves viewport-percentage units (`vw`, `vh`, `svh`, `dvh`, `lvh`, etc.)
    /// into CSS `px` using `ctx`, preserving percentages and font-relative units.
    ///
    /// Spec: CSS Values 4 §5.1.2 (viewport-percentage lengths resolve against the
    /// initial containing block size).
    #[must_use]
    pub fn absolutize_viewport(&self, ctx: &ValueContext) -> Self {
        match self {
            Self::Length(v, unit) if unit.is_viewport_relative() => {
                Self::Length(unit.resolve_px(*v, ctx), LengthUnit::Px)
            }
            Self::Calc(expr) => {
                let mut cloned = expr.clone();
                cloned.absolutize_viewport(ctx);
                Self::Calc(cloned)
            }
            other => other.clone(),
        }
    }

    /// Returns `true` when this value holds an `ex`, `cap`, `ch` or `ic`
    /// length, whose size only the element's font can give.
    #[must_use]
    pub fn contains_font_metric_unit(&self) -> bool {
        match self {
            Self::Length(_, unit) => unit.is_font_metric(),
            Self::Calc(expr) => expr.contains_font_metric_unit(),
            Self::Percentage(_) => false,
        }
    }

    /// Rewrites every font-metric leaf into CSS `px`, taking the size of one
    /// unit from `px_per` (CSS Values 4 §6.1.1). A unit `px_per` cannot size
    /// stays as written.
    #[must_use]
    pub fn absolutize_font_metrics(&self, px_per: &dyn Fn(LengthUnit) -> Option<f64>) -> Self {
        match self {
            Self::Length(value, unit) if unit.is_font_metric() => match px_per(*unit) {
                Some(px) => Self::Length(*value * px, LengthUnit::Px),
                None => self.clone(),
            },
            Self::Calc(expr) => {
                let mut cloned = expr.clone();
                cloned.absolutize_font_metrics(px_per);
                Self::Calc(cloned)
            }
            other => other.clone(),
        }
    }
}

impl CalcExpr {
    /// Rewrites every viewport-percentage leaf in place into CSS `px` using `ctx`.
    ///
    /// Spec: CSS Values 4 §5.1.2.
    pub fn absolutize_viewport(&mut self, ctx: &ValueContext) {
        match self {
            Self::Length(value, unit) if unit.is_viewport_relative() => {
                *value = unit.resolve_px(*value, ctx);
                *unit = LengthUnit::Px;
            }
            Self::Add(a, b)
            | Self::Sub(a, b)
            | Self::Mul(a, b)
            | Self::Div(a, b)
            | Self::Atan2(a, b)
            | Self::Pow(a, b)
            | Self::Mod(a, b)
            | Self::Rem(a, b) => {
                a.absolutize_viewport(ctx);
                b.absolutize_viewport(ctx);
            }
            Self::Min(items) | Self::Max(items) | Self::Hypot(items) => {
                for item in items {
                    item.absolutize_viewport(ctx);
                }
            }
            Self::Clamp { min, val, max } => {
                min.absolutize_viewport(ctx);
                val.absolutize_viewport(ctx);
                max.absolutize_viewport(ctx);
            }
            Self::Sin(x)
            | Self::Cos(x)
            | Self::Tan(x)
            | Self::Asin(x)
            | Self::Acos(x)
            | Self::Atan(x)
            | Self::Sqrt(x)
            | Self::Exp(x)
            | Self::Abs(x)
            | Self::Sign(x) => x.absolutize_viewport(ctx),
            Self::Log(x, base) => {
                x.absolutize_viewport(ctx);
                if let Some(base) = base {
                    base.absolutize_viewport(ctx);
                }
            }
            Self::Round(_, a, b) => {
                a.absolutize_viewport(ctx);
                if let Some(b) = b {
                    b.absolutize_viewport(ctx);
                }
            }
            Self::Number(_)
            | Self::Percentage(_)
            | Self::Length(_, _)
            | Self::Angle(_)
            | Self::Time(_)
            | Self::Resolution(_)
            | Self::TreeCount(_)
            | Self::ChannelVar(_) => {}
        }
    }

    /// Returns `true` if any leaf in this expression is a font-metric unit.
    #[must_use]
    pub fn contains_font_metric_unit(&self) -> bool {
        match self {
            Self::Length(_, unit) => unit.is_font_metric(),
            Self::Add(a, b)
            | Self::Sub(a, b)
            | Self::Mul(a, b)
            | Self::Div(a, b)
            | Self::Atan2(a, b)
            | Self::Pow(a, b)
            | Self::Mod(a, b)
            | Self::Rem(a, b) => a.contains_font_metric_unit() || b.contains_font_metric_unit(),
            Self::Min(items) | Self::Max(items) | Self::Hypot(items) => {
                items.iter().any(Self::contains_font_metric_unit)
            }
            Self::Clamp { min, val, max } => {
                min.contains_font_metric_unit()
                    || val.contains_font_metric_unit()
                    || max.contains_font_metric_unit()
            }
            Self::Sin(x)
            | Self::Cos(x)
            | Self::Tan(x)
            | Self::Asin(x)
            | Self::Acos(x)
            | Self::Atan(x)
            | Self::Sqrt(x)
            | Self::Exp(x)
            | Self::Abs(x)
            | Self::Sign(x) => x.contains_font_metric_unit(),
            Self::Log(x, base) => {
                x.contains_font_metric_unit()
                    || base.as_deref().is_some_and(Self::contains_font_metric_unit)
            }
            Self::Round(_, a, b) => {
                a.contains_font_metric_unit()
                    || b.as_deref().is_some_and(Self::contains_font_metric_unit)
            }
            Self::Number(_)
            | Self::Percentage(_)
            | Self::Angle(_)
            | Self::Time(_)
            | Self::Resolution(_)
            | Self::TreeCount(_)
            | Self::ChannelVar(_) => false,
        }
    }

    /// Rewrites every font-metric leaf in place into CSS `px`, taking the size
    /// of one unit from `px_per`.
    ///
    /// Spec: CSS Values 4 §6.1.1.
    pub fn absolutize_font_metrics(&mut self, px_per: &dyn Fn(LengthUnit) -> Option<f64>) {
        match self {
            Self::Length(value, unit) => {
                if unit.is_font_metric()
                    && let Some(px) = px_per(*unit)
                {
                    *value *= px;
                    *unit = LengthUnit::Px;
                }
            }
            Self::Add(a, b)
            | Self::Sub(a, b)
            | Self::Mul(a, b)
            | Self::Div(a, b)
            | Self::Atan2(a, b)
            | Self::Pow(a, b)
            | Self::Mod(a, b)
            | Self::Rem(a, b) => {
                a.absolutize_font_metrics(px_per);
                b.absolutize_font_metrics(px_per);
            }
            Self::Min(items) | Self::Max(items) | Self::Hypot(items) => {
                for item in items {
                    item.absolutize_font_metrics(px_per);
                }
            }
            Self::Clamp { min, val, max } => {
                min.absolutize_font_metrics(px_per);
                val.absolutize_font_metrics(px_per);
                max.absolutize_font_metrics(px_per);
            }
            Self::Sin(x)
            | Self::Cos(x)
            | Self::Tan(x)
            | Self::Asin(x)
            | Self::Acos(x)
            | Self::Atan(x)
            | Self::Sqrt(x)
            | Self::Exp(x)
            | Self::Abs(x)
            | Self::Sign(x) => x.absolutize_font_metrics(px_per),
            Self::Log(x, base) => {
                x.absolutize_font_metrics(px_per);
                if let Some(base) = base {
                    base.absolutize_font_metrics(px_per);
                }
            }
            Self::Round(_, a, b) => {
                a.absolutize_font_metrics(px_per);
                if let Some(b) = b {
                    b.absolutize_font_metrics(px_per);
                }
            }
            Self::Number(_)
            | Self::Percentage(_)
            | Self::Angle(_)
            | Self::Time(_)
            | Self::Resolution(_)
            | Self::TreeCount(_)
            | Self::ChannelVar(_) => {}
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

        let folded = CalcExpr::parse_str("calc(1in + 4px)")?.simplify();
        assert_eq!(folded, CalcExpr::Length(100.0, LengthUnit::Px));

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
    fn stepped_math_preserves_scale_and_signed_zero() -> Result<(), ValueParseError> {
        let nearest = CalcExpr::parse_str("round(1e-15, 1e-13)")?;
        assert_eq!(nearest.resolve_number(), Some(0.0));
        let modulo = CalcExpr::parse_str("mod(4, -2)")?;
        assert!(
            modulo
                .resolve_number()
                .is_some_and(|v| v == 0.0 && v.is_sign_negative())
        );
        let large = CalcExpr::parse_str("mod(1e20, 3)")?;
        assert_eq!(large.resolve_number(), Some(1.0));
        Ok(())
    }

    #[test]
    fn supports_trig_exp_sign_round_and_canonical_serialization() -> Result<(), ValueParseError> {
        let trig = CalcExpr::parse_str("calc(sin(90deg) + cos(0deg))")?;
        assert!(trig.resolve_number().is_some_and(|v| approx_eq(v, 2.0)));

        let sign_rel = CalcExpr::parse_str("calc(50% + (sign(1em - 10px) * 10%))")?;
        assert!(sign_rel.has_context_dependency());
        assert_eq!(
            sign_rel.serialize_canonical(),
            "calc(50% + (10% * sign(1em - 10px)))"
        );
        let mut ctx = ValueContext {
            font_size: 16.0,
            ..ValueContext::default()
        };
        assert!(
            sign_rel
                .resolve_percentage_with(&ctx, &|_| 0.0)
                .is_some_and(|v| approx_eq(v, 60.0))
        );
        ctx.font_size = 8.0;
        assert!(
            sign_rel
                .resolve_percentage_with(&ctx, &|_| 0.0)
                .is_some_and(|v| approx_eq(v, 40.0))
        );

        let values = parse_component_values_str("calc((sin(l) + 1) * 50)");
        let [ComponentValue::Function { name, value }] = trim_whitespace_slice(&values) else {
            return Err(ValueParseError::InvalidSyntax);
        };
        let with_var = CalcExpr::parse_function_with_vars(name, value, &["h", "s", "l", "alpha"])?;
        let resolved = with_var.resolve_number_with(&ctx, &|k| if k == "l" { 50.0 } else { 0.0 });
        assert!(resolved.is_some_and(|v| approx_eq(v, (50.0_f64.sin() + 1.0) * 50.0)));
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
