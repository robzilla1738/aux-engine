#![forbid(unsafe_code)]

//! Inline SVG layout: the viewport, the `viewBox` mapping, and `<rect>` content.
//!
//! Spec: SVG 2 §5.1 (`svg` `width`/`height` attributes), §8.2 (computing the
//! equivalent transform of an SVG viewport), §8.6 (`viewBox`), §8.7
//! (`preserveAspectRatio`), §8.8 (establishing a new SVG viewport), §8.9
//! (percentage units), §8.12 (intrinsic sizing of SVG content), and §10.2
//! (`rect`); CSS Images 3 §4.3.1 (default sizing algorithm and the 300×150
//! default object size); CSS 2.2 §10.3.2 and §10.6.2 (used size of a replaced
//! element) and §10.8.1 (baseline of a replaced inline).
//!
//! # Scope
//!
//! An inline `<svg>` is an atomic inline replaced box. This module sizes that box
//! (its concrete object size) and maps the user coordinate system established by
//! `viewBox`/`preserveAspectRatio` onto it, producing one box per rendered
//! `<rect>`.
//!
//! Layout reads the SVG attributes directly from a borrowed [`SvgNode`] tree
//! because the crate's [`ElementNode`](crate::ElementNode) carries only a computed
//! style. A caller that resolves `width`/`height` through the style layer builds a
//! [`SvgSizing`] and calls [`layout_svg_with_sizing`]; [`layout_svg`] reads the
//! presentation attributes instead.
//!
//! `g` and `a` group their children without introducing a coordinate system,
//! a nested `svg` establishes a new viewport (§8.8) with its own `viewBox`, and
//! `rect` is the only shape laid out. Elements that never render — `defs`,
//! `title`, `desc`, `script`, paint servers, `symbol`, `clipPath`, `mask`,
//! `marker`, `filter`, animation elements — are skipped. Every other graphics
//! element, a `transform` attribute (`transform` is a CSS property that this
//! layout does not parse), and a viewport-relative length in an attribute
//! return [`LayoutError::Unsupported`] instead of producing a box with the
//! wrong geometry. Font-relative lengths (`em`, `rem`, `ex`, `ch`, `cap`,
//! `ic`, `lh`, `rlh`) resolve against the element's font metrics
//! (CSS Values 4 §5.1.1).
//!
//! Percentages resolve as SVG 2 §8.9 specifies: an `x`/`width` percentage is a
//! fraction of the `viewBox` width (the viewport width without a `viewBox`) and a
//! `y`/`height` percentage is a fraction of the `viewBox` height. Painting —
//! fills, strokes, clipping to the viewport, corner arcs — is the renderer's job;
//! [`SvgRect`] keeps the used corner radii for it.

use crate::constraint::ConstraintSpace;
use crate::error::LayoutError;
use crate::fragment::{Fragment, FragmentKind, PhysicalRect};
use ae_css::values::{LengthUnit, ValueContext};

mod text;
pub use text::SvgTextRun;

/// Spec: SVG 2 §3.4. Graphics and text share document paint order.
#[derive(Debug, Clone)]
pub enum SvgDraw {
    /// One clipped graphical fill.
    Fill(Box<SvgFill>),
    /// A shaped text run with its SVG fill and baseline.
    Text(Box<SvgTextRun>),
    /// A filled and/or stroked vector path (`<path>`, `<circle>`, `<ellipse>`,
    /// `<line>`, `<polyline>`, `<polygon>`, `<rect>`, `<use>`).
    Path(Box<crate::svg_path::SvgPathDraw>),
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
        }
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

    fn map_rect(self, rect: PhysicalRect) -> PhysicalRect {
        PhysicalRect::new(
            self.translate_x + rect.x * self.scale_x,
            self.translate_y + rect.y * self.scale_y,
            rect.width * self.scale_x,
            rect.height * self.scale_y,
        )
    }

    /// The mapping of `inner`'s user space through `self`.
    fn compose(self, inner: Self) -> Self {
        Self {
            scale_x: self.scale_x * inner.scale_x,
            scale_y: self.scale_y * inner.scale_y,
            translate_x: self.scale_x * inner.translate_x + self.translate_x,
            translate_y: self.scale_y * inner.translate_y + self.translate_y,
        }
    }
}

/// One painted `<rect>` in CSS pixels, relative to the viewport's top-left corner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SvgRect {
    /// The transformed shape box.
    pub rect: PhysicalRect,
    /// Used horizontal corner radius, already scaled.
    pub rx: f64,
    /// Used vertical corner radius, already scaled.
    pub ry: f64,
}

/// A single SVG fill operation. Rectangles in this list form one union,
/// so overlapping clip shapes never apply a translucent fill twice.
/// Spec: CSS Masking 1 §5.1, SVG 2 §13.4.
#[derive(Debug, Clone, PartialEq)]
pub struct SvgFill {
    /// Shapes relative to the viewport, in CSS pixels.
    pub regions: Vec<SvgRect>,
    /// Source paint before any diffuse lighting pass.
    pub paint: SvgPaint,
    /// A point-light filter evaluated from the source alpha, before clipping.
    pub lighting: Option<SvgDiffuseLighting>,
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
    pub stops: Vec<(f64, ae_css::Rgba)>,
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

/// Spec: Filter Effects 1 §§9.10 and 10.2. Point-light diffuse shading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SvgDiffuseLighting {
    /// Source graphic in viewport pixels before the filter or clip path.
    pub source: SvgRect,
    /// Filter input bounds in viewport pixels.
    pub region: PhysicalRect,
    /// Maps primitive coordinates to viewport pixels.
    pub units: ViewportTransform,
    /// Light location in primitive coordinates.
    pub light: [f64; 3],
    /// Surface elevation for a source alpha of one.
    pub surface_scale: f64,
    /// Multiplier for the diffuse reflection.
    pub diffuse_constant: f64,
    /// Resolved lighting-color.
    pub color: ae_css::Rgba,
    /// Use linear light unless color-interpolation-filters selects sRGB.
    pub linear_rgb: bool,
}

/// A laid-out inline SVG viewport.
#[derive(Debug, Clone, PartialEq)]
pub struct SvgLayout {
    /// Used viewport width in CSS pixels.
    pub width: f64,
    /// Used viewport height in CSS pixels.
    pub height: f64,
    /// User-space to CSS-pixel mapping from the `viewBox` (SVG 2 §8.2).
    pub transform: ViewportTransform,
    /// Painted `<rect>` boxes in CSS pixels.
    pub rects: Vec<SvgRect>,
    rendered: bool,
}

impl SvgLayout {
    /// Whether the element renders content.
    ///
    /// A zero-sized viewport or a `viewBox` with a zero width or height disables
    /// rendering (SVG 2 §8.6 and §10.2).
    #[must_use]
    pub fn is_rendered(&self) -> bool {
        self.rendered
    }

    /// The atomic inline baseline, measured from the box's top edge.
    ///
    /// Spec: CSS 2.2 §10.8.1 — the baseline of an inline replaced element is its
    /// bottom margin edge, so an outer `<svg>` sits on the line's baseline with
    /// its bottom edge.
    #[must_use]
    pub fn baseline(&self) -> f64 {
        self.height
    }

    /// Converts the viewport into a fragment at the origin of the containing block.
    ///
    /// The viewport is [`FragmentKind::InlineBlock`], the atomic inline replaced
    /// box; each child rectangle is [`FragmentKind::Block`]. Corner radii stay on
    /// [`SvgRect`] for the painter.
    #[must_use]
    pub fn into_fragment(self) -> Fragment {
        let mut fragment = Fragment::new(
            FragmentKind::InlineBlock,
            PhysicalRect::new(0.0, 0.0, self.width, self.height),
            None,
        );
        fragment.children = self
            .rects
            .into_iter()
            .map(|item| Fragment::new(FragmentKind::Block, item.rect, None))
            .collect();
        fragment
    }
}

/// The user coordinate system that child elements are laid out in.
#[derive(Debug, Clone, Copy)]
struct Context {
    /// User-space width: the `viewBox` width, or the viewport width without one.
    user_width: f64,
    /// User-space height: the `viewBox` height, or the viewport height without one.
    user_height: f64,
    /// Current user-space to CSS-pixel mapping.
    transform: ViewportTransform,
    /// Font metrics for font-relative lengths in geometry attributes.
    font: ValueContext,
}

/// Lays out one inline `<svg>` element in `constraint`.
///
/// The viewport is sized from the element's `width`/`height` attributes, then its
/// `viewBox` is mapped onto the used size (SVG 2 §8.2).
///
/// # Errors
/// Returns [`LayoutError::Unsupported`] for a value this layout does not model: a
/// `transform` attribute, a font- or viewport-relative unit in an attribute, or a
/// graphics element other than `rect`.
pub fn layout_svg(
    root: &SvgNode<'_>,
    constraint: &ConstraintSpace,
) -> Result<SvgLayout, LayoutError> {
    layout_svg_with_sizing(
        root,
        SvgSizing::from_attributes(root.attributes)?,
        constraint,
    )
}

/// Lays out one inline `<svg>` element with `sizing` from the style layer.
///
/// Use this entry point when `width`/`height` come from computed style rather than
/// from the presentation attributes. Font-relative geometry attributes resolve
/// against the initial 16px font; pass the element's computed font through
/// [`layout_svg_with_sizing_and_font`] when it is known.
///
/// # Errors
/// Same failures as [`layout_svg`].
pub fn layout_svg_with_sizing(
    root: &SvgNode<'_>,
    sizing: SvgSizing,
    constraint: &ConstraintSpace,
) -> Result<SvgLayout, LayoutError> {
    layout_svg_with_sizing_and_font(root, sizing, constraint, 16.0, 16.0)
}

/// Lays out one inline `<svg>` element with the element's font metrics.
///
/// Spec: CSS Values 4 §5.1.1 — `em`, `rem`, `ex`, `ch`, `cap`, `ic`, `lh`,
/// and `rlh` in a geometry attribute resolve against the element's computed
/// font, exactly like a CSS length in a property value.
///
/// # Errors
/// Same failures as [`layout_svg`].
pub fn layout_svg_with_sizing_and_font(
    root: &SvgNode<'_>,
    sizing: SvgSizing,
    constraint: &ConstraintSpace,
    font_size: f64,
    root_font_size: f64,
) -> Result<SvgLayout, LayoutError> {
    reject_transform(root)?;
    let font = crate::used::value_context(font_size, root_font_size, None);
    let view_box = root.attribute("viewBox").and_then(ViewBox::parse);
    let preserve = root
        .attribute("preserveAspectRatio")
        .and_then(SvgPreserveAspectRatio::parse)
        .unwrap_or(SvgPreserveAspectRatio::DEFAULT);
    let used = sizing.used_size_in(constraint, view_box.and_then(ViewBox::ratio), &font);
    let disabled = used.width <= 0.0
        || used.height <= 0.0
        || view_box.is_some_and(|view_box| view_box.width <= 0.0 || view_box.height <= 0.0);
    let transform = match view_box {
        Some(view_box) => ViewportTransform::for_viewport(
            PhysicalRect::new(0.0, 0.0, used.width, used.height),
            view_box,
            preserve,
        ),
        None => ViewportTransform::IDENTITY,
    };
    let mut rects = Vec::new();
    if !disabled {
        let context = Context {
            user_width: view_box.map_or(used.width, |view_box| view_box.width),
            user_height: view_box.map_or(used.height, |view_box| view_box.height),
            transform,
            font,
        };
        layout_children(root, &context, &mut rects)?;
    }
    Ok(SvgLayout {
        width: used.width,
        height: used.height,
        transform,
        rects,
        rendered: !disabled,
    })
}

fn layout_children(
    parent: &SvgNode<'_>,
    context: &Context,
    rects: &mut Vec<SvgRect>,
) -> Result<(), LayoutError> {
    for child in parent.children {
        layout_element(child, context, rects)?;
    }
    Ok(())
}

fn layout_element(
    node: &SvgNode<'_>,
    context: &Context,
    rects: &mut Vec<SvgRect>,
) -> Result<(), LayoutError> {
    reject_transform(node)?;
    match node.name {
        "g" | "a" => layout_children(node, context, rects),
        "svg" => layout_nested_viewport(node, context, rects),
        "rect" => layout_rect(node, context, rects),
        name if never_rendered(name) => Ok(()),
        name => Err(LayoutError::unsupported("svg element", name)),
    }
}

/// Rejects a `transform` attribute: `transform` is a CSS property and this layout
/// does not parse transform lists, so a box would be misplaced.
fn reject_transform(node: &SvgNode<'_>) -> Result<(), LayoutError> {
    match node
        .attribute("transform")
        .map(str::trim)
        .filter(|transform| !transform.is_empty())
    {
        Some(transform) => Err(LayoutError::unsupported("transform", transform)),
        None => Ok(()),
    }
}

/// Elements that produce no box of their own (SVG 2 §5, §8.8, §11, §13).
fn never_rendered(name: &str) -> bool {
    matches!(
        name,
        "defs"
            | "desc"
            | "title"
            | "metadata"
            | "style"
            | "script"
            | "symbol"
            | "view"
            | "clipPath"
            | "mask"
            | "marker"
            | "pattern"
            | "linearGradient"
            | "radialGradient"
            | "filter"
            | "animate"
            | "animateMotion"
            | "animateTransform"
            | "set"
            | "discard"
    )
}

/// A nested `svg` establishes a new viewport (SVG 2 §8.8).
fn layout_nested_viewport(
    node: &SvgNode<'_>,
    context: &Context,
    rects: &mut Vec<SvgRect>,
) -> Result<(), LayoutError> {
    let x = length(node, "x")?
        .and_then(|length| length.resolve_coordinate(context.user_width, &context.font))
        .unwrap_or(0.0);
    let y = length(node, "y")?
        .and_then(|length| length.resolve_coordinate(context.user_height, &context.font))
        .unwrap_or(0.0);
    // A nested viewport with `auto` width or height is 100% of the parent
    // viewport (SVG 2 §8.8 and §5.1).
    let width = length(node, "width")?
        .and_then(|length| length.resolve_size(context.user_width, &context.font))
        .unwrap_or(context.user_width);
    let height = length(node, "height")?
        .and_then(|length| length.resolve_size(context.user_height, &context.font))
        .unwrap_or(context.user_height);
    if width <= 0.0 || height <= 0.0 {
        return Ok(());
    }
    let view_box = node.attribute("viewBox").and_then(ViewBox::parse);
    if view_box.is_some_and(|view_box| view_box.width <= 0.0 || view_box.height <= 0.0) {
        return Ok(());
    }
    let preserve = node
        .attribute("preserveAspectRatio")
        .and_then(SvgPreserveAspectRatio::parse)
        .unwrap_or(SvgPreserveAspectRatio::DEFAULT);
    let inner = match view_box {
        Some(view_box) => ViewportTransform::for_viewport(
            PhysicalRect::new(x, y, width, height),
            view_box,
            preserve,
        ),
        None => ViewportTransform {
            translate_x: x,
            translate_y: y,
            ..ViewportTransform::IDENTITY
        },
    };
    let child = Context {
        user_width: view_box.map_or(width, |view_box| view_box.width),
        user_height: view_box.map_or(height, |view_box| view_box.height),
        transform: context.transform.compose(inner),
        font: context.font,
    };
    layout_children(node, &child, rects)
}

fn layout_rect(
    node: &SvgNode<'_>,
    context: &Context,
    rects: &mut Vec<SvgRect>,
) -> Result<(), LayoutError> {
    let x = length(node, "x")?
        .and_then(|length| length.resolve_coordinate(context.user_width, &context.font))
        .unwrap_or(0.0);
    let y = length(node, "y")?
        .and_then(|length| length.resolve_coordinate(context.user_height, &context.font))
        .unwrap_or(0.0);
    // `auto` is 0 for the shape's width and height, and a zero or negative size
    // disables rendering (SVG 2 §10.2).
    let width = length(node, "width")?
        .and_then(|length| length.resolve_size(context.user_width, &context.font))
        .unwrap_or(0.0);
    let height = length(node, "height")?
        .and_then(|length| length.resolve_size(context.user_height, &context.font))
        .unwrap_or(0.0);
    if width <= 0.0 || height <= 0.0 {
        return Ok(());
    }
    let (rx, ry) = corner_radii(node, width, height, &context.font)?;
    rects.push(SvgRect {
        rect: context
            .transform
            .map_rect(PhysicalRect::new(x, y, width, height)),
        rx: rx * context.transform.scale_x,
        ry: ry * context.transform.scale_y,
    });
    Ok(())
}

/// Used `rx`/`ry` for a `<rect>` (SVG 2 §10.2): mirror `auto`, then clamp to half
/// the used width or height so the straight segments never invert.
fn corner_radii(
    node: &SvgNode<'_>,
    width: f64,
    height: f64,
    font: &ValueContext,
) -> Result<(f64, f64), LayoutError> {
    let rx = length(node, "rx")?.and_then(|length| length.resolve_size(width, font));
    let ry = length(node, "ry")?.and_then(|length| length.resolve_size(height, font));
    let (rx, ry) = match (rx, ry) {
        (None, None) => (0.0, 0.0),
        (Some(rx), None) => (rx, rx),
        (None, Some(ry)) => (ry, ry),
        (Some(rx), Some(ry)) => (rx, ry),
    };
    Ok((rx.min(width / 2.0), ry.min(height / 2.0)))
}

fn length(node: &SvgNode<'_>, name: &str) -> Result<Option<SvgLength>, LayoutError> {
    node.attribute(name).map_or(Ok(None), parse_length)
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
    use crate::fragment::PhysicalRect;

    fn near(label: &str, actual: f64, expected: f64) -> Result<(), String> {
        if (actual - expected).abs() <= 0.01 {
            Ok(())
        } else {
            Err(format!("{label}: {actual} != {expected}"))
        }
    }

    fn near_rect(label: &str, actual: PhysicalRect, expected: PhysicalRect) -> Result<(), String> {
        near(&format!("{label} x"), actual.x, expected.x)?;
        near(&format!("{label} y"), actual.y, expected.y)?;
        near(&format!("{label} width"), actual.width, expected.width)?;
        near(&format!("{label} height"), actual.height, expected.height)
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

    fn render(
        attributes: &[(&str, &str)],
        children: &[SvgNode<'_>],
        available_inline: f64,
    ) -> Result<SvgLayout, String> {
        layout_svg(
            &svg(attributes, children),
            &ConstraintSpace::horizontal(available_inline),
        )
        .map_err(|err| err.to_string())
    }

    #[test]
    fn view_box_ratio_sizes_an_auto_viewport() -> Result<(), String> {
        let layout = render(&[("viewBox", "0 0 100 50")], &[], 800.0)?;
        near("width", layout.width, 800.0)?;
        near("height", layout.height, 400.0)?;
        near("scale x", layout.transform.scale_x, 8.0)?;
        near("scale y", layout.transform.scale_y, 8.0)?;
        assert!(layout.is_rendered());
        Ok(())
    }

    #[test]
    fn default_object_size_when_nothing_is_specified() -> Result<(), String> {
        let layout = render(&[], &[], 800.0)?;
        near("width", layout.width, 300.0)?;
        near("height", layout.height, 150.0)
    }

    #[test]
    fn definite_width_uses_the_view_box_ratio_for_height() -> Result<(), String> {
        let layout = render(&[("width", "40"), ("viewBox", "0 0 200 100")], &[], 800.0)?;
        near("width", layout.width, 40.0)?;
        near("height", layout.height, 20.0)
    }

    #[test]
    fn definite_height_uses_the_view_box_ratio_for_width() -> Result<(), String> {
        let layout = render(&[("height", "40"), ("viewBox", "0 0 200 100")], &[], 800.0)?;
        near("width", layout.width, 80.0)?;
        near("height", layout.height, 40.0)
    }

    #[test]
    fn definite_sizes_win_over_the_ratio() -> Result<(), String> {
        let layout = render(
            &[("width", "120"), ("height", "60"), ("viewBox", "0 0 10 10")],
            &[],
            800.0,
        )?;
        near("width", layout.width, 120.0)?;
        near("height", layout.height, 60.0)
    }

    #[test]
    fn percent_width_resolves_against_the_containing_block() -> Result<(), String> {
        let layout = render(&[("width", "50%")], &[], 640.0)?;
        near("width", layout.width, 320.0)?;
        near("height", layout.height, 150.0)
    }

    #[test]
    fn percent_height_needs_a_definite_containing_block() -> Result<(), String> {
        let root = svg(&[("height", "50%")], &[]);
        let indefinite = layout_svg(&root, &ConstraintSpace::horizontal(640.0))
            .map_err(|err| err.to_string())?;
        near("indefinite width", indefinite.width, 300.0)?;
        near("indefinite height", indefinite.height, 150.0)?;
        let mut constraint = ConstraintSpace::horizontal(640.0);
        constraint.available_block = Some(400.0);
        let definite = layout_svg(&root, &constraint).map_err(|err| err.to_string())?;
        near("definite width", definite.width, 300.0)?;
        near("definite height", definite.height, 200.0)
    }

    #[test]
    fn length_units_convert_to_user_units() -> Result<(), String> {
        let layout = render(&[("width", "1in")], &[], 800.0)?;
        near("width", layout.width, 96.0)?;
        near("height", layout.height, 150.0)
    }

    #[test]
    fn font_relative_units_resolve_against_font_metrics() -> Result<(), String> {
        // Spec: CSS Values 4 §5.1.1 — `em` is the element's computed font
        // size, `rem` the root font size, and `ex`/`ch` are font metrics.
        // The default context is 16px / 16px.
        let layout = render(&[("width", "2em")], &[], 800.0)?;
        near("em width", layout.width, 32.0)?;
        near("em height", layout.height, 150.0)?;
        let root = render(&[("height", "2rem"), ("width", "40")], &[], 800.0)?;
        near("rem height", root.height, 32.0)?;
        let ex = render(&[("width", "4ex")], &[], 800.0)?;
        near("ex width", ex.width, 32.0)?;
        let ch = render(&[("width", "8ch")], &[], 800.0)?;
        near("ch width", ch.width, 64.0)?;
        Ok(())
    }

    #[test]
    fn font_relative_shape_attributes_use_the_element_font() -> Result<(), String> {
        // Spec: CSS Values 4 §5.1.1 and SVG 2 §8.9. A geometry attribute is
        // a CSS length, so `1em` resolves against the element's font size.
        let child = rect(&[
            ("x", "1em"),
            ("y", "2ex"),
            ("width", "4em"),
            ("height", "100"),
        ]);
        let children = [child];
        let root = svg(&[("width", "200"), ("viewBox", "0 0 200 100")], &children);
        let constraint = ConstraintSpace::horizontal(200.0);
        let layout = layout_svg(&root, &constraint).map_err(|err| err.to_string())?;
        near_rect(
            "rect",
            layout.rects[0].rect,
            PhysicalRect::new(16.0, 16.0, 64.0, 100.0),
        )?;
        Ok(())
    }

    #[test]
    fn explicit_font_context_overrides_the_default() -> Result<(), String> {
        // A caller that knows the element's computed font passes it through
        // instead of accepting the 16px initial font size.
        let root = svg(&[("width", "2em")], &[]);
        let sizing = SvgSizing::from_attributes(root.attributes).map_err(|err| err.to_string())?;
        let used =
            sizing.used_size_with_font(&ConstraintSpace::horizontal(800.0), None, 10.0, 20.0);
        near("em width", used.width, 20.0)?;
        near("em height", used.height, 150.0)?;
        Ok(())
    }

    #[test]
    fn view_box_meet_centers_content() -> Result<(), String> {
        let child = rect(&[("x", "0"), ("y", "0"), ("width", "50"), ("height", "50")]);
        let layout = render(
            &[
                ("width", "300"),
                ("height", "150"),
                ("viewBox", "0 0 100 100"),
            ],
            &[child],
            800.0,
        )?;
        near("scale", layout.transform.scale_x, 1.5)?;
        near("translate x", layout.transform.translate_x, 75.0)?;
        near("translate y", layout.transform.translate_y, 0.0)?;
        near_rect(
            "rect",
            layout.rects[0].rect,
            PhysicalRect::new(75.0, 0.0, 75.0, 75.0),
        )
    }

    #[test]
    fn view_box_slice_covers_the_viewport() -> Result<(), String> {
        let child = rect(&[("width", "50"), ("height", "50")]);
        let layout = render(
            &[
                ("width", "300"),
                ("height", "150"),
                ("viewBox", "0 0 100 100"),
                ("preserveAspectRatio", "xMidYMid slice"),
            ],
            &[child],
            800.0,
        )?;
        near("scale", layout.transform.scale_x, 3.0)?;
        near("translate x", layout.transform.translate_x, 0.0)?;
        near("translate y", layout.transform.translate_y, -75.0)?;
        near_rect(
            "rect",
            layout.rects[0].rect,
            PhysicalRect::new(0.0, -75.0, 150.0, 150.0),
        )
    }

    #[test]
    fn view_box_none_stretches_each_axis() -> Result<(), String> {
        let child = rect(&[("width", "50"), ("height", "50")]);
        let layout = render(
            &[
                ("width", "300"),
                ("height", "150"),
                ("viewBox", "0 0 100 100"),
                ("preserveAspectRatio", "none"),
            ],
            &[child],
            800.0,
        )?;
        near("scale x", layout.transform.scale_x, 3.0)?;
        near("scale y", layout.transform.scale_y, 1.5)?;
        near_rect(
            "rect",
            layout.rects[0].rect,
            PhysicalRect::new(0.0, 0.0, 150.0, 75.0),
        )
    }

    #[test]
    fn view_box_offset_translates_content() -> Result<(), String> {
        let child = rect(&[("x", "10"), ("y", "20"), ("width", "100"), ("height", "50")]);
        let layout = render(
            &[
                ("width", "100"),
                ("height", "50"),
                ("viewBox", "10 20 100 50"),
            ],
            &[child],
            800.0,
        )?;
        near("translate x", layout.transform.translate_x, -10.0)?;
        near("translate y", layout.transform.translate_y, -20.0)?;
        near_rect(
            "rect",
            layout.rects[0].rect,
            PhysicalRect::new(0.0, 0.0, 100.0, 50.0),
        )
    }

    #[test]
    fn view_box_alignment_x_max_keeps_content_at_the_right() -> Result<(), String> {
        let child = rect(&[("width", "20"), ("height", "20")]);
        let layout = render(
            &[
                ("width", "300"),
                ("height", "200"),
                ("viewBox", "0 0 100 100"),
                ("preserveAspectRatio", "xMaxYMax meet"),
            ],
            &[child],
            800.0,
        )?;
        near("scale", layout.transform.scale_x, 2.0)?;
        near("translate x", layout.transform.translate_x, 100.0)?;
        near("translate y", layout.transform.translate_y, 0.0)?;
        near_rect(
            "rect",
            layout.rects[0].rect,
            PhysicalRect::new(100.0, 0.0, 40.0, 40.0),
        )
    }

    #[test]
    fn zero_sized_view_box_disables_rendering() -> Result<(), String> {
        let child = rect(&[("width", "10"), ("height", "10")]);
        let layout = render(&[("viewBox", "0 0 0 10")], &[child], 800.0)?;
        assert!(!layout.is_rendered());
        assert_eq!(layout.rects.len(), 0, "no boxes are produced");
        Ok(())
    }

    #[test]
    fn invalid_view_box_keeps_the_identity_mapping() -> Result<(), String> {
        let child = rect(&[("x", "10"), ("y", "10"), ("width", "20"), ("height", "20")]);
        let layout = render(&[("viewBox", "0 0 -10 10")], &[child], 800.0)?;
        near("scale x", layout.transform.scale_x, 1.0)?;
        near("translate x", layout.transform.translate_x, 0.0)?;
        near_rect(
            "rect",
            layout.rects[0].rect,
            PhysicalRect::new(10.0, 10.0, 20.0, 20.0),
        )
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
        let layout = render(
            &[
                ("width", "200"),
                ("height", "100"),
                ("viewBox", "0 0 200 100"),
            ],
            &[child],
            800.0,
        )?;
        near_rect(
            "rect",
            layout.rects[0].rect,
            PhysicalRect::new(20.0, 10.0, 100.0, 25.0),
        )
    }

    #[test]
    fn negative_rect_offsets_preserve_absolute_and_percentage_coordinates() -> Result<(), String> {
        let child = rect(&[
            ("x", "-25%"),
            ("y", "-5px"),
            ("width", "80"),
            ("height", "30"),
        ]);
        let layout = render(&[("width", "200"), ("height", "100")], &[child], 800.0)?;
        near_rect(
            "offset",
            layout.rects[0].rect,
            PhysicalRect::new(-50.0, -5.0, 80.0, 30.0),
        )
    }

    #[test]
    fn rect_corner_radii_mirror_then_clamp() -> Result<(), String> {
        let child = rect(&[
            ("x", "10"),
            ("y", "10"),
            ("width", "100"),
            ("height", "30"),
            ("rx", "80"),
        ]);
        let layout = render(&[("width", "200"), ("height", "100")], &[child], 800.0)?;
        near("rx", layout.rects[0].rx, 50.0)?;
        near("ry", layout.rects[0].ry, 15.0)
    }

    #[test]
    fn rect_without_a_positive_size_is_not_rendered() -> Result<(), String> {
        let missing = rect(&[("width", "10")]);
        let layout = render(&[("width", "200")], &[missing], 800.0)?;
        assert_eq!(layout.rects.len(), 0, "no boxes are produced");
        let negative = rect(&[("width", "-10"), ("height", "10")]);
        let layout = render(&[("width", "200")], &[negative], 800.0)?;
        assert_eq!(layout.rects.len(), 0, "no boxes are produced");
        Ok(())
    }

    #[test]
    fn never_rendered_children_are_skipped() -> Result<(), String> {
        let painter = rect(&[("width", "10"), ("height", "10")]);
        let defs = node("defs", &[], std::slice::from_ref(&painter));
        let title = node("title", &[], &[]);
        let layout = render(
            &[("width", "200"), ("height", "100")],
            &[defs, title],
            800.0,
        )?;
        assert_eq!(layout.rects.len(), 0, "no boxes are produced");
        Ok(())
    }

    #[test]
    fn groups_and_links_keep_their_children() -> Result<(), String> {
        let painter = rect(&[("x", "5"), ("y", "5"), ("width", "10"), ("height", "10")]);
        let group = node("g", &[], std::slice::from_ref(&painter));
        let link = node("a", &[], std::slice::from_ref(&group));
        let layout = render(&[("width", "200"), ("height", "100")], &[link], 800.0)?;
        near_rect(
            "rect",
            layout.rects[0].rect,
            PhysicalRect::new(5.0, 5.0, 10.0, 10.0),
        )
    }

    #[test]
    fn nested_svg_establishes_a_new_viewport() -> Result<(), String> {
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
        let layout = render(&[("width", "200"), ("height", "200")], &[inner], 800.0)?;
        near_rect(
            "rect",
            layout.rects[0].rect,
            PhysicalRect::new(10.0, 10.0, 50.0, 50.0),
        )
    }

    #[test]
    fn unsupported_shape_is_reported() -> Result<(), String> {
        let circle = node("circle", &[("r", "5")], &[]);
        let root = svg(&[("width", "200")], std::slice::from_ref(&circle));
        match layout_svg(&root, &ConstraintSpace::horizontal(800.0)) {
            Err(LayoutError::Unsupported { property, value }) => {
                assert_eq!(property, "svg element");
                assert_eq!(value, "circle");
                Ok(())
            }
            other => Err(format!("{other:?}")),
        }
    }

    #[test]
    fn root_transform_is_reported() -> Result<(), String> {
        let root = svg(&[("width", "200"), ("transform", "rotate(45)")], &[]);
        match layout_svg(&root, &ConstraintSpace::horizontal(800.0)) {
            Err(LayoutError::Unsupported { property, value }) => {
                assert_eq!(property, "transform");
                assert_eq!(value, "rotate(45)");
                Ok(())
            }
            other => Err(format!("{other:?}")),
        }
    }

    #[test]
    fn transform_attribute_is_reported() -> Result<(), String> {
        let painter = rect(&[("width", "10"), ("height", "10"), ("transform", "scale(2)")]);
        let root = svg(&[("width", "200")], std::slice::from_ref(&painter));
        match layout_svg(&root, &ConstraintSpace::horizontal(800.0)) {
            Err(LayoutError::Unsupported { property, value }) => {
                assert_eq!(property, "transform");
                assert_eq!(value, "scale(2)");
                Ok(())
            }
            other => Err(format!("{other:?}")),
        }
    }

    #[test]
    fn baseline_and_fragment_mirror_the_viewport() -> Result<(), String> {
        let painter = rect(&[("x", "5"), ("y", "5"), ("width", "10"), ("height", "10")]);
        let layout = render(
            &[
                ("width", "120"),
                ("height", "60"),
                ("viewBox", "0 0 120 60"),
            ],
            &[painter],
            800.0,
        )?;
        near("baseline", layout.baseline(), 60.0)?;
        let fragment = layout.into_fragment();
        assert_eq!(fragment.kind, FragmentKind::InlineBlock);
        near_rect(
            "fragment",
            fragment.rect,
            PhysicalRect::new(0.0, 0.0, 120.0, 60.0),
        )?;
        assert_eq!(fragment.children.len(), 1);
        assert_eq!(fragment.children[0].kind, FragmentKind::Block);
        near_rect(
            "child",
            fragment.children[0].rect,
            PhysicalRect::new(5.0, 5.0, 10.0, 10.0),
        )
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
