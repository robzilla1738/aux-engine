//! Per-box decoration: background, border, `border-radius`, and outline.
//!
//! [`emit_box`] is called once per box fragment. It appends the box's display
//! items in CSS 2.2 Appendix E order — background, then border, then outline —
//! before the traversal descends into the box's descendants.
//!
//! # Style input
//!
//! `ae-layout` keeps fragment border widths crate-private, so paint reconstructs
//! the border box from the box's computed style:
//! `border-{top,right,bottom,left}-{width,style,color}`. The width rule mirrors
//! layout's used values (CSS 2.2 §8.5.1): `none` and `hidden` force a zero width,
//! `thin`/`medium`/`thick` are 1, 3, and 5 px, and an absent width is the
//! `medium` initial value.
//!
//! The cascade expands physical border shorthands into longhands. Direct
//! style-map callers can also supply shorthands, so this module reads them
//! along with `border-radius` and `outline`. A longhand always wins over a
//! shorthand. Between shorthands
//! the order is `border-<side>` > `border-<edge>` > `border`; that tie-break is
//! documented here because a flat computed-style map cannot recover declaration
//! order.
//!
//! Absolute lengths (`px`, `cm`, `mm`, `Q`, `in`, `pt`, `pc`) resolve without a
//! used-value context. Font-relative units, viewport units, percentages where
//! the grammar has no basis, and `calc()` need context paint does not own, so
//! such a value is counted in [`BuildDiagnostics`] and the affected side, radius,
//! or outline is not painted instead of being approximated.
//!
//! # Geometry rules
//!
//! * A solid border is the band between the border box and the padding box.
//!   Sides that share one width, style, and color emit one closed ring path
//!   (outer subpath clockwise, inner subpath counter-clockwise, non-zero fill).
//!   Differing sides emit one mitered trapezoid per side, split along the corner
//!   diagonals of CSS 2.2 §8.5.3.
//! * `border-radius` quarters are cubic Bézier arcs with the standard [`KAPPA`]
//!   control constant, i.e. a documented path approximation whose maximum radial
//!   error is near 0.027% of the radius. Corner radii are normalized per CSS
//!   Backgrounds 3 §5.5 when adjacent radii overlap, and the inner ring radii are
//!   the outer radii minus the border width, floored at zero.
//! * A rounded box requires identical per-side decoration because the corner
//!   color split follows the corner bisector, which needs both sides' colors. A
//!   rounded box with differing sides is counted in
//!   `unsupported_radius_borders` and paints no border.
//! * `double` splits the width into two equal bands separated by a gap of the
//!   same size (CSS 2.2 §8.5.3). Below 3 px the bands would be sub-pixel, so the
//!   border is painted solid; that is the documented user-agent rule for thin
//!   double borders.
//! * `dotted` and `dashed` have a user-agent-defined pattern (CSS 2.2 §8.5.3).
//!   This phase fits a whole number of dashes per side so the pattern starts and
//!   ends with a dash: dash:gap is 1:1 for `dotted` and 3:1 for `dashed`, with a
//!   pitch near 2x and near 4x the border width respectively.
//! * An outline is painted outside the border box: its inner edge is the border
//!   box expanded by `outline-offset`, its outer edge is `outline-width` further
//!   out, and it follows the border radius offset by the same amounts. A box
//!   without a border radius keeps square outline corners. The outline is emitted
//!   right after the border rather than in Appendix E's final outline phase; the
//!   two orders differ only for descendants that overflow into the outline band.
//! * Collapsing-model table borders are resolved by layout from the whole grid
//!   (CSS 2.2 §17.6.2.1), which the fragment tree does not expose to paint. A
//!   table, row, or cell with a border in the collapsing model is counted in
//!   `collapsed_table_borders` and paints no border rather than painting its own
//!   full-width border in the wrong place.
//!
//! Spec: CSS 2.2 §8.5 (borders), §8.5.3 (border styles), §11.2 (`visibility`),
//! §14.2 and Appendix E (background painting area and paint order),
//! CSS Backgrounds 3 §3.7 (`background-clip`), §5.5 (`border-radius` bounds),
//! CSS UI 4 §2 (outline geometry).

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::many_single_char_names,
    clippy::too_many_lines
)]

pub(super) mod canvas;
mod gradient;
mod marker;
mod svg;

use std::collections::HashSet;

use ae_base::NodeSlot;
use ae_css::ComponentValue;
use ae_css::color::{CssColor, Rgba, parse_color_from_values};
use ae_css::parser::trim_whitespace_slice;
use ae_css::tokenizer::Token;
use ae_css::values::{LengthPercentage, LengthUnit};
use ae_layout::{Fragment, FragmentKind, PhysicalRect};
use ae_raster::{Color, FillRule, LinearColor, Path, PathBuilder, RasterError, Rect};
use ae_style::ComputedStyle;
use ae_style::computed::PropertyValue;

use super::BuildDiagnostics;
use crate::display::{DisplayItem, DisplayItemKind};
use crate::properties::{EffectNodeId, ScrollNodeId, TransformNodeId};

/// Absolute tolerance for CSS pixel comparisons.
const EPS: f64 = 1e-9;

/// Cubic-Bézier control constant for a quarter circle: `4/3 * (sqrt(2) - 1)`.
///
/// A quarter ellipse built with these controls is within about 0.027% of the
/// radius of the true arc, which is why rounded corners are documented as a path
/// approximation rather than exact arc geometry.
const KAPPA: f64 = 0.552_284_749_830_793_6;

/// Upper bound on the dashes fitted to one side of a dotted or dashed edge.
///
/// A hairline border on a very long side would otherwise emit tens of thousands
/// of items from a single computed style value.
const MAX_DASHES: f64 = 1024.0;

/// Border style keywords used to classify a shorthand component.
const BORDER_STYLE_WORDS: [&str; 10] = [
    "none", "hidden", "solid", "double", "dashed", "dotted", "groove", "ridge", "inset", "outset",
];

/// The four border-radius longhands in `[top-left, top-right, bottom-right,
/// bottom-left]` order.
const CORNER_NAMES: [&str; 4] = [
    "border-top-left-radius",
    "border-top-right-radius",
    "border-bottom-right-radius",
    "border-bottom-left-radius",
];

/// Horizontal and vertical components of one `border-radius` corner.
type RadiusSpec = (LengthPercentage, LengthPercentage);

/// Spec: CSS 2.2 §17.5.1 and §17.6.1. Touching cells tile the table layer.
/// Antialiasing both sides of a grid line independently would let the backdrop
/// show through. Snap shared edges once at raster precision, leaving outside
/// edges, border spacing and the fractional positions of cell contents intact.
#[derive(Default)]
pub(super) struct SharedGridLines {
    columns: HashSet<u32>,
    rows: HashSet<u32>,
}

impl SharedGridLines {
    pub(super) fn collect(table: &Fragment) -> Self {
        let boxes = table
            .children
            .iter()
            .filter(|row| matches!(row.kind, FragmentKind::TableRow))
            .flat_map(|row| std::iter::once(row).chain(&row.children))
            .filter_map(|fragment| BoxRect::from_physical(fragment.rect))
            .filter(|rect| !rect.is_empty());
        let mut lines = Self::default();
        let mut ends = Self::default();
        for rect in boxes {
            lines.columns.insert((rect.x0 as f32).to_bits());
            lines.rows.insert((rect.y0 as f32).to_bits());
            ends.columns.insert((rect.x1 as f32).to_bits());
            ends.rows.insert((rect.y1 as f32).to_bits());
        }
        lines.columns.retain(|line| ends.columns.contains(line));
        lines.rows.retain(|line| ends.rows.contains(line));
        lines
    }

    fn align(&self, rect: BoxRect) -> BoxRect {
        let snap = |lines: &HashSet<u32>, edge: f64| {
            let pixel = edge as f32;
            if lines.contains(&pixel.to_bits()) {
                f64::from(pixel.round())
            } else {
                edge
            }
        };
        let x0 = snap(&self.columns, rect.x0);
        let y0 = snap(&self.rows, rect.y0);
        BoxRect {
            x0,
            y0,
            x1: snap(&self.columns, rect.x1).max(x0),
            y1: snap(&self.rows, rect.y1).max(y0),
        }
    }
}

/// Clip only the relevant graphics or decorations inside an element.
pub(super) struct ItemClip {
    pub bounds: Rect,
    pub items: std::ops::Range<usize>,
}

pub(super) struct BoxPaint<'a> {
    pub images: Option<&'a crate::display::ImagePaintStore>,
    pub text: &'a mut super::text::TextDiagnostics,
    pub canvas_source: Option<NodeSlot>,
}

/// Emits background, border, and outline items for one box fragment.
pub(super) fn emit_box(
    fragment: &Fragment,
    grid: Option<&SharedGridLines>,
    slot: NodeSlot,
    computed: &ComputedStyle,
    paint: &mut BoxPaint<'_>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) -> (Vec<ItemClip>, usize) {
    let images = paint.images;
    let mut clips = Vec::new();
    if !paints_visible(computed) {
        return (clips, items.len());
    }
    let Some(rect) = BoxRect::from_physical(fragment.rect) else {
        diagnostics.invalid_rects += 1;
        return (clips, items.len());
    };
    let fieldset = fragment.fieldset_border().and_then(|(border, gap)| {
        Some((
            BoxRect::from_physical(border)?,
            BoxRect::from_physical(gap)?,
        ))
    });
    let rect = fieldset.map_or(rect, |(border, _)| border);
    let rect = match (&fragment.kind, grid) {
        (FragmentKind::TableRow | FragmentKind::TableCell, Some(lines)) => lines.align(rect),
        _ => rect,
    };
    let corners = resolve_corners(computed, rect, diagnostics);
    if fragment.box_pseudo.is_some()
        || paint.canvas_source.is_none()
        || fragment.node != paint.canvas_source
    {
        if clips_to_border_box(computed) {
            emit_background(rect, corners, computed, slot, diagnostics, items);
        } else {
            diagnostics.unresolved_backgrounds += 1;
        }
        let padding_box = rect.inset(Edges {
            top: fragment.border.top,
            right: fragment.border.right,
            bottom: fragment.border.bottom,
            left: fragment.border.left,
        });
        emit_background_image(
            rect,
            fragment.padding_origin(),
            corners,
            padding_box,
            computed,
            slot,
            images,
            diagnostics,
            items,
        );
    }
    if matches!(
        computed.get("display"),
        Some(PropertyValue::Keyword(kind)) if kind == "list-item" || kind == "flow-root list-item"
    ) {
        marker::paint(fragment, rect, computed, slot, diagnostics, items);
    }
    emit_element_image(rect, fragment, slot, images, diagnostics, items);
    emit_canvas_bitmap(fragment, rect, slot, images, diagnostics, items);
    emit_frame_bitmap(fragment, rect, computed, slot, images, diagnostics, items);
    let svg_clip = fragment
        .node
        .and_then(|node| images?.svg.get(&node))
        .and_then(|draws| emit_svg(rect, draws, slot, paint.text, diagnostics, items));
    if let Some(clip) = svg_clip {
        clips.push(clip);
    }
    if !rect.is_empty() {
        let start = items.len();
        emit_borders(
            &fragment.kind,
            rect,
            corners,
            computed,
            slot,
            diagnostics,
            items,
        );
        if let Some((_, gap)) = fieldset
            && start < items.len()
        {
            clip_legend_gap(rect, gap, start, items, &mut clips);
        }
    }
    // An outline is painted outside the border box, so a zero-area box still
    // shows its outline (for example a focus ring on an empty element).
    let outline_start = items.len();
    emit_outline(rect, corners, computed, slot, diagnostics, items);
    (clips, outline_start)
}

/// WHATWG HTML §15.3.12. Intersect the border with three disjoint
/// rectangles outside the legend. Reuse the original border geometry so
/// patterns and rounded corners have the same phase on both sides.
fn clip_legend_gap(
    rect: BoxRect,
    gap: BoxRect,
    start: usize,
    items: &mut Vec<DisplayItem>,
    clips: &mut Vec<ItemClip>,
) {
    let left = gap.x0.clamp(rect.x0, rect.x1);
    let right = gap.x1.clamp(rect.x0, rect.x1);
    let bottom = gap.y1.clamp(rect.y0, rect.y1);
    if left >= right || bottom <= rect.y0 {
        return;
    }
    let borders = items.split_off(start);
    for part in [
        BoxRect { x1: left, ..rect },
        BoxRect { x0: right, ..rect },
        BoxRect {
            x0: left,
            x1: right,
            y0: bottom,
            ..rect
        },
    ] {
        if !part.is_empty()
            && let Some(bounds) = part.raster()
        {
            let from = items.len();
            items.extend_from_slice(&borders);
            clips.push(ItemClip {
                bounds,
                items: from..items.len(),
            });
        }
    }
}

/// Whether the computed `visibility` lets this box paint its decoration.
///
/// Spec: CSS 2.2 §11.2 — `hidden` boxes take up space but paint nothing, and a
/// descendant may opt back in, so the decision stays per fragment.
fn paints_visible(computed: &ComputedStyle) -> bool {
    match computed.get("visibility") {
        Some(PropertyValue::Keyword(keyword)) => {
            !keyword.eq_ignore_ascii_case("hidden") && !keyword.eq_ignore_ascii_case("collapse")
        }
        _ => true,
    }
}

/// A finite, non-inverted border box in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
struct BoxRect {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl BoxRect {
    /// Converts a layout rectangle, rejecting non-finite or negative geometry.
    fn from_physical(rect: PhysicalRect) -> Option<Self> {
        let finite = [rect.x, rect.y, rect.width, rect.height]
            .iter()
            .all(|value| value.is_finite());
        if !finite || rect.width < 0.0 || rect.height < 0.0 {
            return None;
        }
        Some(Self {
            x0: rect.x,
            y0: rect.y,
            x1: rect.x + rect.width,
            y1: rect.y + rect.height,
        })
    }

    fn width(self) -> f64 {
        self.x1 - self.x0
    }

    fn height(self) -> f64 {
        self.y1 - self.y0
    }

    fn is_empty(self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    /// Converts to a raster rectangle, rejecting values `f32` cannot represent.
    fn raster(self) -> Option<Rect> {
        Rect::from_xywh(
            self.x0 as f32,
            self.y0 as f32,
            self.width() as f32,
            self.height() as f32,
        )
        .ok()
    }

    /// Insets the box by `edges`, clamping each axis at its midpoint so opposing
    /// edges never cross when the borders are thicker than the box.
    fn inset(self, edges: Edges<f64>) -> Self {
        let (x0, x1) = clamp_pair(
            self.x0 + edges.left,
            self.x1 - edges.right,
            self.x0,
            self.x1,
        );
        let (y0, y1) = clamp_pair(
            self.y0 + edges.top,
            self.y1 - edges.bottom,
            self.y0,
            self.y1,
        );
        Self { x0, y0, x1, y1 }
    }

    /// Expands the box by `amount` on every side. A negative amount insets it.
    fn expand(self, amount: f64) -> Self {
        self.inset(Edges {
            top: -amount,
            right: -amount,
            bottom: -amount,
            left: -amount,
        })
    }
}

/// Orders a pair of edges, collapsing both to the midpoint when they cross.
fn clamp_pair(low: f64, high: f64, outer_low: f64, outer_high: f64) -> (f64, f64) {
    if low <= high {
        (low, high)
    } else {
        let mid = f64::midpoint(outer_low, outer_high);
        (mid, mid)
    }
}

/// One value per physical edge.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Edges<T> {
    top: T,
    right: T,
    bottom: T,
    left: T,
}

impl<T: Copy> Edges<T> {
    fn all(value: T) -> Self {
        Self {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }
}

/// A corner radius with independent horizontal and vertical axes.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Radius {
    x: f64,
    y: f64,
}

impl Radius {
    fn is_zero(self) -> bool {
        self.x <= EPS && self.y <= EPS
    }
}

/// The four corner radii of a box.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Corners {
    top_left: Radius,
    top_right: Radius,
    bottom_right: Radius,
    bottom_left: Radius,
}

impl Corners {
    fn all(radius: Radius) -> Self {
        Self {
            top_left: radius,
            top_right: radius,
            bottom_right: radius,
            bottom_left: radius,
        }
    }

    fn is_zero(self) -> bool {
        self.top_left.is_zero()
            && self.top_right.is_zero()
            && self.bottom_right.is_zero()
            && self.bottom_left.is_zero()
    }

    /// Shrinks every radius by `amount`, floored at zero.
    ///
    /// The inner edge of a border is concentric with its outer edge, so its
    /// radius is the outer radius minus the border width — the concentric-corner
    /// rule browsers use for the inner edge of a rounded border.
    fn shrink(self, amount: f64) -> Self {
        let shrink = |radius: Radius| Radius {
            x: (radius.x - amount).max(0.0),
            y: (radius.y - amount).max(0.0),
        };
        Self {
            top_left: shrink(self.top_left),
            top_right: shrink(self.top_right),
            bottom_right: shrink(self.bottom_right),
            bottom_left: shrink(self.bottom_left),
        }
    }

    /// Grows every radius by `amount` for an outward offset such as an outline.
    fn grow(self, amount: f64) -> Self {
        let grow = |radius: Radius| Radius {
            x: (radius.x + amount).max(0.0),
            y: (radius.y + amount).max(0.0),
        };
        Self {
            top_left: grow(self.top_left),
            top_right: grow(self.top_right),
            bottom_right: grow(self.bottom_right),
            bottom_left: grow(self.bottom_left),
        }
    }

    /// Scales all radii down when adjacent radii overlap a side (CSS
    /// Backgrounds 3 §5.5).
    fn normalize(self, width: f64, height: f64) -> Self {
        let mut factor = 1.0_f64;
        let constraints = [
            (self.top_left.x + self.top_right.x, width),
            (self.bottom_left.x + self.bottom_right.x, width),
            (self.top_left.y + self.bottom_left.y, height),
            (self.top_right.y + self.bottom_right.y, height),
        ];
        for (sum, side) in constraints {
            if sum > EPS && side >= 0.0 {
                factor = factor.min(side / sum);
            }
        }
        if factor >= 1.0 {
            return self;
        }
        let scale = |radius: Radius| Radius {
            x: (radius.x * factor).max(0.0),
            y: (radius.y * factor).max(0.0),
        };
        Self {
            top_left: scale(self.top_left),
            top_right: scale(self.top_right),
            bottom_right: scale(self.bottom_right),
            bottom_left: scale(self.bottom_left),
        }
    }
}

/// Resolved border style this phase can paint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BorderStyle {
    Solid,
    Double,
    Dashed,
    Dotted,
}

/// One paintable border side.
#[derive(Debug, Clone, Copy, PartialEq)]
struct BorderSide {
    width: f64,
    style: BorderStyle,
    color: Rgba,
}

/// A computed `border-*-width` value before it is combined with other sources.
#[derive(Debug, Clone, Copy, PartialEq)]
enum WidthSpec {
    Px(f64),
    /// The `medium` initial value applies.
    Initial,
    Unresolved,
}

/// A computed `border-*-style` or `outline-style` value.
#[derive(Debug, Clone, Copy, PartialEq)]
enum StyleSpec {
    Style(BorderStyle),
    /// `none` or `hidden`: the side paints nothing.
    None,
    /// A valid style this phase cannot paint exactly.
    Unsupported,
}

/// A computed `border-*-color` or `outline-color` value.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ColorSpec {
    Color(Rgba),
    CurrentColor,
    Unresolved,
}

/// The width, style, and color one `border`/`border-<side>`/`outline` shorthand
/// supplies.
#[derive(Debug, Clone, Copy, PartialEq)]
struct BorderShorthand {
    width: WidthSpec,
    style: StyleSpec,
    color: ColorSpec,
}

/// Resolves the four border sides of a box from longhands and shorthands.
fn resolve_sides(
    computed: &ComputedStyle,
    diagnostics: &mut BuildDiagnostics,
) -> Edges<Option<BorderSide>> {
    let current = computed.current_color();
    let border = match computed.get("border") {
        Some(value) => shorthand_or_count(value, current, diagnostics),
        None => None,
    };
    let shorthands = SideShorthands {
        border,
        edge_widths: computed.get("border-width").and_then(edge_widths),
        edge_styles: computed.get("border-style").and_then(edge_styles),
        edge_colors: computed
            .get("border-color")
            .and_then(|value| edge_colors(value, current)),
    };
    let sides: [Option<BorderSide>; 4] =
        std::array::from_fn(|index| resolve_side(computed, index, shorthands, diagnostics));
    Edges {
        top: sides[0],
        right: sides[1],
        bottom: sides[2],
        left: sides[3],
    }
}

/// The shorthand values that apply to every side, already split into edges.
#[derive(Debug, Clone, Copy)]
struct SideShorthands {
    border: Option<BorderShorthand>,
    edge_widths: Option<[WidthSpec; 4]>,
    edge_styles: Option<[StyleSpec; 4]>,
    edge_colors: Option<[ColorSpec; 4]>,
}

/// Longhand and `border-<side>` shorthand names, in `[top, right, bottom, left]`
/// order: `(style, width, color, shorthand)`.
const SIDE_PROPERTIES: [(&str, &str, &str, &str); 4] = [
    (
        "border-top-style",
        "border-top-width",
        "border-top-color",
        "border-top",
    ),
    (
        "border-right-style",
        "border-right-width",
        "border-right-color",
        "border-right",
    ),
    (
        "border-bottom-style",
        "border-bottom-width",
        "border-bottom-color",
        "border-bottom",
    ),
    (
        "border-left-style",
        "border-left-width",
        "border-left-color",
        "border-left",
    ),
];

/// Resolves one border side, counting values this phase cannot use.
///
/// Precedence is longhand, then `border-<side>`, then `border-<edge>`, then
/// `border`, then the property's initial value.
fn resolve_side(
    computed: &ComputedStyle,
    index: usize,
    shorthands: SideShorthands,
    diagnostics: &mut BuildDiagnostics,
) -> Option<BorderSide> {
    let (style_name, width_name, color_name, shorthand_name) = SIDE_PROPERTIES[index];
    let current = computed.current_color();
    let side_shorthand = computed
        .get(shorthand_name)
        .and_then(|value| shorthand_or_count(value, current, diagnostics));

    let style_spec = computed
        .get(style_name)
        .map(style_spec_from_property)
        .or_else(|| side_shorthand.map(|value| value.style))
        .or_else(|| shorthands.edge_styles.map(|values| values[index]))
        .or_else(|| shorthands.border.map(|value| value.style))
        .unwrap_or(StyleSpec::None);
    let width_spec = computed
        .get(width_name)
        .map(width_spec_from_property)
        .or_else(|| side_shorthand.map(|value| value.width))
        .or_else(|| shorthands.edge_widths.map(|values| values[index]))
        .or_else(|| shorthands.border.map(|value| value.width))
        .unwrap_or(WidthSpec::Initial);
    let color_spec = computed
        .get(color_name)
        .map(|value| color_spec_from_property(value, current))
        .or_else(|| side_shorthand.map(|value| value.color))
        .or_else(|| shorthands.edge_colors.map(|values| values[index]))
        .or_else(|| shorthands.border.map(|value| value.color))
        .unwrap_or(ColorSpec::CurrentColor);

    let style = match style_spec {
        StyleSpec::None => return None,
        StyleSpec::Style(style) => style,
        StyleSpec::Unsupported => {
            diagnostics.unsupported_border_styles += 1;
            return None;
        }
    };
    let width = match width_spec {
        WidthSpec::Px(width) => width.max(0.0),
        WidthSpec::Initial => 3.0,
        WidthSpec::Unresolved => {
            diagnostics.unresolved_borders += 1;
            return None;
        }
    };
    if width <= EPS {
        return None;
    }
    let color = match color_spec {
        ColorSpec::Color(color) => color,
        ColorSpec::CurrentColor => current,
        ColorSpec::Unresolved => {
            diagnostics.unresolved_borders += 1;
            return None;
        }
    };
    if color.a <= 0.0 {
        return None;
    }
    Some(BorderSide {
        width,
        style,
        color,
    })
}

/// Parses a `border`/`border-<side>`/`outline` shorthand, counting a failure.
fn shorthand_or_count(
    value: &PropertyValue,
    current: Rgba,
    diagnostics: &mut BuildDiagnostics,
) -> Option<BorderShorthand> {
    if let Ok(shorthand) = border_shorthand(value, current) {
        return Some(shorthand);
    }
    diagnostics.unresolved_borders += 1;
    None
}

/// Parses `<line-width> || <line-style> || <color>` in any order (CSS 2.2
/// §8.5.4). A repeated component makes the value invalid.
fn border_shorthand(value: &PropertyValue, current: Rgba) -> Result<BorderShorthand, ()> {
    let owned;
    let values: &[ComponentValue] = match value {
        PropertyValue::Tokens(values) => values,
        PropertyValue::Keyword(keyword) => {
            owned = [tagged_ident(keyword)];
            &owned
        }
        PropertyValue::LengthPercentage(length) => {
            return Ok(BorderShorthand {
                width: width_spec_length(length),
                style: StyleSpec::None,
                color: ColorSpec::CurrentColor,
            });
        }
        // A bare dynamic color never reaches the `border` shorthand (it computes
        // to deferred tokens instead); reject like `Color`.
        PropertyValue::Percentage(_)
        | PropertyValue::Number(_)
        | PropertyValue::Color(_)
        | PropertyValue::DynamicColor(_) => {
            return Err(());
        }
    };
    let mut width: Option<WidthSpec> = None;
    let mut style: Option<StyleSpec> = None;
    let mut color: Option<ColorSpec> = None;
    for group in value_groups(values) {
        if let [ComponentValue::PreservedToken(Token::Ident(ident))] = group {
            let keyword = ident.to_ascii_lowercase();
            if BORDER_STYLE_WORDS.contains(&keyword.as_str()) {
                set_once(&mut style, style_spec_keyword(&keyword))?;
                continue;
            }
            if matches!(keyword.as_str(), "thin" | "medium" | "thick") {
                set_once(&mut width, width_spec_keyword(&keyword))?;
                continue;
            }
            if let Ok(parsed) = parse_color_from_values(group) {
                set_once(&mut color, color_spec(parsed, current))?;
                continue;
            }
            return Err(());
        }
        if let Ok(parsed) = parse_color_from_values(group) {
            set_once(&mut color, color_spec(parsed, current))?;
            continue;
        }
        if let Ok(length) = LengthPercentage::parse(group) {
            set_once(&mut width, width_spec_length(&length))?;
            continue;
        }
        return Err(());
    }
    Ok(BorderShorthand {
        width: width.unwrap_or(WidthSpec::Initial),
        style: style.unwrap_or(StyleSpec::None),
        color: color.unwrap_or(ColorSpec::CurrentColor),
    })
}

/// Records `value` in `slot`, rejecting a repeated shorthand component.
fn set_once<T>(slot: &mut Option<T>, value: T) -> Result<(), ()> {
    if slot.is_some() {
        return Err(());
    }
    *slot = Some(value);
    Ok(())
}

/// Wraps a keyword ident as a component value so shorthand helpers can share
/// the token-based parsers.
fn tagged_ident(keyword: &str) -> ComponentValue {
    ComponentValue::PreservedToken(Token::Ident(keyword.to_owned()))
}

/// Splits a value into whitespace-separated component groups.
fn value_groups(values: &[ComponentValue]) -> Vec<&[ComponentValue]> {
    let trimmed = trim_whitespace_slice(values);
    let mut groups = Vec::new();
    let mut start = 0_usize;
    for (index, value) in trimmed.iter().enumerate() {
        if matches!(value, ComponentValue::PreservedToken(Token::Whitespace)) {
            if index > start {
                groups.push(&trimmed[start..index]);
            }
            start = index + 1;
        }
    }
    if start < trimmed.len() {
        groups.push(&trimmed[start..]);
    }
    groups
}

/// Expands one to four edge values into `[top, right, bottom, left]` indices.
fn expand_four(count: usize) -> Option<[usize; 4]> {
    match count {
        1 => Some([0, 0, 0, 0]),
        2 => Some([0, 1, 0, 1]),
        3 => Some([0, 1, 2, 1]),
        4 => Some([0, 1, 2, 3]),
        _ => None,
    }
}

/// Applies `parse` to a one-to-four value edge shorthand.
fn four_of<T: Copy>(
    groups: &[&[ComponentValue]],
    parse: impl Fn(&[ComponentValue]) -> T,
) -> Option<[T; 4]> {
    let map = expand_four(groups.len())?;
    Some([
        parse(groups[map[0]]),
        parse(groups[map[1]]),
        parse(groups[map[2]]),
        parse(groups[map[3]]),
    ])
}

/// Expands the `border-width` shorthand into per-edge widths.
fn edge_widths(value: &PropertyValue) -> Option<[WidthSpec; 4]> {
    match value {
        PropertyValue::Keyword(keyword) => Some([width_spec_keyword(keyword); 4]),
        PropertyValue::LengthPercentage(length) => Some([width_spec_length(length); 4]),
        PropertyValue::Tokens(values) => {
            let groups = value_groups(values);
            four_of(&groups, width_spec_component)
        }
        // `border-*-width` never computes to a color, so a dynamic here only
        // arrives from hand-built styles; treat like an unresolvable width.
        PropertyValue::Percentage(_)
        | PropertyValue::Number(_)
        | PropertyValue::Color(_)
        | PropertyValue::DynamicColor(_) => None,
    }
}

/// Expands the `border-style` shorthand into per-edge styles.
fn edge_styles(value: &PropertyValue) -> Option<[StyleSpec; 4]> {
    match value {
        PropertyValue::Keyword(keyword) => Some([style_spec_keyword(keyword); 4]),
        PropertyValue::Tokens(values) => {
            let groups = value_groups(values);
            four_of(&groups, style_spec_component)
        }
        _ => None,
    }
}

/// Expands the `border-color` shorthand into per-edge colors.
fn edge_colors(value: &PropertyValue, current: Rgba) -> Option<[ColorSpec; 4]> {
    match value {
        PropertyValue::Color(color) => Some([ColorSpec::Color(*color); 4]),
        PropertyValue::DynamicColor(dynamic) => {
            Some([ColorSpec::Color(dynamic.resolve(current, false)); 4])
        }
        PropertyValue::Keyword(keyword) => Some([color_spec_keyword(keyword); 4]),
        PropertyValue::Tokens(values) => {
            let groups = value_groups(values);
            four_of(&groups, |group| color_spec_component(group, current))
        }
        _ => None,
    }
}

fn width_spec_from_property(value: &PropertyValue) -> WidthSpec {
    match value {
        PropertyValue::Keyword(keyword) => width_spec_keyword(keyword),
        PropertyValue::LengthPercentage(length) => width_spec_length(length),
        PropertyValue::Number(number) if number.abs() <= EPS => WidthSpec::Px(0.0),
        PropertyValue::Tokens(values) => width_spec_component(values),
        _ => WidthSpec::Unresolved,
    }
}

fn width_spec_component(component: &[ComponentValue]) -> WidthSpec {
    if let [ComponentValue::PreservedToken(Token::Ident(ident))] = component {
        return width_spec_keyword(ident);
    }
    match LengthPercentage::parse(component) {
        Ok(length) => width_spec_length(&length),
        Err(_) => WidthSpec::Unresolved,
    }
}

fn width_spec_keyword(keyword: &str) -> WidthSpec {
    if keyword.eq_ignore_ascii_case("thin") {
        WidthSpec::Px(1.0)
    } else if keyword.eq_ignore_ascii_case("medium") {
        WidthSpec::Px(3.0)
    } else if keyword.eq_ignore_ascii_case("thick") {
        WidthSpec::Px(5.0)
    } else {
        WidthSpec::Unresolved
    }
}

fn width_spec_length(length: &LengthPercentage) -> WidthSpec {
    match length {
        LengthPercentage::Length(value, unit) => unit
            .to_px_absolute(*value)
            .map_or(WidthSpec::Unresolved, WidthSpec::Px),
        LengthPercentage::Percentage(_) | LengthPercentage::Calc(_) => WidthSpec::Unresolved,
    }
}

fn style_spec_from_property(value: &PropertyValue) -> StyleSpec {
    match value {
        PropertyValue::Keyword(keyword) => style_spec_keyword(keyword),
        PropertyValue::Tokens(values) => style_spec_component(values),
        _ => StyleSpec::Unsupported,
    }
}

fn style_spec_component(component: &[ComponentValue]) -> StyleSpec {
    if let [ComponentValue::PreservedToken(Token::Ident(ident))] = component {
        return style_spec_keyword(ident);
    }
    StyleSpec::Unsupported
}

fn style_spec_keyword(keyword: &str) -> StyleSpec {
    let keyword = keyword.to_ascii_lowercase();
    match keyword.as_str() {
        "none" | "hidden" => StyleSpec::None,
        "solid" => StyleSpec::Style(BorderStyle::Solid),
        "double" => StyleSpec::Style(BorderStyle::Double),
        "dashed" => StyleSpec::Style(BorderStyle::Dashed),
        "dotted" => StyleSpec::Style(BorderStyle::Dotted),
        _ => StyleSpec::Unsupported,
    }
}

fn color_spec_from_property(value: &PropertyValue, current: Rgba) -> ColorSpec {
    match value {
        PropertyValue::Color(color) => ColorSpec::Color(*color),
        PropertyValue::DynamicColor(dynamic) => ColorSpec::Color(dynamic.resolve(current, false)),
        PropertyValue::Tokens(values) => color_spec_component(values, current),
        PropertyValue::Keyword(keyword) => color_spec_keyword(keyword),
        _ => ColorSpec::Unresolved,
    }
}

fn color_spec_component(component: &[ComponentValue], current: Rgba) -> ColorSpec {
    match parse_color_from_values(component) {
        Ok(parsed) => color_spec(parsed, current),
        Err(_) => ColorSpec::Unresolved,
    }
}

fn color_spec_keyword(keyword: &str) -> ColorSpec {
    if keyword.eq_ignore_ascii_case("currentcolor") {
        return ColorSpec::CurrentColor;
    }
    match parse_color_from_values(&[tagged_ident(keyword)]) {
        Ok(parsed) => color_spec(parsed, Rgba::BLACK),
        Err(_) => ColorSpec::Unresolved,
    }
}

fn color_spec(parsed: CssColor, current: Rgba) -> ColorSpec {
    match parsed {
        CssColor::CurrentColor => ColorSpec::CurrentColor,
        other => ColorSpec::Color(other.resolve(current, false)),
    }
}

/// Resolves the four `border-radius` corners, normalized against the border box.
fn resolve_corners(
    computed: &ComputedStyle,
    rect: BoxRect,
    diagnostics: &mut BuildDiagnostics,
) -> Corners {
    let shorthand = if let Some(value) = computed.get("border-radius") {
        if let Ok(corners) = radius_shorthand(value) {
            Some(corners)
        } else {
            diagnostics.unresolved_border_radii += 1;
            None
        }
    } else {
        None
    };
    let mut corners = Corners::default();
    for (index, name) in CORNER_NAMES.iter().enumerate() {
        let spec = if let Some(value) = computed.get(name) {
            if let Ok(spec) = radius_value(value) {
                Some(spec)
            } else {
                diagnostics.unresolved_border_radii += 1;
                None
            }
        } else {
            shorthand.as_ref().map(|values| values[index].clone())
        };
        let Some((horizontal, vertical)) = spec else {
            continue;
        };
        let resolved = (
            radius_px(&horizontal, rect.width()),
            radius_px(&vertical, rect.height()),
        );
        let radius = if let (Some(x), Some(y)) = resolved {
            Radius {
                x: x.max(0.0),
                y: y.max(0.0),
            }
        } else {
            diagnostics.unresolved_border_radii += 1;
            Radius::default()
        };
        match index {
            0 => corners.top_left = radius,
            1 => corners.top_right = radius,
            2 => corners.bottom_right = radius,
            _ => corners.bottom_left = radius,
        }
    }
    corners.normalize(rect.width(), rect.height())
}

/// Resolves one `border-*-radius` longhand value.
fn radius_value(value: &PropertyValue) -> Result<RadiusSpec, ()> {
    match value {
        PropertyValue::LengthPercentage(length) => Ok((length.clone(), length.clone())),
        PropertyValue::Percentage(percent) => Ok((
            LengthPercentage::Percentage(*percent),
            LengthPercentage::Percentage(*percent),
        )),
        PropertyValue::Number(number) if number.abs() <= EPS => Ok((
            LengthPercentage::Length(0.0, LengthUnit::Px),
            LengthPercentage::Length(0.0, LengthUnit::Px),
        )),
        PropertyValue::Tokens(values) => {
            let groups = value_groups(values);
            match groups.as_slice() {
                [only] => {
                    let length = LengthPercentage::parse(only).map_err(|_| ())?;
                    Ok((length.clone(), length))
                }
                [horizontal, vertical] => Ok((
                    LengthPercentage::parse(horizontal).map_err(|_| ())?,
                    LengthPercentage::parse(vertical).map_err(|_| ())?,
                )),
                _ => Err(()),
            }
        }
        _ => Err(()),
    }
}

/// Resolves one radius axis to CSS pixels.
///
/// Horizontal percentages resolve against the border-box width and vertical ones
/// against the border-box height (CSS Backgrounds 3 §5.1).
fn radius_px(length: &LengthPercentage, basis: f64) -> Option<f64> {
    match length {
        LengthPercentage::Length(value, unit) => unit.to_px_absolute(*value),
        LengthPercentage::Percentage(percent) => Some(basis * percent / 100.0),
        LengthPercentage::Calc(_) => None,
    }
}

/// Parses the `border-radius` shorthand into four corner pairs.
///
/// One to four values expand clockwise from the top-left corner; an optional
/// slash separates the horizontal radii from the vertical ones.
fn radius_shorthand(value: &PropertyValue) -> Result<[RadiusSpec; 4], ()> {
    let tokens = match value {
        PropertyValue::Tokens(tokens) => tokens,
        PropertyValue::Keyword(_) | PropertyValue::Color(_) => return Err(()),
        _ => {
            let pair = radius_value(value)?;
            return Ok(std::array::from_fn(|_| pair.clone()));
        }
    };
    let trimmed = trim_whitespace_slice(tokens);
    let mut slash = None;
    for (index, component) in trimmed.iter().enumerate() {
        if matches!(component, ComponentValue::PreservedToken(Token::Delim('/'))) {
            if slash.is_some() {
                return Err(());
            }
            slash = Some(index);
        }
    }
    let (horizontal, vertical) = if let Some(index) = slash {
        (
            value_groups(&trimmed[..index]),
            value_groups(&trimmed[index + 1..]),
        )
    } else {
        let groups = value_groups(trimmed);
        (groups.clone(), groups)
    };
    let horizontal_map = expand_four(horizontal.len()).ok_or(())?;
    let vertical_map = expand_four(vertical.len()).ok_or(())?;
    let mut corners: [RadiusSpec; 4] = std::array::from_fn(|_| {
        (
            LengthPercentage::Length(0.0, LengthUnit::Px),
            LengthPercentage::Length(0.0, LengthUnit::Px),
        )
    });
    for index in 0..4 {
        let horizontal =
            LengthPercentage::parse(horizontal[horizontal_map[index]]).map_err(|_| ())?;
        let vertical = LengthPercentage::parse(vertical[vertical_map[index]]).map_err(|_| ())?;
        corners[index] = (horizontal, vertical);
    }
    Ok(corners)
}

/// Emits the background item for a box.
///
/// Spec: CSS Backgrounds 3 §3.7 — the initial `background-clip` is `border-box`,
/// so the background covers the border box, clipped by the corner radii. A
/// non-default clip changes the painted area and is counted instead of
/// overpainted.
fn emit_background(
    rect: BoxRect,
    corners: Corners,
    computed: &ComputedStyle,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let color = match background_color(computed) {
        BackgroundColor::Resolved(color) => color,
        BackgroundColor::Transparent => return,
        BackgroundColor::Unresolved => {
            diagnostics.unresolved_backgrounds += 1;
            return;
        }
    };
    if rect.is_empty() {
        diagnostics.empty_backgrounds += 1;
        return;
    }
    let Some(color) = linear_color(color) else {
        diagnostics.unresolved_backgrounds += 1;
        return;
    };
    if corners.is_zero() {
        let Some(raster) = rect.raster() else {
            diagnostics.invalid_rects += 1;
            return;
        };
        items.push(DisplayItem {
            node: slot,
            kind: DisplayItemKind::SolidRect {
                rect: raster,
                color,
            },
            transform: TransformNodeId::ROOT,
            clip: None,
            effect: EffectNodeId::ROOT,
            scroll: ScrollNodeId::ROOT,
        });
    } else {
        let mut builder = Path::builder();
        if rounded_rect_path(&mut builder, rect, corners, true).is_err() {
            diagnostics.invalid_rects += 1;
            return;
        }
        items.push(fill_item(slot, builder.finish(), color));
    }
    diagnostics.background_items += 1;
}

enum BackgroundColor {
    /// Resolved sRGB channels, possibly fully transparent.
    Resolved(Rgba),
    /// `background-color` is absent or explicitly transparent.
    Transparent,
    /// Present but not a resolvable color in this paint phase.
    Unresolved,
}

/// Emits the content image for a replaced box. Resources are keyed by
/// DOM node, while emitted display items retain the fragment slot.
///
/// Spec: CSS Images 3 §5 (replaced content paints over the background but
/// under borders/outlines in paint order; the caller emits backgrounds
/// first). A fragment whose slot names no image paints nothing here.
fn emit_element_image(
    rect: BoxRect,
    fragment: &Fragment,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let Some(store) = images else {
        return;
    };
    let Some(key) = fragment.node.and_then(|node| store.by_slot.get(&node)) else {
        return;
    };
    let Some(image) = store.by_url.get(key) else {
        diagnostics.unresolved_images += 1;
        return;
    };
    if image.width == 0 || image.height == 0 {
        diagnostics.unresolved_images += 1;
        return;
    }
    let Some(area) = rect.raster() else {
        diagnostics.invalid_rects += 1;
        return;
    };
    diagnostics.image_items += 1;
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::Image(crate::display::ImageTile {
            rect: area,
            image: std::sync::Arc::clone(image),
        }),
        transform: crate::properties::TransformNodeId::ROOT,
        clip: None,
        effect: crate::properties::EffectNodeId::ROOT,
        scroll: crate::properties::ScrollNodeId::ROOT,
    });
}

/// Spec: SVG 2 §13.4 and CSS Masking 1 §5.1. Emit one nonzero path for
/// each shape's clipped area. Paint order and opacity remain those of the
/// viewport's existing display-list context.
fn emit_svg(
    viewport: BoxRect,
    draws: &[ae_layout::SvgDraw],
    slot: NodeSlot,
    text: &mut super::text::TextDiagnostics,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) -> Option<ItemClip> {
    let Some(bounds) = viewport.raster() else {
        diagnostics.invalid_rects += 1;
        return None;
    };
    let start = items.len();
    let mut overflows = false;
    for draw in draws {
        let fill = match draw {
            ae_layout::SvgDraw::Fill(fill) => fill,
            ae_layout::SvgDraw::Text(run) => {
                // Glyph ink can extend outside its typographic bounds.
                overflows = true;
                let fragment = run.placed(viewport.x0, viewport.y0);
                super::text::emit_text(
                    &fragment,
                    slot,
                    Some(&run.style),
                    false,
                    false,
                    text,
                    items,
                );
                continue;
            }
        };
        let (ae_layout::SvgPaint::Solid(rgba), None) = (&fill.paint, &fill.lighting) else {
            if let Some(item) = svg::surface(viewport, fill, slot, diagnostics) {
                diagnostics.image_items += 1;
                items.push(item);
            } else {
                diagnostics.unsupported_svg_surfaces += 1;
            }
            continue;
        };
        let Some(color) = linear_color(*rgba) else {
            diagnostics.unresolved_images += 1;
            continue;
        };
        let mut path = Path::builder();
        let mut has_regions = false;
        for region in &fill.regions {
            let mut geometry = region.rect;
            geometry.x += viewport.x0;
            geometry.y += viewport.y0;
            let Some(rect) = BoxRect::from_physical(geometry) else {
                diagnostics.invalid_rects += 1;
                continue;
            };
            overflows |= rect.x0 < viewport.x0
                || rect.y0 < viewport.y0
                || rect.x1 > viewport.x1
                || rect.y1 > viewport.y1;
            let corners = Corners::all(Radius {
                x: region.rx,
                y: region.ry,
            });
            let result = if corners.is_zero() {
                rect_path(&mut path, rect, true)
            } else {
                rounded_rect_path(&mut path, rect, corners, true)
            };
            if result.is_err() {
                diagnostics.invalid_rects += 1;
                continue;
            }
            has_regions = true;
        }
        if has_regions {
            items.push(fill_item(slot, path.finish(), color));
            diagnostics.image_items += 1;
        }
    }
    (overflows && start < items.len()).then_some(ItemClip {
        bounds,
        items: start..items.len(),
    })
}

/// Emits an HTML `canvas` bitmap over its border box.
///
/// Spec: WHATWG HTML, the `canvas` element, and CSS Images 3 §5. The bitmap
/// scales to the CSS border box. A canvas with no bitmap paints nothing here,
/// which is the transparent-black initial contents. The caller assigns the
/// box's effect node afterwards, so element opacity composites the bitmap.
fn emit_canvas_bitmap(
    fragment: &Fragment,
    rect: BoxRect,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let Some(store) = images else {
        return;
    };
    let Some(node) = fragment.node else {
        return;
    };
    let Some(image) = store.canvas.get(&node) else {
        return;
    };
    if image.width == 0 || image.height == 0 || rect.is_empty() {
        return;
    }
    let Some(area) = rect.raster() else {
        diagnostics.invalid_rects += 1;
        return;
    };
    diagnostics.image_items += 1;
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::Image(crate::display::ImageTile {
            rect: area,
            image: std::sync::Arc::clone(image),
        }),
        transform: crate::properties::TransformNodeId::ROOT,
        clip: None,
        effect: crate::properties::EffectNodeId::ROOT,
        scroll: crate::properties::ScrollNodeId::ROOT,
    });
}

/// Emits a nested browsing context (`iframe` / `object`) viewport over the host content box.
///
/// Spec: WHATWG HTML §4.8.5, §4.8.7, §15.4.2 and CSS 2.2 §10.3.2.
fn emit_frame_bitmap(
    fragment: &Fragment,
    rect: BoxRect,
    computed: &ComputedStyle,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let Some(store) = images else {
        return;
    };
    let Some(node) = fragment.node else {
        return;
    };
    let Some(image) = store.frames.get(&node) else {
        return;
    };
    let pad = |prop: &str| match computed.get(prop) {
        Some(PropertyValue::LengthPercentage(LengthPercentage::Length(val, unit))) => {
            unit.to_px_absolute(*val).unwrap_or(0.0).max(0.0)
        }
        _ => 0.0,
    };
    let content = BoxRect {
        x0: rect.x0 + fragment.border.left + pad("padding-left"),
        y0: rect.y0 + fragment.border.top + pad("padding-top"),
        x1: rect.x1 - fragment.border.right - pad("padding-right"),
        y1: rect.y1 - fragment.border.bottom - pad("padding-bottom"),
    };
    if image.width == 0 || image.height == 0 || content.is_empty() {
        return;
    }
    let Some(area) = content.raster() else {
        diagnostics.invalid_rects += 1;
        return;
    };
    diagnostics.image_items += 1;
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::Image(crate::display::ImageTile {
            rect: area,
            image: std::sync::Arc::clone(image),
        }),
        transform: crate::properties::TransformNodeId::ROOT,
        clip: None,
        effect: crate::properties::EffectNodeId::ROOT,
        scroll: crate::properties::ScrollNodeId::ROOT,
    });
}

/// Emits `background-image` tiles under the box's other decoration.
///
/// Spec: CSS Backgrounds 3 §3.2 (the image paints over the background color)
/// and CSS Images 3 §5.2 (default `repeat` tiling from the padding-box
/// origin at the intrinsic size). Only `repeat` tiling at the intrinsic size
/// is implemented; `background-size`, `background-position`, and
/// `no-repeat`/`round`/`space` report `unresolved_images` instead of
/// painting a wrong tile. A missing image never blocks the color.
///
/// When no `url()` wins in either property, a two-stop `linear-gradient()`
/// is emitted over the padding box instead (see [`gradient`]); every other
/// image form reports `unresolved_images`. The URL path below is unchanged.
#[allow(clippy::too_many_arguments)]
fn emit_background_image(
    rect: BoxRect,
    origin: (f64, f64),
    corners: Corners,
    padding_box: BoxRect,
    computed: &ComputedStyle,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let Some(url) = background_image_url(computed) else {
        emit_gradient_background(corners, padding_box, computed, slot, diagnostics, items);
        return;
    };
    let Some(store) = images else {
        return;
    };
    if has_non_repeat_background(computed) {
        diagnostics.unresolved_images += 1;
        return;
    }
    let Some(resolve) = store.resolve_url.as_ref() else {
        diagnostics.unresolved_images += 1;
        return;
    };
    let Some(key) = resolve(&url) else {
        diagnostics.unresolved_images += 1;
        return;
    };
    let Some(image) = store.by_url.get(&key) else {
        diagnostics.unresolved_images += 1;
        return;
    };
    if image.width == 0 || image.height == 0 {
        diagnostics.unresolved_images += 1;
        return;
    }
    let Some(area) = rect.raster() else {
        diagnostics.invalid_rects += 1;
        return;
    };
    // Spec: CSS Backgrounds 3 §§2.4, 2.11. Keep the grid origin
    // independent of the painting area. Rasterization samples each
    // destination pixel once, including partial tiles on every edge.
    if area.x1 <= area.x0 || area.y1 <= area.y0 {
        return;
    }
    let tile = Rect {
        x0: origin.0 as f32,
        y0: origin.1 as f32,
        x1: (origin.0 + f64::from(image.width)) as f32,
        y1: (origin.1 + f64::from(image.height)) as f32,
    };
    if !tile.x0.is_finite() || !tile.y0.is_finite() || tile.x1 <= tile.x0 || tile.y1 <= tile.y0 {
        diagnostics.invalid_rects += 1;
        return;
    }
    diagnostics.image_items += 1;
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::RepeatedImage {
            rect: area,
            tile: crate::display::ImageTile {
                rect: tile,
                image: std::sync::Arc::clone(image),
            },
        },
        transform: TransformNodeId::ROOT,
        clip: None,
        effect: EffectNodeId::ROOT,
        scroll: ScrollNodeId::ROOT,
    });
}

/// Emits a two-stop `linear-gradient()` background over the padding box, or
/// counts it unresolved. Gradients need no image store, so this runs whether
/// or not decoded images were supplied.
///
/// Spec: CSS Backgrounds 3 §3.2 (the image paints over the background color,
/// which `emit_background` already emitted), §3.9 (a gradient has no
/// intrinsic size and fills the padding-box positioning area), and CSS
/// Images 3 §3.1.1 (gradient line geometry, owned by [`gradient`]). A
/// rounded box, a non-default clip or origin, or a non-default
/// repeat/size/position asks for geometry this slice does not compute, so
/// it is counted in `unresolved_images` instead of being approximated.
fn emit_gradient_background(
    corners: Corners,
    padding_box: BoxRect,
    computed: &ComputedStyle,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    if padding_box.is_empty() {
        return;
    }
    match gradient::resolve_background_gradient(computed, padding_box) {
        gradient::BackgroundGradient::None => {}
        gradient::BackgroundGradient::Unsupported => {
            diagnostics.unresolved_images += 1;
        }
        gradient::BackgroundGradient::Gradient(linear) => {
            if !corners.is_zero()
                || !clips_to_border_box(computed)
                || !gradient_origin_is_padding_box(computed)
                || has_non_repeat_background(computed)
            {
                diagnostics.unresolved_images += 1;
                return;
            }
            let Some(area) = padding_box.raster() else {
                diagnostics.invalid_rects += 1;
                return;
            };
            diagnostics.image_items += 1;
            items.push(DisplayItem {
                node: slot,
                kind: DisplayItemKind::LinearGradientRect {
                    rect: area,
                    gradient: linear,
                },
                transform: TransformNodeId::ROOT,
                clip: None,
                effect: EffectNodeId::ROOT,
                scroll: ScrollNodeId::ROOT,
            });
        }
    }
}

/// Whether `background-origin` leaves the positioning area at its initial
/// value, the padding box (CSS Backgrounds 3 §3.7). Any other origin sizes
/// the gradient against a different box, which this slice does not do.
fn gradient_origin_is_padding_box(computed: &ComputedStyle) -> bool {
    match computed.get("background-origin") {
        None => true,
        Some(PropertyValue::Keyword(keyword)) => keyword.eq_ignore_ascii_case("padding-box"),
        Some(_) => false,
    }
}

/// First `url()` reference in `background-image`, else in `background`.
fn background_image_url(computed: &ComputedStyle) -> Option<String> {
    for property in ["background-image", "background"] {
        let Some(value) = computed.get(property) else {
            continue;
        };
        if let PropertyValue::Tokens(tokens) = value
            && let Some(url) = first_url(tokens)
        {
            return Some(url);
        }
    }
    None
}

/// First URL in a token stream (`url(...)` or `url("...")`).
fn first_url(tokens: &[ComponentValue]) -> Option<String> {
    for token in tokens {
        match token {
            ComponentValue::PreservedToken(Token::Url(url)) => return Some(url.clone()),
            ComponentValue::Function { name, value } if name.eq_ignore_ascii_case("url") => {
                // The quoted `url("...")` form carries the reference as a
                // string argument instead of a URL token.
                if let [ComponentValue::PreservedToken(Token::String(text))] = value.as_slice() {
                    return Some(text.clone());
                }
                if let Some(url) = first_url(value) {
                    return Some(url);
                }
            }
            ComponentValue::Function { value, .. } | ComponentValue::SimpleBlock { value, .. } => {
                if let Some(url) = first_url(value) {
                    return Some(url);
                }
            }
            ComponentValue::PreservedToken(_) => {}
        }
    }
    None
}

/// Whether `background-repeat`/`background-size`/`background-position` ask for
/// anything but default `repeat` tiling (unimplemented tilings stay unpainted).
fn has_non_repeat_background(computed: &ComputedStyle) -> bool {
    for property in [
        "background-repeat",
        "background-size",
        "background-position",
    ] {
        match computed.get(property) {
            None => {}
            Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("repeat") => {}
            Some(_) => return true,
        }
    }
    false
}
fn clips_to_border_box(computed: &ComputedStyle) -> bool {
    match computed.get("background-clip") {
        None => true,
        Some(PropertyValue::Keyword(keyword)) => keyword.eq_ignore_ascii_case("border-box"),
        Some(_) => false,
    }
}

/// Resolves the computed `background-color`.
///
/// Spec: CSS Backgrounds 3 §3.2 — the initial value is `transparent`, and
/// `currentcolor` resolves against the element's computed `color`.
fn background_color(computed: &ComputedStyle) -> BackgroundColor {
    match computed.get("background-color") {
        None => BackgroundColor::Transparent,
        Some(PropertyValue::Color(rgba)) if rgba.a <= 0.0 => BackgroundColor::Transparent,
        Some(PropertyValue::Color(rgba)) => BackgroundColor::Resolved(*rgba),
        // Used-value model: live `currentcolor` dynamics resolve against the
        // element's own computed `color` at paint time, so `inherit` and
        // property inheritance re-resolve against the inheriting element.
        Some(PropertyValue::DynamicColor(dynamic)) => {
            let resolved = dynamic.resolve(computed.current_color(), false);
            if resolved.a <= 0.0 {
                BackgroundColor::Transparent
            } else {
                BackgroundColor::Resolved(resolved)
            }
        }
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("currentcolor") => {
            BackgroundColor::Resolved(computed.current_color())
        }
        Some(_) => BackgroundColor::Unresolved,
    }
}

/// Converts straight-alpha sRGB channels to a linear-light color.
fn linear_color(rgba: Rgba) -> Option<LinearColor> {
    Color::srgb(rgba.r, rgba.g, rgba.b, rgba.a)
        .ok()
        .map(Color::to_linear_srgb)
}

/// Paints one solid column rule from `column-rule-color`.
///
/// The initial color is `currentcolor`. A fully transparent color paints
/// nothing and is not an error. Anything else that is not a color is counted.
pub(super) fn emit_column_rule(
    fragment: &Fragment,
    slot: NodeSlot,
    computed: &ComputedStyle,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let Some(rect) = BoxRect::from_physical(fragment.rect) else {
        diagnostics.invalid_rects += 1;
        return;
    };
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let Some(rgba) = column_rule_color(computed) else {
        diagnostics.unresolved_column_rules += 1;
        return;
    };
    if rgba.a <= 0.0 {
        return;
    }
    let Some(color) = linear_color(rgba) else {
        diagnostics.unresolved_column_rules += 1;
        return;
    };
    let Some(raster) = rect.raster() else {
        diagnostics.invalid_rects += 1;
        return;
    };
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::SolidRect {
            rect: raster,
            color,
        },
        transform: TransformNodeId::ROOT,
        clip: None,
        effect: EffectNodeId::ROOT,
        scroll: ScrollNodeId::ROOT,
    });
    diagnostics.column_rule_items += 1;
}

fn column_rule_color(computed: &ComputedStyle) -> Option<Rgba> {
    match computed.get("column-rule-color") {
        None => Some(computed.current_color()),
        Some(PropertyValue::Color(rgba)) => Some(*rgba),
        Some(PropertyValue::DynamicColor(dynamic)) => {
            Some(dynamic.resolve(computed.current_color(), false))
        }
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("currentcolor") => {
            Some(computed.current_color())
        }
        Some(_) => None,
    }
}

fn fill_item(slot: NodeSlot, path: Path, color: LinearColor) -> DisplayItem {
    DisplayItem {
        node: slot,
        kind: DisplayItemKind::FillPath {
            path,
            fill_rule: FillRule::NonZero,
            color,
        },
        transform: TransformNodeId::ROOT,
        clip: None,
        effect: EffectNodeId::ROOT,
        scroll: ScrollNodeId::ROOT,
    }
}

/// Emits border items for a box, or counts why it cannot.
fn emit_borders(
    kind: &FragmentKind,
    rect: BoxRect,
    corners: Corners,
    computed: &ComputedStyle,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let sides = resolve_sides(computed, diagnostics);
    let painted = [sides.top, sides.right, sides.bottom, sides.left]
        .iter()
        .flatten()
        .count();
    if painted == 0 {
        return;
    }
    if is_collapsing_table(kind, computed) {
        diagnostics.collapsed_table_borders += 1;
        return;
    }
    let Some(uniform) = uniform_side(sides) else {
        emit_split_borders(rect, sides, corners, slot, diagnostics, items);
        return;
    };
    match uniform.style {
        BorderStyle::Solid => {
            push_ring(
                rect,
                corners,
                uniform.width,
                uniform.color,
                slot,
                diagnostics,
                items,
            );
        }
        BorderStyle::Double => {
            emit_double_ring(rect, corners, uniform, slot, diagnostics, items);
        }
        BorderStyle::Dashed | BorderStyle::Dotted => {
            if !corners.is_zero() {
                // Dashes that follow a corner arc need perimeter dash placement.
                diagnostics.unsupported_border_styles += 1;
                return;
            }
            for band in dash_bands(rect, Edges::all(uniform.width), uniform.style) {
                push_solid_band(band, uniform.color, Count::Border, slot, diagnostics, items);
            }
        }
    }
}

/// Whether this box is inside a collapsing table model.
///
/// Spec: CSS 2.2 §17.6.2.1 — the border at a grid line is chosen by conflict
/// resolution across the whole table, so a cell's own computed style is not the
/// painted border. Layout resolves that but keeps the result private.
fn is_collapsing_table(kind: &FragmentKind, computed: &ComputedStyle) -> bool {
    let table_box = matches!(
        kind,
        FragmentKind::Table | FragmentKind::TableRow | FragmentKind::TableCell
    );
    table_box
        && matches!(
            computed.get("border-collapse"),
            Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("collapse")
        )
}

/// Returns the common side when all four sides share one paintable decoration.
fn uniform_side(sides: Edges<Option<BorderSide>>) -> Option<BorderSide> {
    let top = sides.top?;
    if sides.right == sides.top && sides.bottom == sides.top && sides.left == sides.top {
        Some(top)
    } else {
        None
    }
}

/// Emits one mitered trapezoid per side for boxes whose sides differ.
///
/// Spec: CSS 2.2 §8.5.3 — adjacent borders meet along the corner diagonal, which
/// is exactly the shared edge of two neighbouring trapezoids.
fn emit_split_borders(
    rect: BoxRect,
    sides: Edges<Option<BorderSide>>,
    corners: Corners,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    if !corners.is_zero() {
        diagnostics.unsupported_radius_borders += 1;
        return;
    }
    let inner = rect.inset(Edges {
        top: sides.top.map_or(0.0, |side| side.width),
        right: sides.right.map_or(0.0, |side| side.width),
        bottom: sides.bottom.map_or(0.0, |side| side.width),
        left: sides.left.map_or(0.0, |side| side.width),
    });
    // CSS Backgrounds 3 §4.4. With a single solid color there is no
    // color transition at the corner. Even for asymmetric widths the
    // entire ring must cover the backdrop once, without antialiasing
    // both halves of a diagonal independently.
    if let Some(top) = sides.top
        && [sides.top, sides.right, sides.bottom, sides.left]
            .iter()
            .all(|side| {
                side.is_some_and(|border| {
                    border.style == BorderStyle::Solid && border.color == top.color
                })
            })
    {
        push_ring_item(
            Ring {
                outer: rect,
                outer_corners: corners,
                inner,
                inner_corners: corners,
            },
            top.color,
            Count::Border,
            slot,
            diagnostics,
            items,
        );
        return;
    }
    for (side, border) in [
        (Side::Top, sides.top),
        (Side::Right, sides.right),
        (Side::Bottom, sides.bottom),
        (Side::Left, sides.left),
    ] {
        let Some(border) = border else {
            continue;
        };
        if border.style != BorderStyle::Solid {
            // A split ring needs the uniform ring path to repeat a dash or double
            // band around all four corners.
            diagnostics.unsupported_border_styles += 1;
            continue;
        }
        let Some(color) = linear_color(border.color) else {
            diagnostics.unresolved_borders += 1;
            continue;
        };
        let mut builder = Path::builder();
        if closed_polygon(&mut builder, &side_quad(rect, inner, side)).is_err() {
            diagnostics.invalid_rects += 1;
            continue;
        }
        items.push(fill_item(slot, builder.finish(), color));
        diagnostics.border_items += 1;
    }
}

/// Emits the two bands of a `double` border.
fn emit_double_ring(
    rect: BoxRect,
    corners: Corners,
    side: BorderSide,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let width = side.width;
    if width < 3.0 {
        // Below 3 px the two bands cannot be resolved; the documented rule is a
        // solid border.
        push_ring(rect, corners, width, side.color, slot, diagnostics, items);
        return;
    }
    let third = width / 3.0;
    push_ring(rect, corners, third, side.color, slot, diagnostics, items);
    push_ring_item(
        Ring {
            outer: rect.inset(Edges::all(2.0 * third)),
            outer_corners: corners.shrink(2.0 * third),
            inner: rect.inset(Edges::all(width)),
            inner_corners: corners.shrink(width),
        },
        side.color,
        Count::Border,
        slot,
        diagnostics,
        items,
    );
}

/// Emits one ring between `rect` and `rect` inset by `width`.
fn push_ring(
    rect: BoxRect,
    corners: Corners,
    width: f64,
    color: Rgba,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    push_ring_item(
        Ring {
            outer: rect,
            outer_corners: corners,
            inner: rect.inset(Edges::all(width)),
            inner_corners: corners.shrink(width),
        },
        color,
        Count::Border,
        slot,
        diagnostics,
        items,
    );
}

/// An outer and inner rectangle that bound one painted ring.
#[derive(Debug, Clone, Copy)]
struct Ring {
    outer: BoxRect,
    outer_corners: Corners,
    inner: BoxRect,
    inner_corners: Corners,
}

/// Which diagnostics counter an emitted item belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Count {
    Border,
    Outline,
}

/// Emits one ring item built from an outer and an inner rounded rectangle.
fn push_ring_item(
    ring: Ring,
    color: Rgba,
    count: Count,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let Some(color) = linear_color(color) else {
        match count {
            Count::Border => diagnostics.unresolved_borders += 1,
            Count::Outline => diagnostics.unresolved_outlines += 1,
        }
        return;
    };
    let inner_corners = ring
        .inner_corners
        .normalize(ring.inner.width(), ring.inner.height());
    let mut builder = Path::builder();
    let outer_built = if ring.outer_corners.is_zero() {
        rect_path(&mut builder, ring.outer, true)
    } else {
        rounded_rect_path(&mut builder, ring.outer, ring.outer_corners, true)
    };
    if outer_built.is_err() {
        diagnostics.invalid_rects += 1;
        return;
    }
    if !ring.inner.is_empty() {
        let inner_built = if inner_corners.is_zero() {
            rect_path(&mut builder, ring.inner, false)
        } else {
            rounded_rect_path(&mut builder, ring.inner, inner_corners, false)
        };
        if inner_built.is_err() {
            diagnostics.invalid_rects += 1;
            return;
        }
    }
    items.push(fill_item(slot, builder.finish(), color));
    match count {
        Count::Border => diagnostics.border_items += 1,
        Count::Outline => diagnostics.outline_items += 1,
    }
}

/// Emits one solid dash band.
fn push_solid_band(
    band: BoxRect,
    color: Rgba,
    count: Count,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let Some(color) = linear_color(color) else {
        match count {
            Count::Border => diagnostics.unresolved_borders += 1,
            Count::Outline => diagnostics.unresolved_outlines += 1,
        }
        return;
    };
    let Some(raster) = band.raster() else {
        diagnostics.invalid_rects += 1;
        return;
    };
    if raster.is_empty() {
        return;
    }
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::SolidRect {
            rect: raster,
            color,
        },
        transform: TransformNodeId::ROOT,
        clip: None,
        effect: EffectNodeId::ROOT,
        scroll: ScrollNodeId::ROOT,
    });
    match count {
        Count::Border => diagnostics.border_items += 1,
        Count::Outline => diagnostics.outline_items += 1,
    }
}

/// The four sides in CSS painting order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

/// Builds the mitered trapezoid of one side.
fn side_quad(outer: BoxRect, inner: BoxRect, side: Side) -> [Pt; 4] {
    let (x0, y0, x1, y1) = (outer.x0, outer.y0, outer.x1, outer.y1);
    let (ix0, iy0, ix1, iy1) = (inner.x0, inner.y0, inner.x1, inner.y1);
    match side {
        Side::Top => [
            Pt::new(x0, y0),
            Pt::new(x1, y0),
            Pt::new(ix1, iy0),
            Pt::new(ix0, iy0),
        ],
        Side::Right => [
            Pt::new(x1, y0),
            Pt::new(x1, y1),
            Pt::new(ix1, iy1),
            Pt::new(ix1, iy0),
        ],
        Side::Bottom => [
            Pt::new(x1, y1),
            Pt::new(x0, y1),
            Pt::new(ix0, iy1),
            Pt::new(ix1, iy1),
        ],
        Side::Left => [
            Pt::new(x0, y1),
            Pt::new(x0, y0),
            Pt::new(ix0, iy0),
            Pt::new(ix0, iy1),
        ],
    }
}

/// Splits the ring around `rect` into dash rectangles for `dotted`/`dashed`.
///
/// The ring is tiled without overlap: the top and bottom bands own the corner
/// squares, and the side bands run between them. Dotted and dashed borders are
/// always painted with one color, so corner ownership is not visible.
fn dash_bands(rect: BoxRect, edges: Edges<f64>, style: BorderStyle) -> Vec<BoxRect> {
    let dotted = style == BorderStyle::Dotted;
    let top = edges.top.max(0.0);
    let right = edges.right.max(0.0);
    let bottom = edges.bottom.max(0.0);
    let left = edges.left.max(0.0);
    let side_start = rect.y0 + top;
    let side_height = rect.y1 - bottom - side_start;
    let mut bands = Vec::new();
    for (start, length) in dash_spans(rect.width(), top, dotted) {
        bands.push(BoxRect {
            x0: rect.x0 + start,
            y0: rect.y0,
            x1: rect.x0 + start + length,
            y1: rect.y0 + top,
        });
    }
    for (start, length) in dash_spans(side_height, right, dotted) {
        bands.push(BoxRect {
            x0: rect.x1 - right,
            y0: side_start + start,
            x1: rect.x1,
            y1: side_start + start + length,
        });
    }
    for (start, length) in dash_spans(rect.width(), bottom, dotted) {
        bands.push(BoxRect {
            x0: rect.x0 + start,
            y0: rect.y1 - bottom,
            x1: rect.x0 + start + length,
            y1: rect.y1,
        });
    }
    for (start, length) in dash_spans(side_height, left, dotted) {
        bands.push(BoxRect {
            x0: rect.x0,
            y0: side_start + start,
            x1: rect.x0 + left,
            y1: side_start + start + length,
        });
    }
    bands
}

/// Fits a whole number of dashes into `extent`, starting and ending with a dash.
///
/// `dotted` uses a 1:1 dash-to-gap ratio near a 2x width pitch; `dashed` uses
/// 3:1 near a 4x width pitch.
fn dash_spans(extent: f64, unit: f64, dotted: bool) -> Vec<(f64, f64)> {
    if extent <= EPS || unit <= EPS {
        return Vec::new();
    }
    let pitch = if dotted { 2.0 * unit } else { 4.0 * unit };
    let count = (extent / pitch).round().clamp(1.0, MAX_DASHES);
    let step = extent / count;
    let length = if dotted { step * 0.5 } else { step * 0.75 };
    (0..count as usize)
        .map(|index| (index as f64 * step, length))
        .collect()
}

/// Emits the outline item for a box.
///
/// Spec: CSS UI 4 §2 — an outline is painted outside the border box, offset by
/// `outline-offset`, and does not affect layout. The rule details are in the
/// module documentation.
fn emit_outline(
    rect: BoxRect,
    corners: Corners,
    computed: &ComputedStyle,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let current = computed.current_color();
    let shorthand = computed.get("outline").and_then(|value| {
        if let Ok(shorthand) = border_shorthand(value, current) {
            Some(shorthand)
        } else {
            diagnostics.unresolved_outlines += 1;
            None
        }
    });
    let style_spec = computed
        .get("outline-style")
        .map(style_spec_from_property)
        .or_else(|| shorthand.map(|value| value.style))
        .unwrap_or(StyleSpec::None);
    let width_spec = computed
        .get("outline-width")
        .map(width_spec_from_property)
        .or_else(|| shorthand.map(|value| value.width))
        .unwrap_or(WidthSpec::Initial);
    let color_spec = computed
        .get("outline-color")
        .map(|value| color_spec_from_property(value, current))
        .or_else(|| shorthand.map(|value| value.color))
        .unwrap_or(ColorSpec::CurrentColor);

    let style = match style_spec {
        StyleSpec::None => return,
        StyleSpec::Style(style) => style,
        StyleSpec::Unsupported => {
            diagnostics.unsupported_border_styles += 1;
            return;
        }
    };
    let width = match width_spec {
        WidthSpec::Px(width) => width.max(0.0),
        WidthSpec::Initial => 3.0,
        WidthSpec::Unresolved => {
            diagnostics.unresolved_outlines += 1;
            return;
        }
    };
    if width <= EPS {
        return;
    }
    let Some(offset) = outline_offset(computed) else {
        diagnostics.unresolved_outlines += 1;
        return;
    };
    let color = match color_spec {
        ColorSpec::Color(color) => color,
        ColorSpec::CurrentColor => current,
        ColorSpec::Unresolved => {
            diagnostics.unresolved_outlines += 1;
            return;
        }
    };
    if color.a <= 0.0 {
        return;
    }
    let inner = rect.expand(offset);
    let outer = inner.expand(width);
    // An outline only follows a border radius when the box has one: a square
    // border box keeps square outline corners (CSS UI 4 §2 leaves the outline
    // shape to the UA, and a radius would be a visible deviation here).
    let (inner_corners, outer_corners) = if corners.is_zero() {
        (Corners::default(), Corners::default())
    } else {
        let inner_corners = corners
            .grow(offset)
            .normalize(inner.width(), inner.height());
        let outer_corners = inner_corners
            .grow(width)
            .normalize(outer.width(), outer.height());
        (inner_corners, outer_corners)
    };
    let ring = Ring {
        outer,
        outer_corners,
        inner,
        inner_corners,
    };
    match style {
        BorderStyle::Solid => {
            push_ring_item(ring, color, Count::Outline, slot, diagnostics, items);
        }
        BorderStyle::Double => {
            if width < 3.0 {
                push_ring_item(ring, color, Count::Outline, slot, diagnostics, items);
            } else {
                // Two thirds of the width, separated by the middle third.
                let first_outer = inner.expand(width / 3.0);
                let first_outer_corners = inner_corners
                    .grow(width / 3.0)
                    .normalize(first_outer.width(), first_outer.height());
                push_ring_item(
                    Ring {
                        outer: first_outer,
                        outer_corners: first_outer_corners,
                        inner,
                        inner_corners,
                    },
                    color,
                    Count::Outline,
                    slot,
                    diagnostics,
                    items,
                );
                let second_inner = inner.expand(2.0 * width / 3.0);
                let second_inner_corners = inner_corners
                    .grow(2.0 * width / 3.0)
                    .normalize(second_inner.width(), second_inner.height());
                push_ring_item(
                    Ring {
                        outer,
                        outer_corners,
                        inner: second_inner,
                        inner_corners: second_inner_corners,
                    },
                    color,
                    Count::Outline,
                    slot,
                    diagnostics,
                    items,
                );
            }
        }
        BorderStyle::Dashed | BorderStyle::Dotted => {
            if !corners.is_zero() {
                diagnostics.unresolved_outlines += 1;
                return;
            }
            for band in dash_bands(inner, Edges::all(width), style) {
                push_solid_band(band, color, Count::Outline, slot, diagnostics, items);
            }
        }
    }
}

/// Resolves `outline-offset`, which has no shorthand and is a `<length>`.
fn outline_offset(computed: &ComputedStyle) -> Option<f64> {
    match computed.get("outline-offset") {
        None => Some(0.0),
        Some(PropertyValue::LengthPercentage(length)) => match length {
            LengthPercentage::Length(value, unit) => unit.to_px_absolute(*value),
            LengthPercentage::Percentage(_) | LengthPercentage::Calc(_) => None,
        },
        Some(PropertyValue::Number(number)) if number.abs() <= EPS => Some(0.0),
        Some(PropertyValue::Tokens(values)) => match LengthPercentage::parse(values) {
            Ok(LengthPercentage::Length(value, unit)) => unit.to_px_absolute(value),
            _ => None,
        },
        Some(_) => None,
    }
}

/// A point in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Pt {
    x: f64,
    y: f64,
}

impl Pt {
    fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// Appends a subpath start.
fn move_to(builder: &mut PathBuilder, point: Pt) -> Result<(), RasterError> {
    builder.move_to(point.x as f32, point.y as f32)
}

/// Appends a straight segment.
fn line_to(builder: &mut PathBuilder, point: Pt) -> Result<(), RasterError> {
    builder.line_to(point.x as f32, point.y as f32)
}

/// Appends a closed polygon subpath.
fn closed_polygon(builder: &mut PathBuilder, points: &[Pt]) -> Result<(), RasterError> {
    let Some((first, rest)) = points.split_first() else {
        return Ok(());
    };
    move_to(builder, *first)?;
    for point in rest {
        line_to(builder, *point)?;
    }
    builder.close();
    Ok(())
}

/// Appends a rectangle subpath in the requested direction.
fn rect_path(builder: &mut PathBuilder, rect: BoxRect, clockwise: bool) -> Result<(), RasterError> {
    let points = if clockwise {
        [
            Pt::new(rect.x0, rect.y0),
            Pt::new(rect.x1, rect.y0),
            Pt::new(rect.x1, rect.y1),
            Pt::new(rect.x0, rect.y1),
        ]
    } else {
        [
            Pt::new(rect.x0, rect.y0),
            Pt::new(rect.x0, rect.y1),
            Pt::new(rect.x1, rect.y1),
            Pt::new(rect.x1, rect.y0),
        ]
    };
    closed_polygon(builder, &points)
}

/// One quarter-ellipse arc with its clockwise cubic control points.
#[derive(Debug, Clone, Copy)]
struct CornerArc {
    from: Pt,
    control1: Pt,
    control2: Pt,
    to: Pt,
}

impl CornerArc {
    /// Appends the arc, reversed when `clockwise` is false.
    fn append(self, builder: &mut PathBuilder, clockwise: bool) -> Result<(), RasterError> {
        let (control1, control2, end) = if clockwise {
            (self.control1, self.control2, self.to)
        } else {
            (self.control2, self.control1, self.from)
        };
        builder.cubic_to(
            control1.x as f32,
            control1.y as f32,
            control2.x as f32,
            control2.y as f32,
            end.x as f32,
            end.y as f32,
        )
    }
}

/// Appends a rounded rectangle subpath in the requested direction.
fn rounded_rect_path(
    builder: &mut PathBuilder,
    rect: BoxRect,
    corners: Corners,
    clockwise: bool,
) -> Result<(), RasterError> {
    let (x0, y0, x1, y1) = (rect.x0, rect.y0, rect.x1, rect.y1);
    let tl = corners.top_left;
    let tr = corners.top_right;
    let br = corners.bottom_right;
    let bl = corners.bottom_left;

    let top_left = Pt::new(x0 + tl.x, y0);
    let top_right = Pt::new(x1 - tr.x, y0);
    let right_top = Pt::new(x1, y0 + tr.y);
    let right_bottom = Pt::new(x1, y1 - br.y);
    let bottom_right = Pt::new(x1 - br.x, y1);
    let bottom_left = Pt::new(x0 + bl.x, y1);
    let left_bottom = Pt::new(x0, y1 - bl.y);
    let left_top = Pt::new(x0, y0 + tl.y);

    let arc_top_right = CornerArc {
        from: top_right,
        control1: Pt::new(top_right.x + KAPPA * tr.x, y0),
        control2: Pt::new(x1, right_top.y - KAPPA * tr.y),
        to: right_top,
    };
    let arc_bottom_right = CornerArc {
        from: right_bottom,
        control1: Pt::new(x1, right_bottom.y + KAPPA * br.y),
        control2: Pt::new(bottom_right.x + KAPPA * br.x, y1),
        to: bottom_right,
    };
    let arc_bottom_left = CornerArc {
        from: bottom_left,
        control1: Pt::new(bottom_left.x - KAPPA * bl.x, y1),
        control2: Pt::new(x0, left_bottom.y + KAPPA * bl.y),
        to: left_bottom,
    };
    let arc_top_left = CornerArc {
        from: left_top,
        control1: Pt::new(x0, left_top.y - KAPPA * tl.y),
        control2: Pt::new(top_left.x - KAPPA * tl.x, y0),
        to: top_left,
    };

    move_to(builder, top_left)?;
    if clockwise {
        line_to(builder, top_right)?;
        arc_top_right.append(builder, true)?;
        line_to(builder, right_bottom)?;
        arc_bottom_right.append(builder, true)?;
        line_to(builder, bottom_left)?;
        arc_bottom_left.append(builder, true)?;
        line_to(builder, left_top)?;
        arc_top_left.append(builder, true)?;
    } else {
        arc_top_left.append(builder, false)?;
        line_to(builder, left_bottom)?;
        arc_bottom_left.append(builder, false)?;
        line_to(builder, bottom_right)?;
        arc_bottom_right.append(builder, false)?;
        line_to(builder, right_top)?;
        arc_top_right.append(builder, false)?;
        line_to(builder, top_left)?;
    }
    builder.close();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ae_css::parse_component_values_str;
    use ae_style::computed::compute_value;

    fn value(name: &str, text: &str) -> PropertyValue {
        compute_value(name, &parse_component_values_str(text))
    }

    fn px(value: f64) -> LengthPercentage {
        LengthPercentage::Length(value, LengthUnit::Px)
    }

    fn corners_of(text: &str) -> [RadiusSpec; 4] {
        let zero = (px(0.0), px(0.0));
        radius_shorthand(&value("border-radius", text))
            .unwrap_or_else(|()| std::array::from_fn(|_| zero.clone()))
    }

    fn unit_square() -> BoxRect {
        BoxRect {
            x0: 0.0,
            y0: 0.0,
            x1: 10.0,
            y1: 10.0,
        }
    }

    #[test]
    fn radius_shorthand_expands_one_to_four_values() {
        let corners = corners_of("1px 2px 3px 4px");
        assert_eq!(corners[0], (px(1.0), px(1.0)));
        assert_eq!(corners[1], (px(2.0), px(2.0)));
        assert_eq!(corners[2], (px(3.0), px(3.0)));
        assert_eq!(corners[3], (px(4.0), px(4.0)));

        let corners = corners_of("5px 6px");
        assert_eq!(corners[0].0, px(5.0));
        assert_eq!(corners[1].0, px(6.0));
        assert_eq!(corners[2].0, px(5.0));
        assert_eq!(corners[3].0, px(6.0));
    }

    #[test]
    fn radius_shorthand_splits_horizontal_and_vertical_axes() {
        let corners = corners_of("10px 20px / 2px");
        assert_eq!(corners[0], (px(10.0), px(2.0)));
        assert_eq!(corners[1], (px(20.0), px(2.0)));
        assert_eq!(corners[2], (px(10.0), px(2.0)));
        assert_eq!(corners[3], (px(20.0), px(2.0)));

        let corners = corners_of("10px/20px 30px");
        assert_eq!(corners[0], (px(10.0), px(20.0)));
        assert_eq!(corners[1], (px(10.0), px(30.0)));
    }

    #[test]
    fn overlapping_corner_radii_are_scaled_to_the_box() {
        // CSS Backgrounds 3 §5.5: adjacent radii may not overlap the side.
        let wide = Corners {
            top_left: Radius { x: 10.0, y: 10.0 },
            top_right: Radius { x: 10.0, y: 10.0 },
            bottom_right: Radius::default(),
            bottom_left: Radius::default(),
        };
        let normalized = wide.normalize(10.0, 40.0);
        assert_eq!(normalized.top_left.x, 5.0);
        assert_eq!(normalized.top_right.x, 5.0);
        assert_eq!(normalized.top_left.y, 5.0);
    }

    #[test]
    fn absolute_units_resolve_without_a_used_value_context() {
        assert_eq!(width_spec_length(&px(4.0)), WidthSpec::Px(4.0));
        assert_eq!(
            width_spec_length(&LengthPercentage::Length(1.0, LengthUnit::In)),
            WidthSpec::Px(96.0)
        );
        assert_eq!(
            width_spec_length(&LengthPercentage::Length(1.0, LengthUnit::Em)),
            WidthSpec::Unresolved
        );
        assert_eq!(
            width_spec_length(&LengthPercentage::Percentage(10.0)),
            WidthSpec::Unresolved
        );
    }

    #[test]
    fn border_shorthand_reads_width_style_and_color_in_any_order() {
        let parsed = border_shorthand(&value("border", "red solid 2px"), Rgba::BLACK).ok();
        assert_eq!(
            parsed,
            Some(BorderShorthand {
                width: WidthSpec::Px(2.0),
                style: StyleSpec::Style(BorderStyle::Solid),
                color: ColorSpec::Color(Rgba::from_u8(255, 0, 0, 255)),
            })
        );
        assert!(border_shorthand(&value("border", "2px 3px"), Rgba::BLACK).is_err());
        assert!(border_shorthand(&value("border", "nonsense"), Rgba::BLACK).is_err());
        assert!(border_shorthand(&value("border", "solid dashed"), Rgba::BLACK).is_err());
    }

    #[test]
    fn edge_shorthands_expand_clockwise_from_the_top() {
        let widths = edge_widths(&value("border-width", "1px 2px 3px"));
        assert_eq!(
            widths,
            Some([
                WidthSpec::Px(1.0),
                WidthSpec::Px(2.0),
                WidthSpec::Px(3.0),
                WidthSpec::Px(2.0),
            ])
        );

        let styles = edge_styles(&value("border-style", "solid"));
        assert_eq!(styles, Some([StyleSpec::Style(BorderStyle::Solid); 4]));
    }

    #[test]
    fn dash_spans_fit_whole_dashes_and_guard_the_item_count() {
        let spans = dash_spans(40.0, 2.0, false);
        assert_eq!(spans.len(), 5);
        assert_eq!(spans[0], (0.0, 6.0));
        assert_eq!(spans[1], (8.0, 6.0));

        let dotted = dash_spans(40.0, 2.0, true);
        assert_eq!(dotted.len(), 10);
        assert_eq!(dotted[0].1, 2.0);

        let guarded = dash_spans(1.0e9, 0.001, true);
        assert_eq!(
            guarded.len(),
            usize::try_from(MAX_DASHES as u32).unwrap_or(0)
        );
        assert_eq!(dash_spans(0.0, 2.0, false).len(), 0);
    }

    #[test]
    fn elliptical_corner_uses_both_radius_axes() {
        let rect = BoxRect {
            x0: 0.0,
            y0: 0.0,
            x1: 20.0,
            y1: 20.0,
        };
        let corners = Corners {
            top_left: Radius { x: 10.0, y: 5.0 },
            top_right: Radius::default(),
            bottom_right: Radius::default(),
            bottom_left: Radius::default(),
        };
        let mut builder = Path::builder();
        assert!(rounded_rect_path(&mut builder, rect, corners, true).is_ok());
        let path = builder.finish();
        assert_eq!(path.control_bounds(), Rect::new(0.0, 0.0, 20.0, 20.0).ok());
        let flattened = path.flatten(0.125);
        assert!(flattened.is_ok(), "the elliptical path must flatten");
        let segments = flattened.unwrap_or_default();
        // The top-left corner is the quarter ellipse centered at (10, 5) with
        // radii 10 by 5: (1, 1) is outside it and (2, 8) is inside the box.
        assert!(!ae_raster::cpu::sample_is_filled(
            1.0,
            1.0,
            &segments,
            FillRule::NonZero
        ));
        assert!(ae_raster::cpu::sample_is_filled(
            2.0,
            8.0,
            &segments,
            FillRule::NonZero
        ));
    }

    #[test]
    fn rounded_ring_reverses_the_inner_subpath() {
        let outer = unit_square();
        let inner = outer.inset(Edges::all(2.0));
        let corners = Corners::all(Radius { x: 2.0, y: 2.0 });
        let mut builder = Path::builder();
        assert!(rect_path(&mut builder, outer, true).is_ok());
        assert!(rounded_rect_path(&mut builder, inner, corners, false).is_ok());
        let path = builder.finish();
        let flattened = path.flatten(0.25);
        assert!(flattened.is_ok(), "the ring path must flatten");
        let segments = flattened.unwrap_or_default();
        // Non-zero winding keeps the band and removes the inner box.
        assert!(ae_raster::cpu::sample_is_filled(
            1.0,
            5.0,
            &segments,
            FillRule::NonZero
        ));
        assert!(!ae_raster::cpu::sample_is_filled(
            5.0,
            5.0,
            &segments,
            FillRule::NonZero
        ));
        assert_eq!(path.control_bounds(), Rect::new(0.0, 0.0, 10.0, 10.0).ok());
    }
}
