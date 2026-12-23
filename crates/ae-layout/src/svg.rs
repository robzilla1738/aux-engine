#![forbid(unsafe_code)]

//! Inline SVG sizing types: the viewport, its `viewBox` mapping, and the
//! shared draw list produced by the one SVG geometry pass
//! ([`crate::svg_path`]).
//!
//! Spec: SVG 2 §5.1 (`svg` `width`/`height` attributes), §8.2 (computing the
//! equivalent transform of an SVG viewport), §8.6 (`viewBox`), §8.7
//! (`preserveAspectRatio`), §8.9 (percentage units), §8.12 (intrinsic sizing
//! of SVG content); CSS Images 3 §4.3.1 (default sizing algorithm and the
//! 300×150 default object size); CSS 2.2 §10.3.2 and §10.6.2 (used size of a
//! replaced element).
//!
//! # Scope
//!
//! This module holds the sizing model of an inline `<svg>` replaced box
//! ([`SvgSizing`], [`SvgUsedSize`]), the `viewBox` machinery ([`ViewBox`],
//! [`SvgPreserveAspectRatio`], [`ViewportTransform`]), the borrowed
//! [`SvgNode`] element view, and the [`SvgDraw`] operations shared with the
//! painter. Geometry collection for every rendered element lives in
//! [`crate::svg_path::collect_svg_node_draws`], the single SVG drawing
//! implementation.
//!
//! Font-relative lengths (`em`, `rem`, `ex`, `ch`, `cap`, `ic`, `lh`, `rlh`)
//! resolve against the element's font metrics (CSS Values 4 §5.1.1).

use crate::constraint::ConstraintSpace;
use crate::error::LayoutError;
use crate::fragment::PhysicalRect;
use ae_css::values::{LengthUnit, ValueContext};

mod text;
pub use text::SvgTextRun;

/// Spec: SVG 2 §3.4. Graphics and text share document paint order.
#[derive(Debug, Clone)]
pub enum SvgDraw {
    /// A shaped text run with its SVG fill and baseline.
    Text(Box<SvgTextRun>),
    /// A filled and/or stroked vector path (`<path>`, `<circle>`, `<ellipse>`,
    /// `<line>`, `<polyline>`, `<polygon>`, `<rect>`, `<use>`).
    Path(Box<crate::svg_path::SvgPathDraw>),
    /// An `<image>` reference placed in the viewport (SVG 2 §12.3); the
    /// painter resolves the pixels by URL.
    Image(Box<crate::svg_path::SvgImageDraw>),
    /// Content that a filter, mask, clip path, or viewport composites as one.
    Group(Box<crate::svg_path::SvgGroupDraw>),
}

/// Default object width when no intrinsic dimension exists (CSS Images 3 §4.3.1).
const DEFAULT_OBJECT_WIDTH: f64 = 300.0;
/// Default object height when no intrinsic dimension exists (CSS Images 3 §4.3.1).
const DEFAULT_OBJECT_HEIGHT: f64 = 150.0;
/// CSS pixels in one inch (CSS Values 4 §5.2).
const PX_PER_INCH: f64 = 96.0;

/// One SVG element: local name, attributes, and children.
///
/// `attributes` holds the element's presentation and geometry attributes. Only
/// `width`, `height`, `viewBox`, `preserveAspectRatio`, `x`, `y`, `rx`, `ry`, and
/// `transform` affect this layout; other attributes are ignored.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SvgNode<'a> {
    /// Element local name (`svg`, `g`, `rect`, …), case-sensitive.
    pub name: &'a str,
    /// Attributes in source order.
    pub attributes: &'a [(&'a str, &'a str)],
    /// Child elements in source order.
    pub children: &'a [SvgNode<'a>],
    /// Identifies the document element this node was copied from, so a
    /// reference is recognized as circular across copies.
    pub source: Option<u64>,
}

impl<'a> SvgNode<'a> {
    /// Builds one element.
    #[must_use]
    pub const fn new(
        name: &'a str,
        attributes: &'a [(&'a str, &'a str)],
        children: &'a [SvgNode<'a>],
    ) -> Self {
        Self {
            name,
            attributes,
            children,
            source: None,
        }
    }

    /// Records the document element this node copies.
    #[must_use]
    pub const fn with_source(mut self, source: u64) -> Self {
        self.source = Some(source);
        self
    }

    /// Whether both nodes stand for the same document element.
    #[must_use]
    pub fn is_same_element(&self, other: &Self) -> bool {
        std::ptr::eq(self, other) || self.source.is_some() && self.source == other.source
    }

    /// The value of the first attribute named `name`.
    #[must_use]
    pub fn attribute(&self, name: &str) -> Option<&'a str> {
        self.attributes
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| *value)
    }
}

/// A CSS length in the SVG user coordinate system.
///
/// SVG 2 §8.9 resolves a percentage against the `viewBox` dimension (the viewport
/// dimension when there is no `viewBox`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SvgLength {
    /// The property is `auto`, the initial value of a geometry or sizing property.
    Auto,
    /// A number of user units, converted from an absolute CSS unit.
    Absolute(f64),
    /// A fraction of the reference dimension; `50%` is `0.5`.
    Percent(f64),
    /// A font-relative CSS length that needs the element's font metrics.
    ///
    /// Spec: CSS Values 4 §5.1.1. `em` is relative to the computed `font-size`,
    /// `rem` to the root font size, and `ex`/`ch`/`cap`/`ic`/`lh`/`rlh` to the
    /// corresponding font metric.
    FontRelative {
        /// Numeric part of the length.
        value: f64,
        /// The CSS unit.
        unit: LengthUnit,
    },
}

impl SvgLength {
    /// Spec: SVG 2 §8.9, §10.2. Coordinates can lie before the origin.
    fn resolve_coordinate(self, basis: f64, font: &ValueContext) -> Option<f64> {
        let value = match self {
            Self::Auto => return None,
            Self::Absolute(value) => value,
            Self::Percent(fraction) => fraction * basis,
            Self::FontRelative { value, unit } => unit.resolve_px(value, font),
        };
        value.is_finite().then_some(value)
    }

    /// Dimensions and corner radii, unlike positions, cannot be negative.
    fn resolve_size(self, basis: f64, font: &ValueContext) -> Option<f64> {
        self.resolve_coordinate(basis, font)
            .filter(|&value| value >= 0.0)
    }
}

/// The `width` and `height` sizing properties of an `<svg>` element.
///
/// Spec: SVG 2 §5.1 and §8.12. Both are `auto` initially.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SvgSizing {
    /// Used inline size source.
    pub width: SvgLength,
    /// Used block size source.
    pub height: SvgLength,
}

impl SvgSizing {
    /// Both dimensions `auto`, the initial value.
    pub const AUTO: Self = Self {
        width: SvgLength::Auto,
        height: SvgLength::Auto,
    };

    /// Reads the `width` and `height` presentation attributes.
    ///
    /// A missing or invalid value leaves the dimension `auto` (SVG 2 §5.1).
    ///
    /// # Errors
    /// Returns [`LayoutError::Unsupported`] for a viewport-relative unit, which
    /// this layout cannot resolve from an attribute. Font-relative units are
    /// kept as [`SvgLength::FontRelative`] and resolved by the sizing method
    /// that receives the element's font metrics (CSS Values 4 §5.1.1).
    pub fn from_attributes(attributes: &[(&str, &str)]) -> Result<Self, LayoutError> {
        let mut sizing = Self::AUTO;
        for (name, value) in attributes {
            let dimension = match *name {
                "width" => &mut sizing.width,
                "height" => &mut sizing.height,
                _ => continue,
            };
            if let Some(length) = parse_length(value)? {
                *dimension = length;
            }
        }
        Ok(sizing)
    }

    /// Resolves the concrete object size of the viewport.
    ///
    /// `ratio` is the intrinsic aspect ratio from the `viewBox` (SVG 2 §8.12).
    /// A missing dimension takes the intrinsic ratio, then the default object size
    /// of 300×150 (CSS Images 3 §4.3.1). With both dimensions `auto` and an
    /// intrinsic ratio, `auto` is `100%` of the containing block (SVG 2 §5.1) and
    /// the block size follows the ratio.
    ///
    /// Font-relative lengths resolve against the initial 16px font. A caller
    /// that knows the element's computed font uses
    /// [`Self::used_size_with_font`] instead (CSS Values 4 §5.1.1).
    #[must_use]
    pub fn used_size(self, constraint: &ConstraintSpace, ratio: Option<f64>) -> SvgUsedSize {
        self.used_size_in(
            constraint,
            ratio,
            &crate::used::value_context(16.0, 16.0, None),
        )
    }

    /// Resolves the concrete object size with the element's font metrics.
    ///
    /// Spec: CSS Values 4 §5.1.1 — `em` is the computed `font-size`, `rem` the
    /// root font size, and `ex`/`ch` the corresponding font metrics.
    #[must_use]
    pub fn used_size_with_font(
        self,
        constraint: &ConstraintSpace,
        ratio: Option<f64>,
        font_size: f64,
        root_font_size: f64,
    ) -> SvgUsedSize {
        self.used_size_in(
            constraint,
            ratio,
            &crate::used::value_context(font_size, root_font_size, None),
        )
    }

    fn used_size_in(
        self,
        constraint: &ConstraintSpace,
        ratio: Option<f64>,
        font: &ValueContext,
    ) -> SvgUsedSize {
        let width = self.width.resolve_size(constraint.available_inline, font);
        let height = match self.height {
            SvgLength::Percent(fraction) => constraint
                .available_block
                .map(|basis| fraction * basis)
                .filter(|value| *value >= 0.0),
            length => length.resolve_size(0.0, font),
        };
        let (width, height) = match (width, height) {
            (Some(width), Some(height)) => (width, height),
            (Some(width), None) => (
                width,
                ratio.map_or(DEFAULT_OBJECT_HEIGHT, |ratio| width / ratio),
            ),
            (None, Some(height)) => (
                ratio.map_or(DEFAULT_OBJECT_WIDTH, |ratio| height * ratio),
                height,
            ),
            (None, None) => match ratio {
                Some(ratio) => (
                    constraint.available_inline,
                    constraint.available_inline / ratio,
                ),
                None => (DEFAULT_OBJECT_WIDTH, DEFAULT_OBJECT_HEIGHT),
            },
        };
        SvgUsedSize { width, height }
    }
}

/// The used size of an SVG viewport in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SvgUsedSize {
    /// Used width.
    pub width: f64,
    /// Used height.
    pub height: f64,
}

/// The user-space rectangle mapped onto a viewport (`viewBox`, SVG 2 §8.6).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewBox {
    /// Smallest user-space `x` inside the box.
    pub min_x: f64,
    /// Smallest user-space `y` inside the box.
    pub min_y: f64,
    /// Width in user units.
    pub width: f64,
    /// Height in user units.
    pub height: f64,
}

impl ViewBox {
    /// Parses four numbers separated by whitespace and/or commas.
    ///
    /// A negative width or height makes the attribute invalid (SVG 2 §8.6), so
    /// `None` is returned and the element keeps its identity mapping.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let values = parse_number_list(raw)?;
        let [min_x, min_y, width, height]: [f64; 4] = values.try_into().ok()?;
        if width < 0.0 || height < 0.0 {
            return None;
        }
        Some(Self {
            min_x,
            min_y,
            width,
            height,
        })
    }

    /// The intrinsic aspect ratio when both dimensions are positive (SVG 2 §8.12).
    #[must_use]
    pub fn ratio(self) -> Option<f64> {
        if self.width > 0.0 && self.height > 0.0 {
            Some(self.width / self.height)
        } else {
            None
        }
    }
}

/// Horizontal alignment for `preserveAspectRatio` (SVG 2 §8.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvgAlignX {
    /// Align with the smallest `x` (`xMin`).
    Min,
    /// Center on the `x` axis (`xMid`).
    Mid,
    /// Align with the largest `x` (`xMax`).
    Max,
}

/// Vertical alignment for `preserveAspectRatio` (SVG 2 §8.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvgAlignY {
    /// Align with the smallest `y` (`YMin`).
    Min,
    /// Center on the `y` axis (`YMid`).
    Mid,
    /// Align with the largest `y` (`YMax`).
    Max,
}

/// The `<align>` value of `preserveAspectRatio` (SVG 2 §8.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvgAlign {
    /// `none`: scale non-uniformly and fill the viewport.
    None,
    /// Uniform scaling with the given cross-axis alignment.
    Aligned {
        /// Horizontal alignment.
        x: SvgAlignX,
        /// Vertical alignment.
        y: SvgAlignY,
    },
}

/// The `<meetOrSlice>` value of `preserveAspectRatio` (SVG 2 §8.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvgMeetOrSlice {
    /// Fit the whole `viewBox` inside the viewport.
    Meet,
    /// Cover the viewport with the `viewBox`.
    Slice,
}

/// `preserveAspectRatio` (SVG 2 §8.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SvgPreserveAspectRatio {
    /// Uniform-scaling alignment.
    pub align: SvgAlign,
    /// `meet` or `slice`.
    pub meet_or_slice: SvgMeetOrSlice,
}

impl SvgPreserveAspectRatio {
    /// The initial value, `xMidYMid meet`.
    pub const DEFAULT: Self = Self {
        align: SvgAlign::Aligned {
            x: SvgAlignX::Mid,
            y: SvgAlignY::Mid,
        },
        meet_or_slice: SvgMeetOrSlice::Meet,
    };

    /// Parses `[defer] <align> [<meetOrSlice>]`.
    ///
    /// `defer` is accepted and ignored: it only affects `<image>` (SVG 2 §8.7).
    /// An invalid value returns `None`; the attribute is then ignored and the
    /// initial value applies.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let mut tokens = raw
            .split_ascii_whitespace()
            .filter(|token| !token.is_empty());
        let mut align_token = tokens.next()?;
        if align_token == "defer" {
            align_token = tokens.next()?;
        }
        let align = parse_align(align_token)?;
        let meet_or_slice = match tokens.next() {
            None | Some("meet") => SvgMeetOrSlice::Meet,
            Some("slice") => SvgMeetOrSlice::Slice,
            Some(_) => return None,
        };
        if tokens.next().is_some() {
            return None;
        }
        Some(Self {
            align,
            meet_or_slice,
        })
    }
}

fn parse_align(token: &str) -> Option<SvgAlign> {
    let align = match token {
        "none" => SvgAlign::None,
        "xMinYMin" => aligned(SvgAlignX::Min, SvgAlignY::Min),
        "xMidYMin" => aligned(SvgAlignX::Mid, SvgAlignY::Min),
        "xMaxYMin" => aligned(SvgAlignX::Max, SvgAlignY::Min),
        "xMinYMid" => aligned(SvgAlignX::Min, SvgAlignY::Mid),
        "xMidYMid" => aligned(SvgAlignX::Mid, SvgAlignY::Mid),
        "xMaxYMid" => aligned(SvgAlignX::Max, SvgAlignY::Mid),
        "xMinYMax" => aligned(SvgAlignX::Min, SvgAlignY::Max),
        "xMidYMax" => aligned(SvgAlignX::Mid, SvgAlignY::Max),
        "xMaxYMax" => aligned(SvgAlignX::Max, SvgAlignY::Max),
        _ => return None,
    };
    Some(align)
}

const fn aligned(x: SvgAlignX, y: SvgAlignY) -> SvgAlign {
    SvgAlign::Aligned { x, y }
}

/// The `translate(...) scale(...)` mapping of a `viewBox` onto its viewport.
///
/// Spec: SVG 2 §8.2. Applying it to a user-space rectangle gives CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportTransform {
    /// Horizontal scale.
    pub scale_x: f64,
    /// Vertical scale.
    pub scale_y: f64,
    /// Horizontal translation in CSS pixels.
    pub translate_x: f64,
    /// Vertical translation in CSS pixels.
    pub translate_y: f64,
}

impl ViewportTransform {
    /// The identity mapping: a viewport without a `viewBox`.
    pub const IDENTITY: Self = Self {
        scale_x: 1.0,
        scale_y: 1.0,
        translate_x: 0.0,
        translate_y: 0.0,
    };

    /// Computes the transform of `view_box` inside `viewport`.
    ///
    /// `viewport` is the element's position and size in the parent user space —
    /// `e-x`, `e-y`, `e-width`, and `e-height` of SVG 2 §8.2. A zero-sized
    /// viewport or `viewBox` produces [`Self::IDENTITY`]; the caller disables
    /// rendering instead.
    #[must_use]
    pub fn for_viewport(
        viewport: PhysicalRect,
        view_box: ViewBox,
        preserve: SvgPreserveAspectRatio,
    ) -> Self {
        if viewport.width <= 0.0
            || viewport.height <= 0.0
            || view_box.width <= 0.0
            || view_box.height <= 0.0
        {
            return Self::IDENTITY;
        }
        let mut scale_x = viewport.width / view_box.width;
        let mut scale_y = viewport.height / view_box.height;
        if preserve.align != SvgAlign::None {
            let uniform = match preserve.meet_or_slice {
                SvgMeetOrSlice::Meet => scale_x.min(scale_y),
                SvgMeetOrSlice::Slice => scale_x.max(scale_y),
            };
            scale_x = uniform;
            scale_y = uniform;
        }
        let mut translate_x = viewport.x - view_box.min_x * scale_x;
        let mut translate_y = viewport.y - view_box.min_y * scale_y;
        if let SvgAlign::Aligned { x, y } = preserve.align {
            // §8.2: the leftover space after scaling is distributed by the
            // alignment keywords.
            let slack_x = viewport.width - view_box.width * scale_x;
            translate_x += match x {
                SvgAlignX::Min => 0.0,
                SvgAlignX::Mid => slack_x / 2.0,
                SvgAlignX::Max => slack_x,
            };
            let slack_y = viewport.height - view_box.height * scale_y;
            translate_y += match y {
                SvgAlignY::Min => 0.0,
                SvgAlignY::Mid => slack_y / 2.0,
                SvgAlignY::Max => slack_y,
            };
        }
        Self {
            scale_x,
            scale_y,
            translate_x,
            translate_y,
        }
    }
}

/// Resolved source paint, in SVG viewport coordinates.
#[derive(Debug, Clone, PartialEq)]
pub enum SvgPaint {
    /// Uniform color, including the output of a flood primitive.
    Solid(ae_css::Rgba),
    /// One linear gradient with ordered stops.
    Linear(SvgLinearGradient),
}

/// Spec: SVG 2 §14.2.2. Project in gradient space, including the
/// nonuniform stretch of an object bounding box.
#[derive(Debug, Clone, PartialEq)]
pub struct SvgLinearGradient {
    /// Maps gradient space to the CSS viewport.
    pub units: ViewportTransform,
    /// Gradient origin.
    pub start: [f64; 2],
    /// Gradient endpoint.
    pub end: [f64; 2],
    /// Nondecreasing offsets in [0,1] and resolved stop colors.
    pub stops: crate::svg_path::SvgStops,
    /// Interpolate in linear light when requested by color-interpolation.
    pub linear_rgb: bool,
    /// Behavior beyond the endpoints.
    pub spread: SvgSpread,
}

/// SVG 2 §14.2.2, spreadMethod.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvgSpread {
    /// Extend endpoint colors.
    Pad,
    /// Repeat the gradient periodically.
    Repeat,
    /// Reverse every other repetition.
    Reflect,
}

/// Parses a length attribute or property value.
///
/// Returns `Ok(None)` when the value is not a length, which leaves the property at
/// its initial value.
fn parse_length(raw: &str) -> Result<Option<SvgLength>, LayoutError> {
    let text = raw.trim();
    if text.is_empty() {
        return Ok(None);
    }
    if text.eq_ignore_ascii_case("auto") {
        return Ok(Some(SvgLength::Auto));
    }
    if let Some(number) = text.strip_suffix('%') {
        return Ok(parse_number(number).map(|value| SvgLength::Percent(value / 100.0)));
    }
    let Some((number, unit)) = number_prefix(text) else {
        return Ok(None);
    };
    let Some(value) = parse_number(number) else {
        return Ok(None);
    };
    let length = match unit.to_ascii_lowercase().as_str() {
        "" | "px" => SvgLength::Absolute(value),
        "in" => SvgLength::Absolute(value * PX_PER_INCH),
        "cm" => SvgLength::Absolute(value * PX_PER_INCH / 2.54),
        "mm" => SvgLength::Absolute(value * PX_PER_INCH / 25.4),
        "q" => SvgLength::Absolute(value * PX_PER_INCH / 101.6),
        "pt" => SvgLength::Absolute(value * PX_PER_INCH / 72.0),
        "pc" => SvgLength::Absolute(value * PX_PER_INCH / 6.0),
        // Spec: CSS Values 4 §5.1.1 and SVG 2 §8.9 — a font-relative length is
        // a CSS `<length>`, so it resolves against the element's font metrics
        // instead of being refused.
        "em" => SvgLength::FontRelative {
            value,
            unit: LengthUnit::Em,
        },
        "rem" => SvgLength::FontRelative {
            value,
            unit: LengthUnit::Rem,
        },
        "ex" => SvgLength::FontRelative {
            value,
            unit: LengthUnit::Ex,
        },
        "ch" => SvgLength::FontRelative {
            value,
            unit: LengthUnit::Ch,
        },
        "cap" => SvgLength::FontRelative {
            value,
            unit: LengthUnit::Cap,
        },
        "ic" => SvgLength::FontRelative {
            value,
            unit: LengthUnit::Ic,
        },
        "lh" => SvgLength::FontRelative {
            value,
            unit: LengthUnit::Lh,
        },
        "rlh" => SvgLength::FontRelative {
            value,
            unit: LengthUnit::Rlh,
        },
        // Viewport units need the document viewport, which this layout does
        // not have; report them instead of sizing the box wrong.
        "vw" | "vh" | "vi" | "vb" | "vmin" | "vmax" | "svw" | "svh" | "lvw" | "lvh" | "dvw"
        | "dvh" | "cqw" | "cqh" | "cqi" | "cqb" | "cqmin" | "cqmax" => {
            return Err(LayoutError::unsupported("svg length", raw));
        }
        // Not a CSS unit at all: the declaration is invalid and ignored.
        _ => return Ok(None),
    };
    Ok(Some(length))
}

/// Splits a numeric prefix from its unit suffix.
fn number_prefix(text: &str) -> Option<(&str, &str)> {
    let bytes = text.as_bytes();
    let mut index = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let start = index;
    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
    }
    let mut digits = index - start;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let fraction = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        digits += index - fraction;
    }
    if digits == 0 {
        return None;
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        let mut exponent = index + 1;
        if matches!(bytes.get(exponent), Some(b'+' | b'-')) {
            exponent += 1;
        }
        let digits_start = exponent;
        while bytes.get(exponent).is_some_and(u8::is_ascii_digit) {
            exponent += 1;
        }
        if exponent > digits_start {
            index = exponent;
        }
    }
    Some((&text[..index], &text[index..]))
}

fn parse_number(text: &str) -> Option<f64> {
    let value: f64 = text.trim().parse().ok()?;
    value.is_finite().then_some(value)
}

/// Parses a whitespace- and/or comma-separated list of unitless numbers.
fn parse_number_list(text: &str) -> Option<Vec<f64>> {
    let mut values = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        rest = rest.trim_start_matches(|ch: char| ch.is_ascii_whitespace() || ch == ',');
        if rest.is_empty() {
            break;
        }
        let (number, unit) = number_prefix(rest)?;
        values.push(parse_number(number)?);
        // A number in the list ends at a separator; a unit is invalid here.
        if unit
            .chars()
            .next()
            .is_some_and(|next| !(next.is_ascii_whitespace() || next == ','))
        {
            return None;
        }
        rest = unit;
    }
    Some(values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::svg_path::{SvgPathOp, collect_svg_node_draws};
    use ae_css::Rgba;

    fn near(label: &str, actual: f64, expected: f64) -> Result<(), String> {
        if (actual - expected).abs() <= 0.01 {
            Ok(())
        } else {
            Err(format!("{label}: {actual} != {expected}"))
        }
    }

    fn node<'a>(
        name: &'a str,
        attributes: &'a [(&'a str, &'a str)],
        children: &'a [SvgNode<'a>],
    ) -> SvgNode<'a> {
        SvgNode::new(name, attributes, children)
    }

    fn svg<'a>(attributes: &'a [(&'a str, &'a str)], children: &'a [SvgNode<'a>]) -> SvgNode<'a> {
        node("svg", attributes, children)
    }

    fn rect<'a>(attributes: &'a [(&'a str, &'a str)]) -> SvgNode<'a> {
        node("rect", attributes, &[])
    }

    fn used(attributes: &[(&str, &str)], available_inline: f64) -> Result<SvgUsedSize, String> {
        let sizing = SvgSizing::from_attributes(attributes).map_err(|err| err.to_string())?;
        let ratio = attributes
            .iter()
            .find(|(k, _)| *k == "viewBox")
            .and_then(|(_, v)| ViewBox::parse(v))
            .and_then(ViewBox::ratio);
        Ok(sizing.used_size(&ConstraintSpace::horizontal(available_inline), ratio))
    }

    /// Device-space bounds of the first path draw's points, transform applied.
    fn first_path_bounds(
        attributes: &[(&str, &str)],
        children: &[SvgNode<'_>],
        w: f64,
        h: f64,
    ) -> Result<(f64, f64, f64, f64), String> {
        let root = svg(attributes, children);
        let draws = collect_svg_node_draws(&root, w, h, Rgba::BLACK);
        let SvgDraw::Path(path) = draws.first().ok_or("no draws")? else {
            return Err("expected path draw".to_owned());
        };
        let t = path.transform;
        let map = |p: [f64; 2]| {
            [
                t[0] * p[0] + t[2] * p[1] + t[4],
                t[1] * p[0] + t[3] * p[1] + t[5],
            ]
        };
        let mut min = [f64::INFINITY; 2];
        let mut max = [f64::NEG_INFINITY; 2];
        let mut include = |p: [f64; 2]| {
            let m = map(p);
            min[0] = min[0].min(m[0]);
            min[1] = min[1].min(m[1]);
            max[0] = max[0].max(m[0]);
            max[1] = max[1].max(m[1]);
        };
        for op in path.ops.iter() {
            match *op {
                SvgPathOp::MoveTo(p) | SvgPathOp::LineTo(p) => include(p),
                SvgPathOp::QuadTo { end, .. } | SvgPathOp::CubicTo { end, .. } => include(end),
                SvgPathOp::Close => {}
            }
        }
        Ok((min[0], min[1], max[0] - min[0], max[1] - min[1]))
    }

    fn near_bounds(
        label: &str,
        actual: (f64, f64, f64, f64),
        expected: (f64, f64, f64, f64),
    ) -> Result<(), String> {
        near(&format!("{label} x"), actual.0, expected.0)?;
        near(&format!("{label} y"), actual.1, expected.1)?;
        near(&format!("{label} width"), actual.2, expected.2)?;
        near(&format!("{label} height"), actual.3, expected.3)
    }

    #[test]
    fn view_box_ratio_sizes_an_auto_viewport() -> Result<(), String> {
        let size = used(&[("viewBox", "0 0 100 50")], 800.0)?;
        near("width", size.width, 800.0)?;
        near("height", size.height, 400.0)?;
        let vt = ViewportTransform::for_viewport(
            PhysicalRect::new(0.0, 0.0, size.width, size.height),
            ViewBox::parse("0 0 100 50").ok_or("viewBox")?,
            SvgPreserveAspectRatio::DEFAULT,
        );
        near("scale x", vt.scale_x, 8.0)?;
        near("scale y", vt.scale_y, 8.0)
    }

    #[test]
    fn default_object_size_when_nothing_is_specified() -> Result<(), String> {
        let size = used(&[], 800.0)?;
        near("width", size.width, 300.0)?;
        near("height", size.height, 150.0)
    }

    #[test]
    fn definite_width_uses_the_view_box_ratio_for_height() -> Result<(), String> {
        let size = used(&[("width", "40"), ("viewBox", "0 0 200 100")], 800.0)?;
        near("width", size.width, 40.0)?;
        near("height", size.height, 20.0)
    }

    #[test]
    fn definite_height_uses_the_view_box_ratio_for_width() -> Result<(), String> {
        let size = used(&[("height", "40"), ("viewBox", "0 0 200 100")], 800.0)?;
        near("width", size.width, 80.0)?;
        near("height", size.height, 40.0)
    }

    #[test]
    fn definite_sizes_win_over_the_ratio() -> Result<(), String> {
        let size = used(
            &[("width", "120"), ("height", "60"), ("viewBox", "0 0 10 10")],
            800.0,
        )?;
        near("width", size.width, 120.0)?;
        near("height", size.height, 60.0)
    }

    #[test]
    fn percent_width_resolves_against_the_containing_block() -> Result<(), String> {
        let size = used(&[("width", "50%")], 640.0)?;
        near("width", size.width, 320.0)?;
        near("height", size.height, 150.0)
    }

    #[test]
    fn percent_height_needs_a_definite_containing_block() -> Result<(), String> {
        let sizing =
            SvgSizing::from_attributes(&[("height", "50%")]).map_err(|err| err.to_string())?;
        let indefinite = sizing.used_size(&ConstraintSpace::horizontal(640.0), None);
        near("indefinite width", indefinite.width, 300.0)?;
        near("indefinite height", indefinite.height, 150.0)?;
        let mut constraint = ConstraintSpace::horizontal(640.0);
        constraint.available_block = Some(400.0);
        let definite = sizing.used_size(&constraint, None);
        near("definite width", definite.width, 300.0)?;
        near("definite height", definite.height, 200.0)
    }

    #[test]
    fn length_units_convert_to_user_units() -> Result<(), String> {
        let size = used(&[("width", "1in")], 800.0)?;
        near("width", size.width, 96.0)?;
        near("height", size.height, 150.0)
    }

    #[test]
    fn font_relative_units_resolve_against_font_metrics() -> Result<(), String> {
        // Spec: CSS Values 4 §5.1.1 — `em` is the element's computed font
        // size, `rem` the root font size, and `ex`/`ch` are font metrics.
        // The default context is 16px / 16px.
        near("em width", used(&[("width", "2em")], 800.0)?.width, 32.0)?;
        near(
            "rem height",
            used(&[("height", "2rem"), ("width", "40")], 800.0)?.height,
            32.0,
        )?;
        near("ex width", used(&[("width", "4ex")], 800.0)?.width, 32.0)?;
        near("ch width", used(&[("width", "8ch")], 800.0)?.width, 64.0)
    }

    #[test]
    fn explicit_font_context_overrides_the_default() -> Result<(), String> {
        // A caller that knows the element's computed font passes it through
        // instead of accepting the 16px initial font size.
        let sizing =
            SvgSizing::from_attributes(&[("width", "2em")]).map_err(|err| err.to_string())?;
        let used =
            sizing.used_size_with_font(&ConstraintSpace::horizontal(800.0), None, 10.0, 20.0);
        near("em width", used.width, 20.0)?;
        near("em height", used.height, 150.0)
    }

    #[test]
    fn view_box_meet_centers_content() -> Result<(), String> {
        let child = rect(&[("x", "0"), ("y", "0"), ("width", "50"), ("height", "50")]);
        let attrs = [
            ("width", "300"),
            ("height", "150"),
            ("viewBox", "0 0 100 100"),
        ];
        let bounds = first_path_bounds(&attrs, std::slice::from_ref(&child), 300.0, 150.0)?;
        near_bounds("rect", bounds, (75.0, 0.0, 75.0, 75.0))
    }

    #[test]
    fn view_box_slice_covers_the_viewport() -> Result<(), String> {
        let child = rect(&[("width", "50"), ("height", "50")]);
        let attrs = [
            ("width", "300"),
            ("height", "150"),
            ("viewBox", "0 0 100 100"),
            ("preserveAspectRatio", "xMidYMid slice"),
        ];
        let bounds = first_path_bounds(&attrs, std::slice::from_ref(&child), 300.0, 150.0)?;
        near_bounds("rect", bounds, (0.0, -75.0, 150.0, 150.0))
    }

    #[test]
    fn view_box_none_stretches_each_axis() -> Result<(), String> {
        let child = rect(&[("width", "50"), ("height", "50")]);
        let attrs = [
            ("width", "300"),
            ("height", "150"),
            ("viewBox", "0 0 100 100"),
            ("preserveAspectRatio", "none"),
        ];
        let bounds = first_path_bounds(&attrs, std::slice::from_ref(&child), 300.0, 150.0)?;
        near_bounds("rect", bounds, (0.0, 0.0, 150.0, 75.0))
    }

    #[test]
    fn view_box_offset_translates_content() -> Result<(), String> {
        let child = rect(&[("x", "10"), ("y", "20"), ("width", "100"), ("height", "50")]);
        let attrs = [
            ("width", "100"),
            ("height", "50"),
            ("viewBox", "10 20 100 50"),
        ];
        let bounds = first_path_bounds(&attrs, std::slice::from_ref(&child), 100.0, 50.0)?;
        near_bounds("rect", bounds, (0.0, 0.0, 100.0, 50.0))
    }

    #[test]
    fn view_box_alignment_x_max_keeps_content_at_the_right() -> Result<(), String> {
        let child = rect(&[("width", "20"), ("height", "20")]);
        let attrs = [
            ("width", "300"),
            ("height", "200"),
            ("viewBox", "0 0 100 100"),
            ("preserveAspectRatio", "xMaxYMax meet"),
        ];
        let bounds = first_path_bounds(&attrs, std::slice::from_ref(&child), 300.0, 200.0)?;
        near_bounds("rect", bounds, (100.0, 0.0, 40.0, 40.0))
    }

    #[test]
    fn zero_sized_view_box_disables_rendering() {
        let child = rect(&[("width", "10"), ("height", "10")]);
        let root = svg(&[("viewBox", "0 0 0 10")], std::slice::from_ref(&child));
        let draws = collect_svg_node_draws(&root, 300.0, 150.0, Rgba::BLACK);
        assert_eq!(draws.len(), 0, "no draws are produced");
    }

    #[test]
    fn invalid_view_box_keeps_the_identity_mapping() -> Result<(), String> {
        let child = rect(&[("x", "10"), ("y", "10"), ("width", "20"), ("height", "20")]);
        let bounds = first_path_bounds(
            &[("viewBox", "0 0 -10 10")],
            std::slice::from_ref(&child),
            300.0,
            150.0,
        )?;
        near_bounds("rect", bounds, (10.0, 10.0, 20.0, 20.0))
    }

    #[test]
    fn view_box_parsing_accepts_separators_and_rejects_units() {
        let parsed = ViewBox::parse(" 0,0, 100 50 ");
        assert_eq!(
            parsed,
            Some(ViewBox {
                min_x: 0.0,
                min_y: 0.0,
                width: 100.0,
                height: 50.0,
            })
        );
        assert_eq!(
            ViewBox::parse("0 0 100 50 2"),
            None,
            "five numbers are invalid"
        );
        assert_eq!(ViewBox::parse("0 0 100"), None, "three numbers are invalid");
        assert_eq!(ViewBox::parse("0 0 10px 10"), None, "units are invalid");
    }

    #[test]
    fn preserve_aspect_ratio_parsing() {
        assert_eq!(
            SvgPreserveAspectRatio::parse("defer xMinYMax slice"),
            Some(SvgPreserveAspectRatio {
                align: SvgAlign::Aligned {
                    x: SvgAlignX::Min,
                    y: SvgAlignY::Max,
                },
                meet_or_slice: SvgMeetOrSlice::Slice,
            })
        );
        assert_eq!(
            SvgPreserveAspectRatio::parse("xMidYMid"),
            Some(SvgPreserveAspectRatio::DEFAULT)
        );
        assert_eq!(SvgPreserveAspectRatio::parse("xMidYMid,meet"), None);
        assert_eq!(SvgPreserveAspectRatio::parse("xMidYMid meet extra"), None);
        assert_eq!(SvgPreserveAspectRatio::parse("bogus"), None);
    }

    #[test]
    fn rect_percentages_resolve_against_the_view_box() -> Result<(), String> {
        let child = rect(&[
            ("x", "10%"),
            ("y", "10%"),
            ("width", "50%"),
            ("height", "25%"),
        ]);
        let attrs = [
            ("width", "200"),
            ("height", "100"),
            ("viewBox", "0 0 200 100"),
        ];
        let bounds = first_path_bounds(&attrs, std::slice::from_ref(&child), 200.0, 100.0)?;
        near_bounds("rect", bounds, (20.0, 10.0, 100.0, 25.0))
    }

    #[test]
    fn negative_rect_offsets_preserve_absolute_and_percentage_coordinates() -> Result<(), String> {
        let child = rect(&[
            ("x", "-25%"),
            ("y", "-5px"),
            ("width", "80"),
            ("height", "30"),
        ]);
        let attrs = [("width", "200"), ("height", "100")];
        let bounds = first_path_bounds(&attrs, std::slice::from_ref(&child), 200.0, 100.0)?;
        near_bounds("offset", bounds, (-50.0, -5.0, 80.0, 30.0))
    }

    #[test]
    fn rect_corner_radii_mirror_then_clamp() -> Result<(), String> {
        // Spec: SVG 2 §10.2 — a missing `ry` mirrors `rx`, then both clamp to
        // half the used width and height.
        let child = rect(&[
            ("x", "10"),
            ("y", "10"),
            ("width", "100"),
            ("height", "30"),
            ("rx", "80"),
        ]);
        let attrs = [("width", "200"), ("height", "100")];
        let root = svg(&attrs, std::slice::from_ref(&child));
        let draws = collect_svg_node_draws(&root, 200.0, 100.0, Rgba::BLACK);
        let SvgDraw::Path(path) = draws.first().ok_or("no draws")? else {
            return Err("expected path draw".to_owned());
        };
        // rx clamps to w/2 = 50, mirrored ry clamps to h/2 = 15: the rounded
        // rect starts at x + rx and its first arc lands at (x + w, y + ry).
        match path.ops.first() {
            Some(SvgPathOp::MoveTo([x, y])) => {
                near("start x", *x, 60.0)?;
                near("start y", *y, 10.0)?;
            }
            other => return Err(format!("expected MoveTo, got {other:?}")),
        }
        let arc_end = path.ops.iter().find_map(|op| match op {
            SvgPathOp::CubicTo { end, .. } => Some(*end),
            _ => None,
        });
        let [ex, ey] = arc_end.ok_or("expected rounded corner")?;
        near("arc end x", ex, 110.0)?;
        near("arc end y", ey, 25.0)
    }

    #[test]
    fn rect_without_a_positive_size_is_not_rendered() {
        let missing = rect(&[("width", "10")]);
        let root = svg(&[("width", "200")], std::slice::from_ref(&missing));
        assert_eq!(
            collect_svg_node_draws(&root, 200.0, 150.0, Rgba::BLACK).len(),
            0
        );
        let negative = rect(&[("width", "-10"), ("height", "10")]);
        let root = svg(&[("width", "200")], std::slice::from_ref(&negative));
        assert_eq!(
            collect_svg_node_draws(&root, 200.0, 150.0, Rgba::BLACK).len(),
            0
        );
    }

    #[test]
    fn never_rendered_children_are_skipped() {
        let painter = rect(&[("width", "10"), ("height", "10")]);
        let defs = node("defs", &[], std::slice::from_ref(&painter));
        let title = node("title", &[], &[]);
        let children = [defs, title];
        let root = svg(&[("width", "200"), ("height", "100")], &children);
        assert_eq!(
            collect_svg_node_draws(&root, 200.0, 100.0, Rgba::BLACK).len(),
            0
        );
    }

    #[test]
    fn groups_and_links_keep_their_children() -> Result<(), String> {
        let painter = rect(&[("x", "5"), ("y", "5"), ("width", "10"), ("height", "10")]);
        let group = node("g", &[], std::slice::from_ref(&painter));
        let link = node("a", &[], std::slice::from_ref(&group));
        let attrs = [("width", "200"), ("height", "100")];
        let bounds = first_path_bounds(&attrs, std::slice::from_ref(&link), 200.0, 100.0)?;
        near_bounds("rect", bounds, (5.0, 5.0, 10.0, 10.0))
    }

    #[test]
    fn nested_svg_establishes_a_new_viewport_and_clips_to_it() -> Result<(), String> {
        let painter = rect(&[("width", "25"), ("height", "25")]);
        let inner = node(
            "svg",
            &[
                ("x", "10"),
                ("y", "10"),
                ("width", "100"),
                ("height", "100"),
                ("viewBox", "0 0 50 50"),
            ],
            std::slice::from_ref(&painter),
        );
        let attrs = [("width", "200"), ("height", "200")];
        let root = svg(&attrs, std::slice::from_ref(&inner));
        let draws = collect_svg_node_draws(&root, 200.0, 200.0, Rgba::BLACK);
        let SvgDraw::Group(group) = draws.first().ok_or("no draws")? else {
            return Err("expected a clipped group".to_owned());
        };
        let SvgDraw::Path(path) = group.draws.first().ok_or("no draws")? else {
            return Err("expected path draw".to_owned());
        };
        // 25 user units scale 2x inside the viewport that starts at (10, 10).
        let origin = [path.transform[4], path.transform[5]];
        near("origin x", origin[0], 10.0)?;
        near("origin y", origin[1], 10.0)?;
        near("scale x", path.transform[0], 2.0)?;
        assert_eq!(group.masks.len(), 1, "nested svg content is clipped");
        Ok(())
    }

    #[test]
    fn sizing_from_attributes_ignores_invalid_values() -> Result<(), String> {
        let sizing = SvgSizing::from_attributes(&[("width", "bogus"), ("height", "70")])
            .map_err(|err| err.to_string())?;
        assert_eq!(sizing.width, SvgLength::Auto);
        assert_eq!(sizing.height, SvgLength::Absolute(70.0));
        Ok(())
    }
}
