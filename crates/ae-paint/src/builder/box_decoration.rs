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
pub(super) mod gradient;
mod marker;
mod svg;

pub use svg::rasterize_svg_draws;

use std::collections::HashSet;

use ae_base::NodeSlot;
use ae_css::ComponentValue;
use ae_css::color::{CssColor, Rgba, parse_color_from_values};
use ae_css::parser::{split_top_level_commas, trim_whitespace_slice};
use ae_css::tokenizer::Token;
use ae_css::values::{LengthPercentage, LengthUnit, ValueContext};
use ae_layout::{Fragment, FragmentKind, PhysicalRect};
use ae_raster::{Color, FillRule, LinearColor, Path, PathBuilder, RasterError, Rect};
use ae_style::ComputedStyle;
use ae_style::computed::PropertyValue;

use super::BuildDiagnostics;
use crate::display::{DisplayItem, DisplayItemKind};
use crate::properties::{ClipShape, EffectNodeId, ScrollNodeId, TransformNodeId};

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
    pub shape: ClipShape,
    pub items: std::ops::Range<usize>,
}

/// Local affine transform applied to a subrange of emitted display items
/// (used for rotated `<textPath>` glyphs, SVG 2 §11.6.1).
pub(super) struct ItemTransform {
    pub local: ae_raster::AffineTransform,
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
) -> (Vec<ItemClip>, Vec<ItemTransform>, usize) {
    let images = paint.images;
    let mut clips = Vec::new();
    let mut transforms = Vec::new();
    if !paints_visible(computed) {
        return (clips, transforms, items.len());
    }
    let Some(rect) = BoxRect::from_physical(fragment.rect) else {
        diagnostics.invalid_rects += 1;
        return (clips, transforms, items.len());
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
    let shadows = resolve_box_shadows(computed);
    for shadow in shadows.iter().rev().filter(|shadow| !shadow.inset) {
        emit_outer_box_shadow(rect, corners, shadow, slot, diagnostics, items);
    }
    if let Ok(Some(filters)) = super::effects::parse_backdrop_filters(computed)
        && !rect.is_empty()
        && let Some(bounds) = rect.raster()
    {
        let mask = if corners.is_zero() {
            None
        } else {
            let mut builder = Path::builder();
            if rounded_rect_path(&mut builder, rect, corners, true).is_ok() {
                Some(builder.finish())
            } else {
                None
            }
        };
        items.push(DisplayItem {
            node: slot,
            kind: DisplayItemKind::BackdropFilter {
                rect: bounds,
                mask,
                filters,
            },
            transform: TransformNodeId::ROOT,
            clip: None,
            effect: EffectNodeId::ROOT,
            scroll: ScrollNodeId::ROOT,
        });
    }
    let padding_box = rect.inset(Edges {
        top: fragment.border.top,
        right: fragment.border.right,
        bottom: fragment.border.bottom,
        left: fragment.border.left,
    });
    if fragment.box_pseudo.is_some()
        || paint.canvas_source.is_none()
        || fragment.node != paint.canvas_source
    {
        if has_background_clip_text(computed) {
            // `background-clip: text` paints its background layers masked to
            // descendant glyph runs via `Recorder` (`ClippedTextBackground`).
        } else {
            let clip_box = background_clip_box(rect, padding_box, corners, fragment, computed);
            if let Some((bg_rect, bg_corners)) = clip_box {
                emit_background(
                    bg_rect,
                    bg_corners,
                    computed,
                    slot,
                    images,
                    diagnostics,
                    &mut clips,
                    items,
                );
            } else {
                diagnostics.unresolved_backgrounds += 1;
            }
            emit_background_image(
                rect,
                clip_box.map_or(corners, |(_, clip_corners)| clip_corners),
                padding_box,
                computed,
                slot,
                images,
                diagnostics,
                items,
                &mut clips,
            );
        }
    }
    if matches!(
        computed.get("display"),
        Some(PropertyValue::Keyword(kind)) if kind == "list-item" || kind == "flow-root list-item"
    ) {
        marker::paint(fragment, rect, computed, slot, diagnostics, items);
    }
    emit_element_image(
        rect,
        corners,
        fragment,
        computed,
        slot,
        images,
        diagnostics,
        items,
        &mut clips,
    );
    emit_canvas_bitmap(
        fragment,
        rect,
        corners,
        slot,
        images,
        diagnostics,
        items,
        &mut clips,
    );
    emit_frame_bitmap(
        fragment,
        rect,
        corners,
        computed,
        slot,
        images,
        diagnostics,
        items,
        &mut clips,
    );
    let svg_clip = fragment
        .node
        .and_then(|node| images?.svg.get(&node))
        .and_then(|draws| {
            emit_svg(
                rect,
                corners,
                draws,
                slot,
                paint.text,
                diagnostics,
                items,
                &mut transforms,
            )
        });
    if let Some(clip) = svg_clip {
        clips.push(clip);
    }
    if !padding_box.is_empty() {
        let padding_corners = shrink_corners_by_edges(
            corners,
            Edges {
                top: fragment.border.top,
                right: fragment.border.right,
                bottom: fragment.border.bottom,
                left: fragment.border.left,
            },
        )
        .normalize(padding_box.width(), padding_box.height());
        for shadow in shadows.iter().rev().filter(|shadow| shadow.inset) {
            emit_inset_box_shadow(
                padding_box,
                padding_corners,
                shadow,
                slot,
                diagnostics,
                items,
            );
        }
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
    (clips, transforms, outline_start)
}

/// Emits padded, rounded background and border decorations for a non-replaced
/// `display: inline` fragment (`<code>`, `<kbd>`, `<mark>`, inline badges).
///
/// Spec: CSS 2.2 §§8.4, 9.4.2, 10.6.1, CSS Backgrounds 3 §§3.2, 4, &
/// CSS Fragmentation 3 §5 (`box-decoration-break: slice`) — an inline box's
/// background and border expand outward from its font content area by padding
/// and border width without changing line height, omitting start/end edges at
/// line-break boundaries unless `box-decoration-break: clone`.
pub(super) fn emit_inline_box(
    fragment: &Fragment,
    slot: NodeSlot,
    computed: &ComputedStyle,
    images: Option<&crate::display::ImagePaintStore>,
    inline_edges: (bool, bool),
    items: &mut Vec<DisplayItem>,
) -> bool {
    if !paints_visible(computed) || !super::text::is_inline_display(computed) {
        return false;
    }
    let has_bg = super::text::inline_background(computed).is_some();
    let has_border_prop = computed.get("border").is_some()
        || computed.get("border-top").is_some()
        || computed.get("border-right").is_some()
        || computed.get("border-bottom").is_some()
        || computed.get("border-left").is_some()
        || computed.get("border-style").is_some()
        || computed.get("border-top-style").is_some()
        || computed.get("border-right-style").is_some()
        || computed.get("border-bottom-style").is_some()
        || computed.get("border-left-style").is_some();
    if !has_bg && !has_border_prop {
        return false;
    }
    let mut inline_diag = BuildDiagnostics::default();
    let mut sides = if has_border_prop {
        resolve_sides(computed, &mut inline_diag)
    } else {
        Edges {
            top: None,
            right: None,
            bottom: None,
            left: None,
        }
    };
    let clone_break = matches!(
        computed.get("box-decoration-break"),
        Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("clone")
    );
    let (has_start, has_end) = if clone_break {
        (true, true)
    } else {
        inline_edges
    };
    let is_rtl = matches!(
        computed.get("direction"),
        Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("rtl")
    );
    let (has_left, has_right) = if is_rtl {
        (has_end, has_start)
    } else {
        (has_start, has_end)
    };
    if !has_left {
        sides.left = None;
    }
    if !has_right {
        sides.right = None;
    }
    let has_border = [sides.top, sides.right, sides.bottom, sides.left]
        .iter()
        .any(Option::is_some);
    if !has_bg && !has_border {
        return false;
    }
    let content = fragment
        .inline_content_box
        .map_or(fragment.rect, |(cy, ch)| PhysicalRect {
            x: fragment.rect.x,
            y: cy,
            width: fragment.rect.width,
            height: ch,
        });
    let ctx = gradient::gradient_value_context(computed);
    let pad = |name: &str| -> f64 {
        match computed.get(name) {
            Some(PropertyValue::LengthPercentage(lp)) => lp
                .resolve(&ctx)
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(0.0),
            _ => 0.0,
        }
    };
    let expand_top = pad("padding-top") + sides.top.map_or(0.0, |s| s.width);
    let expand_right = if has_right {
        pad("padding-right") + sides.right.map_or(0.0, |s| s.width)
    } else {
        0.0
    };
    let expand_bottom = pad("padding-bottom") + sides.bottom.map_or(0.0, |s| s.width);
    let expand_left = if has_left {
        pad("padding-left") + sides.left.map_or(0.0, |s| s.width)
    } else {
        0.0
    };
    let expanded = PhysicalRect {
        x: content.x - expand_left,
        y: content.y - expand_top,
        width: content.width + expand_left + expand_right,
        height: content.height + expand_top + expand_bottom,
    };
    let Some(rect) = BoxRect::from_physical(expanded) else {
        return false;
    };
    if rect.is_empty() {
        return false;
    }
    let mut corners = resolve_corners(computed, rect, &mut inline_diag);
    if !has_left {
        corners.top_left = Radius { x: 0.0, y: 0.0 };
        corners.bottom_left = Radius { x: 0.0, y: 0.0 };
    }
    if !has_right {
        corners.top_right = Radius { x: 0.0, y: 0.0 };
        corners.bottom_right = Radius { x: 0.0, y: 0.0 };
    }
    if has_bg {
        // Inline backgrounds paint no images here, so the clip items a
        // background could need are already applied through `corners`.
        emit_background(
            rect,
            corners,
            computed,
            slot,
            images,
            &mut inline_diag,
            &mut Vec::new(),
            items,
        );
    }
    if has_border {
        emit_borders_with_sides(
            &FragmentKind::Text,
            rect,
            corners,
            sides,
            computed,
            slot,
            &mut inline_diag,
            items,
        );
    }
    true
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
                shape: ClipShape::Rect(bounds),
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
    let ctx = gradient::gradient_value_context(computed);
    let border = match computed.get("border") {
        Some(value) => shorthand_or_count(value, current, &ctx, diagnostics),
        None => None,
    };
    let shorthands = SideShorthands {
        border,
        edge_widths: computed
            .get("border-width")
            .and_then(|value| edge_widths(value, &ctx)),
        edge_styles: computed.get("border-style").and_then(edge_styles),
        edge_colors: computed
            .get("border-color")
            .and_then(|value| edge_colors(value, current)),
    };
    let sides: [Option<BorderSide>; 4] =
        std::array::from_fn(|index| resolve_side(computed, index, shorthands, &ctx, diagnostics));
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
    ctx: &ValueContext,
    diagnostics: &mut BuildDiagnostics,
) -> Option<BorderSide> {
    let (style_name, width_name, color_name, shorthand_name) = SIDE_PROPERTIES[index];
    let current = computed.current_color();
    let side_shorthand = computed
        .get(shorthand_name)
        .and_then(|value| shorthand_or_count(value, current, ctx, diagnostics));

    let style_spec = computed
        .get(style_name)
        .map(style_spec_from_property)
        .or_else(|| side_shorthand.map(|value| value.style))
        .or_else(|| shorthands.edge_styles.map(|values| values[index]))
        .or_else(|| shorthands.border.map(|value| value.style))
        .unwrap_or(StyleSpec::None);
    let width_spec = computed
        .get(width_name)
        .map(|value| width_spec_from_property(value, ctx))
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
    ctx: &ValueContext,
    diagnostics: &mut BuildDiagnostics,
) -> Option<BorderShorthand> {
    if let Ok(shorthand) = border_shorthand(value, current, ctx) {
        return Some(shorthand);
    }
    diagnostics.unresolved_borders += 1;
    None
}

/// Parses `<line-width> || <line-style> || <color>` in any order (CSS 2.2
/// §8.5.4). A repeated component makes the value invalid.
fn border_shorthand(
    value: &PropertyValue,
    current: Rgba,
    ctx: &ValueContext,
) -> Result<BorderShorthand, ()> {
    let owned;
    let values: &[ComponentValue] = match value {
        PropertyValue::Tokens(values) => values,
        PropertyValue::Keyword(keyword) => {
            owned = [tagged_ident(keyword)];
            &owned
        }
        PropertyValue::LengthPercentage(length) => {
            return Ok(BorderShorthand {
                width: width_spec_length(length, ctx),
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
            set_once(&mut width, width_spec_length(&length, ctx))?;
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
/// Splits a token slice into individual non-whitespace component values.
///
/// Spec: CSS Syntax 3 §5.3 & CSS Images 3 §3.4 — whitespace is optional between
/// adjacent component values that do not lexically merge (e.g. `rgb(0,0,0)50%`
/// or `var(--c)20.74%` after custom-property substitution).
fn value_groups(values: &[ComponentValue]) -> Vec<&[ComponentValue]> {
    values
        .iter()
        .enumerate()
        .filter_map(|(index, value)| {
            (!matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
                .then_some(&values[index..=index])
        })
        .collect()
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
fn edge_widths(value: &PropertyValue, ctx: &ValueContext) -> Option<[WidthSpec; 4]> {
    match value {
        PropertyValue::Keyword(keyword) => Some([width_spec_keyword(keyword); 4]),
        PropertyValue::LengthPercentage(length) => Some([width_spec_length(length, ctx); 4]),
        PropertyValue::Tokens(values) => {
            let groups = value_groups(values);
            four_of(&groups, |group| width_spec_component(group, ctx))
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

fn width_spec_from_property(value: &PropertyValue, ctx: &ValueContext) -> WidthSpec {
    match value {
        PropertyValue::Keyword(keyword) => width_spec_keyword(keyword),
        PropertyValue::LengthPercentage(length) => width_spec_length(length, ctx),
        PropertyValue::Number(number) if number.abs() <= EPS => WidthSpec::Px(0.0),
        PropertyValue::Tokens(values) => width_spec_component(values, ctx),
        _ => WidthSpec::Unresolved,
    }
}

fn width_spec_component(component: &[ComponentValue], ctx: &ValueContext) -> WidthSpec {
    if let [ComponentValue::PreservedToken(Token::Ident(ident))] = component {
        return width_spec_keyword(ident);
    }
    match LengthPercentage::parse(component) {
        Ok(length) => width_spec_length(&length, ctx),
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

/// Resolves a `<line-width>` length to CSS pixels.
///
/// Spec: CSS Backgrounds 3 §4.3 (`<line-width>` is `<length [0,∞]> | thin | medium | thick`;
/// percentages are invalid) and CSS Values 4 §6, §10 (relative lengths and math functions).
fn width_spec_length(length: &LengthPercentage, ctx: &ValueContext) -> WidthSpec {
    if matches!(length, LengthPercentage::Percentage(_)) {
        return WidthSpec::Unresolved;
    }
    let no_percent = ValueContext {
        percentage_basis: None,
        ..*ctx
    };
    match length.resolve(&no_percent) {
        Some(px) if px.is_finite() => WidthSpec::Px(px),
        _ => WidthSpec::Unresolved,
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
    let ctx = gradient::gradient_value_context(computed);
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
            radius_px(&horizontal, rect.width(), &ctx),
            radius_px(&vertical, rect.height(), &ctx),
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
/// against the border-box height (CSS Backgrounds 3 §5.1). Relative lengths and
/// CSS math functions resolve against `ctx` (CSS Values 4 §6, §10).
fn radius_px(length: &LengthPercentage, basis: f64, ctx: &ValueContext) -> Option<f64> {
    let axis_ctx = ValueContext {
        percentage_basis: Some(basis),
        ..*ctx
    };
    length.resolve(&axis_ctx).filter(|px| px.is_finite())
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
/// so the background covers the border box, clipped by the corner radii. The
/// caller passes the already-resolved background painting area.
#[allow(clippy::too_many_arguments)]
fn emit_background(
    rect: BoxRect,
    corners: Corners,
    computed: &ComputedStyle,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    clips: &mut Vec<ItemClip>,
    items: &mut Vec<DisplayItem>,
) {
    let rgba = match background_color(computed) {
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
    let Some(color) = linear_color(rgba) else {
        diagnostics.unresolved_backgrounds += 1;
        return;
    };
    if let Some(mask_url) = mask_image_url(computed) {
        if emit_masked_background(
            rect,
            computed,
            rgba,
            &mask_url,
            slot,
            images,
            diagnostics,
            items,
        ) {
            return;
        }
        diagnostics.unresolved_images += 1;
        return;
    }
    if emit_gradient_masked_background(
        rect,
        corners,
        computed,
        color,
        slot,
        diagnostics,
        clips,
        items,
    ) {
        return;
    }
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
/// Converts a raster rectangle and normalized corner radii into a [`ClipShape`].
///
/// Spec: CSS Backgrounds 3 §5.3 (Corner Clipping).
fn clip_shape_for_corners(rect: Rect, corners: Corners) -> ClipShape {
    if corners.is_zero() {
        return ClipShape::Rect(rect);
    }
    let tl = (corners.top_left.x as f32, corners.top_left.y as f32);
    let tr = (corners.top_right.x as f32, corners.top_right.y as f32);
    let br = (corners.bottom_right.x as f32, corners.bottom_right.y as f32);
    let bl = (corners.bottom_left.x as f32, corners.bottom_left.y as f32);
    if (tl.0 - tl.1).abs() <= f32::EPSILON && tl == tr && tl == br && tl == bl {
        ClipShape::RoundedRect { rect, radius: tl.0 }
    } else {
        ClipShape::EllipticalRoundedRect {
            rect,
            radii: [tl, tr, br, bl],
        }
    }
}

/// Computes the content box and inner content-edge corner radii of a replaced element.
///
/// Spec: CSS Images 3 §4.3 & CSS Backgrounds 3 §5.3.
fn content_box_and_corners(
    rect: BoxRect,
    corners: Corners,
    fragment: &Fragment,
    computed: &ComputedStyle,
    ctx: &ValueContext,
) -> (BoxRect, Corners) {
    let pct_ctx = ValueContext {
        percentage_basis: Some(rect.width()),
        ..*ctx
    };
    let pad = |prop: &str| match computed.get(prop) {
        Some(PropertyValue::LengthPercentage(lp)) => lp.resolve(&pct_ctx).unwrap_or(0.0).max(0.0),
        Some(PropertyValue::Percentage(p)) => (rect.width() * p / 100.0).max(0.0),
        _ => 0.0,
    };
    let inset = Edges {
        top: fragment.border.top + pad("padding-top"),
        right: fragment.border.right + pad("padding-right"),
        bottom: fragment.border.bottom + pad("padding-bottom"),
        left: fragment.border.left + pad("padding-left"),
    };
    let content = rect.inset(inset);
    let content_corners = if corners.is_zero() || content.is_empty() {
        Corners::default()
    } else {
        shrink_corners_by_edges(corners, inset).normalize(content.width(), content.height())
    };
    (content, content_corners)
}

/// Resolves the concrete object size under `object-fit`.
///
/// Spec: CSS Images 3 §4.5.2 (`object-fit`).
fn object_fit_size(
    computed: &ComputedStyle,
    content_w: f64,
    content_h: f64,
    nat_w: f64,
    nat_h: f64,
) -> (f64, f64) {
    let keyword = match computed.get("object-fit") {
        Some(PropertyValue::Keyword(kw)) => kw.as_str(),
        _ => "fill",
    };
    if keyword.eq_ignore_ascii_case("contain") {
        let scale = (content_w / nat_w).min(content_h / nat_h);
        (nat_w * scale, nat_h * scale)
    } else if keyword.eq_ignore_ascii_case("cover") {
        let scale = (content_w / nat_w).max(content_h / nat_h);
        (nat_w * scale, nat_h * scale)
    } else if keyword.eq_ignore_ascii_case("none") {
        (nat_w, nat_h)
    } else if keyword.eq_ignore_ascii_case("scale-down") {
        let scale = (content_w / nat_w).min(content_h / nat_h).min(1.0);
        (nat_w * scale, nat_h * scale)
    } else {
        (content_w, content_h)
    }
}

/// Emits a replaced image (`<img>`) sized by `object-fit` / `object-position`
/// and clipped to the content-box curve.
///
/// Spec: CSS Images 3 §4.5 (`object-fit`, `object-position`), §5 (paint order),
/// and CSS Backgrounds 3 §5.3 (replaced content is always trimmed to the
/// content edge `border-radius` curve).
#[allow(clippy::too_many_arguments)]
fn emit_element_image(
    rect: BoxRect,
    corners: Corners,
    fragment: &Fragment,
    computed: &ComputedStyle,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
    clips: &mut Vec<ItemClip>,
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
    let ctx = gradient::gradient_value_context(computed);
    let (content, content_corners) =
        content_box_and_corners(rect, corners, fragment, computed, &ctx);
    if content.is_empty() {
        return;
    }
    let content_w = content.width();
    let content_h = content.height();
    let (dest_w, dest_h) = object_fit_size(
        computed,
        content_w,
        content_h,
        f64::from(image.width),
        f64::from(image.height),
    );
    let default_pos = (0.5 * (content_w - dest_w), 0.5 * (content_h - dest_h));
    let (pos_x, pos_y) = resolve_position_property(
        computed,
        "object-position",
        0,
        default_pos,
        content_w,
        content_h,
        dest_w,
        dest_h,
        &ctx,
    )
    .unwrap_or(default_pos);
    let dest = BoxRect {
        x0: content.x0 + pos_x,
        y0: content.y0 + pos_y,
        x1: content.x0 + pos_x + dest_w,
        y1: content.y0 + pos_y + dest_h,
    };
    let Some(area) = dest.raster() else {
        diagnostics.invalid_rects += 1;
        return;
    };
    let idx = items.len();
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
    let overflows = dest.x0 < content.x0 - 1e-3
        || dest.y0 < content.y0 - 1e-3
        || dest.x1 > content.x1 + 1e-3
        || dest.y1 > content.y1 + 1e-3;
    if (!content_corners.is_zero() || overflows)
        && let Some(clip_bounds) = content.raster()
    {
        clips.push(ItemClip {
            shape: clip_shape_for_corners(clip_bounds, content_corners),
            items: idx..idx + 1,
        });
    }
}

/// Spec: SVG 2 §13.4, CSS Masking 1 §5.1, and CSS Backgrounds 3 §5.3. Emit one
/// nonzero path for each shape's clipped area and trim to `border-radius` when
/// rounded. Paint order and opacity remain those of the viewport's existing
/// display-list context.
#[allow(clippy::too_many_arguments)]
fn emit_svg(
    viewport: BoxRect,
    corners: Corners,
    draws: &[ae_layout::SvgDraw],
    slot: NodeSlot,
    text: &mut super::text::TextDiagnostics,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
    transforms: &mut Vec<ItemTransform>,
) -> Option<ItemClip> {
    let Some(bounds) = viewport.raster() else {
        diagnostics.invalid_rects += 1;
        return None;
    };
    let start = items.len();
    let mut overflows = false;
    let mut draw_idx = 0;
    while draw_idx < draws.len() {
        let fill = match &draws[draw_idx] {
            ae_layout::SvgDraw::Fill(fill) => {
                draw_idx += 1;
                fill
            }
            ae_layout::SvgDraw::Path(path_draw) => {
                if let Some(mask) = &path_draw.mask {
                    let mut group = vec![path_draw.as_ref()];
                    let mut next_idx = draw_idx + 1;
                    while next_idx < draws.len() {
                        if let ae_layout::SvgDraw::Path(next_path) = &draws[next_idx]
                            && next_path.mask.as_ref().is_some_and(|other| {
                                std::sync::Arc::ptr_eq(mask, other) || mask == other
                            })
                        {
                            group.push(next_path.as_ref());
                            next_idx += 1;
                        } else {
                            break;
                        }
                    }
                    if svg::emit_masked_path_group(
                        viewport,
                        bounds,
                        &group,
                        mask,
                        slot,
                        diagnostics,
                        items,
                    ) {
                        overflows = true;
                    }
                    draw_idx = next_idx;
                    continue;
                }
                if svg::emit_path_draw(viewport, path_draw, slot, diagnostics, items) {
                    overflows = true;
                }
                draw_idx += 1;
                continue;
            }
            ae_layout::SvgDraw::Text(run) => {
                // Glyph ink can extend outside its typographic bounds.
                overflows = true;
                let text_start = items.len();
                let fragment = run.placed(viewport.x0, viewport.y0);
                super::text::emit_text(
                    &fragment,
                    slot,
                    Some(&run.style),
                    false,
                    false,
                    false,
                    text,
                    items,
                );
                if let Some(([rx, ry], angle)) = run.rotation
                    && angle.abs() > 1e-6
                    && text_start < items.len()
                {
                    let cx = viewport.x0 + rx;
                    let cy = viewport.y0 + ry;
                    let cos = angle.cos();
                    let sin = angle.sin();
                    transforms.push(ItemTransform {
                        local: ae_raster::AffineTransform {
                            a: cos as f32,
                            b: sin as f32,
                            c: (-sin) as f32,
                            d: cos as f32,
                            e: (cx - cos * cx + sin * cy) as f32,
                            f: (cy - sin * cx - cos * cy) as f32,
                        },
                        items: text_start..items.len(),
                    });
                }
                draw_idx += 1;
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
    ((overflows || !corners.is_zero()) && start < items.len()).then_some(ItemClip {
        shape: clip_shape_for_corners(bounds, corners),
        items: start..items.len(),
    })
}

/// Emits an HTML `canvas` bitmap over its border box, trimmed to `border-radius`.
///
/// Spec: WHATWG HTML, the `canvas` element, CSS Images 3 §5, and CSS
/// Backgrounds 3 §5.3. The bitmap scales to the CSS border box. A canvas with
/// no bitmap paints nothing here, which is the transparent-black initial
/// contents. The caller assigns the box's effect node afterwards, so element
/// opacity composites the bitmap.
#[allow(clippy::too_many_arguments)]
fn emit_canvas_bitmap(
    fragment: &Fragment,
    rect: BoxRect,
    corners: Corners,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
    clips: &mut Vec<ItemClip>,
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
    let idx = items.len();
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
    if !corners.is_zero() {
        clips.push(ItemClip {
            shape: clip_shape_for_corners(area, corners),
            items: idx..idx + 1,
        });
    }
}

/// Emits a nested browsing context (`iframe` / `object`) viewport over the host content box.
///
/// Spec: WHATWG HTML §4.8.5, §4.8.7, §15.4.2, CSS 2.2 §10.3.2, and CSS
/// Backgrounds 3 §5.3.
#[allow(clippy::too_many_arguments)]
fn emit_frame_bitmap(
    fragment: &Fragment,
    rect: BoxRect,
    corners: Corners,
    computed: &ComputedStyle,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
    clips: &mut Vec<ItemClip>,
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
    let ctx = gradient::gradient_value_context(computed);
    let (content, content_corners) =
        content_box_and_corners(rect, corners, fragment, computed, &ctx);
    if image.width == 0 || image.height == 0 || content.is_empty() {
        return;
    }
    let Some(area) = content.raster() else {
        diagnostics.invalid_rects += 1;
        return;
    };
    let idx = items.len();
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
    if !content_corners.is_zero() {
        clips.push(ItemClip {
            shape: clip_shape_for_corners(area, content_corners),
            items: idx..idx + 1,
        });
    }
}

/// Whether `background-clip` (or `-webkit-background-clip`) selects `text`.
///
/// Spec: CSS Backgrounds 4 §2 (`background-clip: text`).
pub(super) fn has_background_clip_text(computed: &ComputedStyle) -> bool {
    for prop in ["background-clip", "-webkit-background-clip"] {
        let Some(val) = computed.get(prop) else {
            continue;
        };
        let is_text = match val {
            PropertyValue::Keyword(kw) => kw.eq_ignore_ascii_case("text"),
            PropertyValue::Tokens(tokens) => matches!(
                trim_whitespace_slice(tokens),
                [ComponentValue::PreservedToken(Token::Ident(kw))]
                    if kw.eq_ignore_ascii_case("text")
            ),
            _ => false,
        };
        if is_text {
            return true;
        }
    }
    false
}

/// Resolves the background display items for an element using `background-clip: text`.
///
/// Used both for box elements (`<h1>`) and inline text elements (`<span>`).
pub(super) fn build_text_clip_background_layers(
    fragment: &Fragment,
    computed: &ComputedStyle,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
) -> Vec<DisplayItemKind> {
    let Some(rect) = BoxRect::from_physical(fragment.rect) else {
        return Vec::new();
    };
    let padding_box = rect.inset(Edges {
        top: fragment.border.top,
        right: fragment.border.right,
        bottom: fragment.border.bottom,
        left: fragment.border.left,
    });
    let corners = Corners::default();
    let mut items = Vec::new();
    let mut clips = Vec::new();
    emit_background(
        rect,
        corners,
        computed,
        slot,
        images,
        diagnostics,
        &mut clips,
        &mut items,
    );
    emit_background_image_inner(
        rect,
        corners,
        padding_box,
        computed,
        slot,
        images,
        diagnostics,
        &mut items,
        &mut clips,
        true,
    );
    items.into_iter().map(|item| item.kind).collect()
}

/// Emits `background-image` layers (CSS Backgrounds 3 §3.2) bottom-to-top.
///
/// Supports mixed comma-separated `url()` and gradient layers, `background-repeat`
/// (`repeat`, `no-repeat`, `repeat-x`, `repeat-y`), `background-size` (`auto`,
/// `cover`, `contain`, `<length-percentage>{1,2}`), and `background-position`.
#[allow(clippy::too_many_arguments)]
fn emit_background_image(
    rect: BoxRect,
    corners: Corners,
    padding_box: BoxRect,
    computed: &ComputedStyle,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
    clips: &mut Vec<ItemClip>,
) {
    emit_background_image_inner(
        rect,
        corners,
        padding_box,
        computed,
        slot,
        images,
        diagnostics,
        items,
        clips,
        false,
    );
}

/// One `background-origin`/`background-clip` box keyword.
///
/// Spec: CSS Backgrounds and Borders 3 §3.7 (`background-origin`) and §3.8
/// (`background-clip`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum BackgroundBox {
    Border,
    Padding,
    Content,
}

/// Reads the box keyword of one background layer, or `None` when unsupported.
///
/// `background-origin` and `background-clip` are per-layer lists like every
/// other background longhand, so a shorter list repeats and an unsupported
/// keyword makes only its own layer fall back to the diagnostic counter. `None`
/// as the layer index selects the final layer, which is where the spec takes
/// the box for a single-valued `background-color`.
///
/// Spec: CSS Backgrounds and Borders 3 §2.2 (comma-separated layers), §3.7, §3.8.
fn background_box_keyword(
    computed: &ComputedStyle,
    property: &str,
    layer: Option<usize>,
    default: BackgroundBox,
) -> Option<BackgroundBox> {
    fn parse(keyword: &str) -> Option<BackgroundBox> {
        // Spec: CSS Backgrounds and Borders 3 §3.8 — `text` paints inside the
        // border box and masks to the element's own glyphs, which the text
        // background path applies through the recorded glyph runs.
        if keyword.eq_ignore_ascii_case("border-box") || keyword.eq_ignore_ascii_case("text") {
            Some(BackgroundBox::Border)
        } else if keyword.eq_ignore_ascii_case("padding-box") {
            Some(BackgroundBox::Padding)
        } else if keyword.eq_ignore_ascii_case("content-box") {
            Some(BackgroundBox::Content)
        } else {
            None
        }
    }
    let keyword = match computed.get(property) {
        None => return Some(default),
        Some(PropertyValue::Keyword(keyword)) => keyword.clone(),
        Some(PropertyValue::Tokens(_)) => {
            let slice = if let Some(layer_idx) = layer {
                property_layer_slice(computed, property, layer_idx)?
            } else {
                let PropertyValue::Tokens(tokens) = computed.get(property)? else {
                    return None;
                };
                split_top_level_commas(tokens).last().copied()?
            };
            let mut idents = slice.iter().filter_map(|token| match token {
                ComponentValue::PreservedToken(Token::Whitespace | Token::Comma) => None,
                ComponentValue::PreservedToken(Token::Ident(ident)) => Some(ident.as_str()),
                _ => Some(""),
            });
            let first = idents.next()?;
            if idents.next().is_some() {
                return None;
            }
            first.to_owned()
        }
        Some(_) => return None,
    };
    parse(&keyword)
}

/// Resolves one background box keyword to its rectangle and shrunken corners.
///
/// The padding and content boxes inset the border box by the border and padding
/// edges; a radius shrinks by the same insets and is clamped to the smaller box.
///
/// Spec: CSS Backgrounds and Borders 3 §3.7–§3.8 (the three boxes are the
/// border, padding and content boxes of CSS Box Model §2).
fn background_area(
    box_kind: BackgroundBox,
    rect: BoxRect,
    corners: Corners,
    padding_box: BoxRect,
    content_box: BoxRect,
) -> (BoxRect, Corners) {
    let shrink = |target: BoxRect| {
        if corners.is_zero() || target.is_empty() {
            return (target, Corners::default());
        }
        let inset = Edges {
            top: target.y0 - rect.y0,
            right: rect.x1 - target.x1,
            bottom: rect.y1 - target.y1,
            left: target.x0 - rect.x0,
        };
        let corners =
            shrink_corners_by_edges(corners, inset).normalize(target.width(), target.height());
        (target, corners)
    };
    match box_kind {
        BackgroundBox::Border => (rect, corners),
        BackgroundBox::Padding => shrink(padding_box),
        BackgroundBox::Content => shrink(content_box),
    }
}

/// Content box of `rect`, resolved from the padding longhands.
///
/// Spec: CSS Box Model §2.1 (content box), CSS Backgrounds 3 §3.8.
fn content_box_of(
    computed: &ComputedStyle,
    rect: BoxRect,
    padding_box: BoxRect,
    ctx: &ValueContext,
) -> BoxRect {
    let pct_ctx = ValueContext {
        percentage_basis: Some(rect.width()),
        ..*ctx
    };
    let pad = |prop: &str| match computed.get(prop) {
        Some(PropertyValue::LengthPercentage(lp)) => lp.resolve(&pct_ctx).unwrap_or(0.0).max(0.0),
        Some(PropertyValue::Percentage(p)) => (rect.width() * p / 100.0).max(0.0),
        _ => 0.0,
    };
    padding_box.inset(Edges {
        top: pad("padding-top"),
        right: pad("padding-right"),
        bottom: pad("padding-bottom"),
        left: pad("padding-left"),
    })
}

#[allow(clippy::too_many_arguments)]
fn emit_background_image_inner(
    rect: BoxRect,
    corners: Corners,
    padding_box: BoxRect,
    computed: &ComputedStyle,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
    clips: &mut Vec<ItemClip>,
    allow_text_clip: bool,
) {
    let Some((tokens, shorthand)) = background_image_tokens(computed) else {
        return;
    };
    let layers = split_top_level_commas(tokens);
    let ctx = gradient::gradient_value_context(computed);
    let current = computed.current_color();
    let padding_box = if padding_box.is_empty() {
        rect
    } else {
        padding_box
    };
    let content_box = content_box_of(computed, rect, padding_box, &ctx);

    // Spec: CSS Backgrounds 3 §3.2 — layer 0 is topmost; paint from bottom to top.
    for (layer_idx, layer) in layers.iter().enumerate().rev() {
        // Spec: CSS Backgrounds and Borders 3 §3.7 (positioning area defaults to
        // the padding box) and §3.8 (painting area defaults to the border box).
        let Some(origin_kind) = background_box_keyword(
            computed,
            "background-origin",
            Some(layer_idx),
            BackgroundBox::Padding,
        ) else {
            diagnostics.unresolved_images += 1;
            continue;
        };
        let Some(clip_kind) = background_box_keyword(
            computed,
            "background-clip",
            Some(layer_idx),
            BackgroundBox::Border,
        ) else {
            diagnostics.unresolved_images += 1;
            continue;
        };
        let (pos_box, pos_corners) =
            background_area(origin_kind, rect, corners, padding_box, content_box);
        let (clip_box, clip_corners) =
            background_area(clip_kind, rect, corners, padding_box, content_box);
        if pos_box.is_empty() || clip_box.is_empty() {
            continue;
        }
        if gradient::layer_has_url(layer) {
            let Some(url) = first_url(layer) else {
                if images.is_some() {
                    diagnostics.unresolved_images += 1;
                }
                continue;
            };
            emit_url_background_layer(
                &url,
                layer_idx,
                pos_box,
                clip_box,
                clip_corners,
                computed,
                &ctx,
                slot,
                images,
                diagnostics,
                items,
                clips,
            );
            continue;
        }
        match gradient::resolve_single_layer(layer, shorthand, pos_box, current, &ctx) {
            gradient::LayerResult::Skip => {}
            gradient::LayerResult::Unsupported => {
                diagnostics.unresolved_images += 1;
            }
            gradient::LayerResult::Gradient(resolved) => {
                if !gradient_box_supported_inner(computed, allow_text_clip) {
                    diagnostics.unresolved_images += 1;
                    continue;
                }
                if let Some(mask_url) = mask_image_url(computed) {
                    if !emit_masked_gradient_layer(
                        pos_box,
                        pos_corners,
                        computed,
                        resolved,
                        &mask_url,
                        slot,
                        images,
                        diagnostics,
                        items,
                    ) {
                        diagnostics.unresolved_images += 1;
                    }
                    continue;
                }
                emit_gradient_layers(
                    pos_box,
                    pos_corners,
                    clip_box,
                    clip_corners,
                    vec![resolved],
                    slot,
                    diagnostics,
                    clips,
                    items,
                );
            }
        }
    }
}

fn background_image_tokens(computed: &ComputedStyle) -> Option<(&[ComponentValue], bool)> {
    if let Some(value) = computed.get("background-image") {
        return match value {
            PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => None,
            PropertyValue::Tokens(tokens) => Some((tokens, false)),
            _ => None,
        };
    }
    if let Some(PropertyValue::Tokens(tokens)) = computed.get("background") {
        return Some((tokens, true));
    }
    None
}

fn property_layer_slice<'a>(
    computed: &'a ComputedStyle,
    name: &str,
    layer_idx: usize,
) -> Option<&'a [ComponentValue]> {
    let PropertyValue::Tokens(tokens) = computed.get(name)? else {
        return None;
    };
    let parts = split_top_level_commas(tokens);
    if parts.is_empty() {
        return None;
    }
    Some(parts[layer_idx % parts.len()])
}

fn background_layer_repeat(computed: &ComputedStyle, layer_idx: usize) -> Option<(bool, bool)> {
    let parse_kw = |kw: &str| -> Option<(bool, bool)> {
        if kw.eq_ignore_ascii_case("repeat") {
            Some((true, true))
        } else if kw.eq_ignore_ascii_case("no-repeat") {
            Some((false, false))
        } else if kw.eq_ignore_ascii_case("repeat-x") {
            Some((true, false))
        } else if kw.eq_ignore_ascii_case("repeat-y") {
            Some((false, true))
        } else {
            None
        }
    };
    let parse_axis = |kw: &str| -> Option<bool> {
        if kw.eq_ignore_ascii_case("repeat") {
            Some(true)
        } else if kw.eq_ignore_ascii_case("no-repeat") {
            Some(false)
        } else {
            None
        }
    };
    match computed.get("background-repeat") {
        None => Some((true, true)),
        Some(PropertyValue::Keyword(kw)) => parse_kw(kw),
        Some(PropertyValue::Tokens(tokens)) => {
            let parts = split_top_level_commas(tokens);
            let slice = if parts.is_empty() {
                tokens.as_slice()
            } else {
                parts[layer_idx % parts.len()]
            };
            let idents: Vec<&str> = slice
                .iter()
                .filter_map(|t| match t {
                    ComponentValue::PreservedToken(Token::Whitespace) => None,
                    ComponentValue::PreservedToken(Token::Ident(s)) => Some(s.as_str()),
                    _ => Some(""),
                })
                .collect();
            match idents.as_slice() {
                [] => Some((true, true)),
                [single] => parse_kw(single),
                [rx, ry] => Some((parse_axis(rx)?, parse_axis(ry)?)),
                _ => None,
            }
        }
        Some(_) => None,
    }
}

fn resolve_bg_len_pct(comp: &ComponentValue, basis: f64, ctx: &ValueContext) -> Option<f64> {
    let context = ValueContext {
        percentage_basis: Some(basis),
        ..*ctx
    };
    match comp {
        ComponentValue::PreservedToken(Token::Number { value, .. }) if *value == 0.0 => Some(0.0),
        other => LengthPercentage::parse(std::slice::from_ref(other))
            .ok()?
            .resolve(&context),
    }
}

/// Intrinsic (natural) size of one background image layer.
///
/// A `None` axis means the image has no intrinsic dimension there, which the
/// `auto` sizing keyword resolves with the intrinsic ratio, or to the
/// background positioning area when there is no ratio either.
///
/// Spec: CSS Images 3 §4.3.1 (intrinsic dimensions and ratio),
/// CSS Backgrounds and Borders 3 §3.9.
#[derive(Clone, Copy, Default)]
struct BackgroundIntrinsic {
    width: Option<f64>,
    height: Option<f64>,
    /// Authored intrinsic ratio (`viewBox` for SVG).
    ratio: Option<f64>,
}

impl BackgroundIntrinsic {
    /// Intrinsic ratio.
    ///
    /// Authored dimensions win over the authored ratio: an SVG with a `viewBox`
    /// and explicit `width`/`height` intrinsic sizes to those dimensions, and
    /// the `viewBox` only supplies the ratio when a dimension is missing.
    ///
    /// Spec: SVG 2 §7.2 (intrinsic dimensions), CSS Images 3 §4.3.1.
    fn ratio(self) -> Option<f64> {
        if let (Some(w), Some(h)) = (self.width, self.height)
            && w > 0.0
            && h > 0.0
        {
            return Some(w / h);
        }
        self.ratio.filter(|r| r.is_finite() && *r > 0.0)
    }

    /// Resolves `auto` axes and ratios for `background-size`.
    ///
    /// `auto` uses the natural dimension; a missing dimension uses the
    /// intrinsic ratio, and only an image with neither falls back to the
    /// positioning area — so an SVG with only a percentage width fills the area
    /// height instead of the decoded fallback bitmap.
    ///
    /// Spec: CSS Backgrounds and Borders 3 §3.9.
    fn size(self, specified: (Option<f64>, Option<f64>), area_w: f64, area_h: f64) -> (f64, f64) {
        let ratio = self.ratio();
        let (width, height) = match (specified.0, specified.1) {
            (Some(width), Some(height)) => (width, height),
            // The specified axis and the intrinsic ratio decide the other one;
            // only a ratio-less image falls back to its dimension, then the area.
            (Some(width), None) => (
                width,
                ratio.map_or_else(|| self.height.unwrap_or(area_h), |ratio| width / ratio),
            ),
            (None, Some(height)) => (
                ratio.map_or_else(|| self.width.unwrap_or(area_w), |ratio| height * ratio),
                height,
            ),
            (None, None) => {
                let height = self
                    .height
                    .or_else(|| ratio.and_then(|ratio| self.width.map(|width| width / ratio)))
                    .unwrap_or(area_h);
                let width = self
                    .width
                    .or_else(|| ratio.map(|ratio| height * ratio))
                    .unwrap_or(area_w);
                (width, height)
            }
        };
        (width.max(0.0), height.max(0.0))
    }

    /// `cover` size: the smallest ratio-preserving rect that covers the area.
    ///
    /// Spec: CSS Backgrounds and Borders 3 §3.9 (`cover`).
    fn cover(area_w: f64, area_h: f64, ratio: Option<f64>) -> (f64, f64) {
        let Some(ratio) = ratio else {
            return (area_w, area_h);
        };
        let width = (area_w).max(area_h * ratio);
        (width, width / ratio)
    }

    /// `contain` size: the largest ratio-preserving rect inside the area.
    ///
    /// Spec: CSS Backgrounds and Borders 3 §3.9 (`contain`).
    fn contain(area_w: f64, area_h: f64, ratio: Option<f64>) -> (f64, f64) {
        let Some(ratio) = ratio else {
            return (area_w, area_h);
        };
        let width = (area_w).min(area_h * ratio);
        (width, width / ratio)
    }
}

#[allow(clippy::too_many_arguments)]
fn background_layer_size(
    computed: &ComputedStyle,
    layer_idx: usize,
    area_w: f64,
    area_h: f64,
    intrinsic: BackgroundIntrinsic,
    ctx: &ValueContext,
) -> Option<(f64, f64)> {
    let parse_axis = |comp: &ComponentValue, basis: f64| -> Option<Option<f64>> {
        if let ComponentValue::PreservedToken(Token::Ident(kw)) = comp
            && kw.eq_ignore_ascii_case("auto")
        {
            return Some(None);
        }
        resolve_bg_len_pct(comp, basis, ctx).map(|px| Some(px.max(0.0)))
    };
    let auto_size = || intrinsic.size((None, None), area_w, area_h);
    match computed.get("background-size") {
        None => Some(auto_size()),
        Some(PropertyValue::Keyword(kw)) => {
            if kw.eq_ignore_ascii_case("auto") {
                Some(auto_size())
            } else if kw.eq_ignore_ascii_case("cover") {
                Some(BackgroundIntrinsic::cover(
                    area_w,
                    area_h,
                    intrinsic.ratio(),
                ))
            } else if kw.eq_ignore_ascii_case("contain") {
                Some(BackgroundIntrinsic::contain(
                    area_w,
                    area_h,
                    intrinsic.ratio(),
                ))
            } else {
                None
            }
        }
        // Spec: CSS Backgrounds and Borders 3 §3.9 — a single `<length-percentage>`
        // sets the width and defaults the height to `auto` (preserving the image's
        // intrinsic aspect ratio). `compute_property` stores single-token percentages,
        // lengths, and bare `0` as typed `PropertyValue` variants rather than `Tokens`.
        Some(PropertyValue::Percentage(pct)) => {
            let w = (area_w * *pct / 100.0).max(0.0);
            Some(intrinsic.size((Some(w), None), area_w, area_h))
        }
        Some(PropertyValue::LengthPercentage(lp)) => {
            let context = ValueContext {
                percentage_basis: Some(area_w),
                ..*ctx
            };
            let w = lp.resolve(&context)?.max(0.0);
            Some(intrinsic.size((Some(w), None), area_w, area_h))
        }
        Some(PropertyValue::Number(value)) if *value == 0.0 => Some((0.0, 0.0)),
        Some(PropertyValue::Tokens(_)) => {
            let slice = property_layer_slice(computed, "background-size", layer_idx)?;
            let comps: Vec<&ComponentValue> = slice
                .iter()
                .filter(|t| !matches!(t, ComponentValue::PreservedToken(Token::Whitespace)))
                .collect();
            match comps.as_slice() {
                [] => Some(auto_size()),
                [ComponentValue::PreservedToken(Token::Ident(kw))] => {
                    if kw.eq_ignore_ascii_case("auto") {
                        Some(auto_size())
                    } else if kw.eq_ignore_ascii_case("cover") {
                        Some(BackgroundIntrinsic::cover(
                            area_w,
                            area_h,
                            intrinsic.ratio(),
                        ))
                    } else if kw.eq_ignore_ascii_case("contain") {
                        Some(BackgroundIntrinsic::contain(
                            area_w,
                            area_h,
                            intrinsic.ratio(),
                        ))
                    } else {
                        None
                    }
                }
                [single] => {
                    let w = parse_axis(single, area_w)?;
                    Some(intrinsic.size((w, None), area_w, area_h))
                }
                [first, second] => {
                    let specified = (parse_axis(first, area_w)?, parse_axis(second, area_h)?);
                    Some(intrinsic.size(specified, area_w, area_h))
                }
                _ => None,
            }
        }
        Some(_) => None,
    }
}

fn background_layer_position(
    computed: &ComputedStyle,
    layer_idx: usize,
    area_w: f64,
    area_h: f64,
    tile_w: f64,
    tile_h: f64,
    ctx: &ValueContext,
) -> Option<(f64, f64)> {
    resolve_position_property(
        computed,
        "background-position",
        layer_idx,
        (0.0, 0.0),
        area_w,
        area_h,
        tile_w,
        tile_h,
        ctx,
    )
}

/// Resolves a `<position>` property (`background-position` or `object-position`).
///
/// Spec: CSS Values 4 §4.2, CSS Backgrounds 3 §3.6, and CSS Images 3 §4.5.3.
#[allow(clippy::too_many_arguments)]
fn resolve_position_property(
    computed: &ComputedStyle,
    property: &str,
    layer_idx: usize,
    default_pos: (f64, f64),
    area_w: f64,
    area_h: f64,
    tile_w: f64,
    tile_h: f64,
    ctx: &ValueContext,
) -> Option<(f64, f64)> {
    let pct_pos = |pct: f64, area: f64, tile: f64| (area - tile) * pct / 100.0;
    let len_or_pct = |cv: &ComponentValue, area: f64, tile: f64| -> Option<f64> {
        match cv {
            ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
                Some(pct_pos(*value, area, tile))
            }
            ComponentValue::PreservedToken(Token::Number { value, .. }) if *value == 0.0 => {
                Some(0.0)
            }
            other => {
                let lp = LengthPercentage::parse(std::slice::from_ref(other)).ok()?;
                match lp {
                    LengthPercentage::Percentage(p) => Some(pct_pos(p, area, tile)),
                    _ => resolve_bg_len_pct(other, area - tile, ctx),
                }
            }
        }
    };
    let resolve_kw_x = |kw: &str| -> Option<f64> {
        if kw.eq_ignore_ascii_case("left") {
            Some(0.0)
        } else if kw.eq_ignore_ascii_case("center") {
            Some(pct_pos(50.0, area_w, tile_w))
        } else if kw.eq_ignore_ascii_case("right") {
            Some(area_w - tile_w)
        } else {
            None
        }
    };
    let resolve_kw_y = |kw: &str| -> Option<f64> {
        if kw.eq_ignore_ascii_case("top") {
            Some(0.0)
        } else if kw.eq_ignore_ascii_case("center") {
            Some(pct_pos(50.0, area_h, tile_h))
        } else if kw.eq_ignore_ascii_case("bottom") {
            Some(area_h - tile_h)
        } else {
            None
        }
    };
    let slice = match computed.get(property) {
        None => return Some(default_pos),
        Some(PropertyValue::Keyword(kw)) => {
            if let Some(x) = resolve_kw_x(kw) {
                return Some((x, pct_pos(50.0, area_h, tile_h)));
            }
            if let Some(y) = resolve_kw_y(kw) {
                return Some((pct_pos(50.0, area_w, tile_w), y));
            }
            return None;
        }
        // Spec: CSS Values 4 §4.2 / CSS Backgrounds 3 §3.6 — a single non-keyword
        // `<length-percentage>` sets the horizontal position and defaults vertical to `50%`.
        Some(PropertyValue::Percentage(pct)) => {
            return Some((pct_pos(*pct, area_w, tile_w), pct_pos(50.0, area_h, tile_h)));
        }
        Some(PropertyValue::Number(value)) if *value == 0.0 => {
            return Some((0.0, pct_pos(50.0, area_h, tile_h)));
        }
        Some(PropertyValue::LengthPercentage(lp)) => {
            let x = if let LengthPercentage::Percentage(pct) = lp {
                pct_pos(*pct, area_w, tile_w)
            } else {
                let context = ValueContext {
                    percentage_basis: Some(area_w - tile_w),
                    ..*ctx
                };
                lp.resolve(&context)?
            };
            return Some((x, pct_pos(50.0, area_h, tile_h)));
        }
        Some(PropertyValue::Tokens(_)) => property_layer_slice(computed, property, layer_idx)?,
        Some(_) => return None,
    };
    let comps: Vec<&ComponentValue> = slice
        .iter()
        .filter(|t| !matches!(t, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    match comps.as_slice() {
        [] => Some(default_pos),
        [single] => {
            if let ComponentValue::PreservedToken(Token::Ident(kw)) = single {
                if let Some(x) = resolve_kw_x(kw) {
                    return Some((x, pct_pos(50.0, area_h, tile_h)));
                }
                if let Some(y) = resolve_kw_y(kw) {
                    return Some((pct_pos(50.0, area_w, tile_w), y));
                }
                return None;
            }
            Some((
                len_or_pct(single, area_w, tile_w)?,
                pct_pos(50.0, area_h, tile_h),
            ))
        }
        [a, b] => {
            if let (
                ComponentValue::PreservedToken(Token::Ident(ka)),
                ComponentValue::PreservedToken(Token::Ident(kb)),
            ) = (a, b)
            {
                if let (Some(x), Some(y)) = (resolve_kw_x(ka), resolve_kw_y(kb)) {
                    return Some((x, y));
                }
                if let (Some(y), Some(x)) = (resolve_kw_y(ka), resolve_kw_x(kb)) {
                    return Some((x, y));
                }
                return None;
            }
            let x = match a {
                ComponentValue::PreservedToken(Token::Ident(kw)) => resolve_kw_x(kw)?,
                other => len_or_pct(other, area_w, tile_w)?,
            };
            let y = match b {
                ComponentValue::PreservedToken(Token::Ident(kw)) => resolve_kw_y(kw)?,
                other => len_or_pct(other, area_h, tile_h)?,
            };
            Some((x, y))
        }
        [
            ComponentValue::PreservedToken(Token::Ident(ex)),
            ox,
            ComponentValue::PreservedToken(Token::Ident(ey)),
            oy,
        ] => {
            let x_off = resolve_bg_len_pct(ox, area_w - tile_w, ctx)?;
            let y_off = resolve_bg_len_pct(oy, area_h - tile_h, ctx)?;
            let x = if ex.eq_ignore_ascii_case("left") {
                x_off
            } else if ex.eq_ignore_ascii_case("right") {
                area_w - tile_w - x_off
            } else {
                return None;
            };
            let y = if ey.eq_ignore_ascii_case("top") {
                y_off
            } else if ey.eq_ignore_ascii_case("bottom") {
                area_h - tile_h - y_off
            } else {
                return None;
            };
            Some((x, y))
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_url_background_layer(
    url: &str,
    layer_idx: usize,
    pos_area: BoxRect,
    clip_box: BoxRect,
    clip_corners: Corners,
    computed: &ComputedStyle,
    ctx: &ValueContext,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
    clips: &mut Vec<ItemClip>,
) {
    let Some(store) = images else {
        return;
    };
    let Some(resolve) = store.resolve_url.as_ref() else {
        diagnostics.unresolved_images += 1;
        return;
    };
    let Some(key) = resolve(url) else {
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
    let Some((repeat_x, repeat_y)) = background_layer_repeat(computed, layer_idx) else {
        diagnostics.unresolved_images += 1;
        return;
    };
    let area_w = pos_area.width().max(0.0);
    let area_h = pos_area.height().max(0.0);
    // A bitmap's intrinsic size is its pixel size; an asset with an authored
    // intrinsic size (SVG) or with no intrinsic axis overrides it.
    // Spec: CSS Images 3 §4.3.1.
    let intrinsic = store.natural.get(&key).map_or(
        BackgroundIntrinsic {
            width: Some(f64::from(image.width)),
            height: Some(f64::from(image.height)),
            ratio: None,
        },
        |(width, height, ratio)| BackgroundIntrinsic {
            width: *width,
            height: *height,
            ratio: *ratio,
        },
    );
    let Some((tile_w, tile_h)) =
        background_layer_size(computed, layer_idx, area_w, area_h, intrinsic, ctx)
    else {
        diagnostics.unresolved_images += 1;
        return;
    };
    if tile_w <= 0.0 || tile_h <= 0.0 {
        return;
    }
    let Some((pos_x, pos_y)) =
        background_layer_position(computed, layer_idx, area_w, area_h, tile_w, tile_h, ctx)
    else {
        diagnostics.unresolved_images += 1;
        return;
    };
    let Some(clip_area) = clip_box.raster() else {
        diagnostics.invalid_rects += 1;
        return;
    };
    if clip_area.x1 <= clip_area.x0 || clip_area.y1 <= clip_area.y0 {
        return;
    }
    // Spec: CSS Backgrounds and Borders 3 §3.7 — positions and repeated tiles
    // are measured from the background positioning area's own top-left corner.
    let (tile_origin_x, tile_origin_y) = (pos_area.x0, pos_area.y0);
    let tile = Rect {
        x0: (tile_origin_x + pos_x) as f32,
        y0: (tile_origin_y + pos_y) as f32,
        x1: (tile_origin_x + pos_x + tile_w) as f32,
        y1: (tile_origin_y + pos_y + tile_h) as f32,
    };
    if !tile.x0.is_finite() || !tile.y0.is_finite() || tile.x1 <= tile.x0 || tile.y1 <= tile.y0 {
        diagnostics.invalid_rects += 1;
        return;
    }
    let image_tile = crate::display::ImageTile {
        rect: tile,
        image: std::sync::Arc::clone(image),
    };
    let start = items.len();
    match (repeat_x, repeat_y) {
        (true, true) => {
            diagnostics.image_items += 1;
            items.push(DisplayItem {
                node: slot,
                kind: DisplayItemKind::RepeatedImage {
                    rect: clip_area,
                    tile: image_tile,
                },
                transform: TransformNodeId::ROOT,
                clip: None,
                effect: EffectNodeId::ROOT,
                scroll: ScrollNodeId::ROOT,
            });
        }
        (true, false) => {
            let strip = Rect {
                x0: clip_area.x0,
                y0: tile.y0.max(clip_area.y0),
                x1: clip_area.x1,
                y1: tile.y1.min(clip_area.y1),
            };
            if strip.y1 <= strip.y0 {
                return;
            }
            diagnostics.image_items += 1;
            items.push(DisplayItem {
                node: slot,
                kind: DisplayItemKind::RepeatedImage {
                    rect: strip,
                    tile: image_tile,
                },
                transform: TransformNodeId::ROOT,
                clip: None,
                effect: EffectNodeId::ROOT,
                scroll: ScrollNodeId::ROOT,
            });
        }
        (false, true) => {
            let strip = Rect {
                x0: tile.x0.max(clip_area.x0),
                y0: clip_area.y0,
                x1: tile.x1.min(clip_area.x1),
                y1: clip_area.y1,
            };
            if strip.x1 <= strip.x0 {
                return;
            }
            diagnostics.image_items += 1;
            items.push(DisplayItem {
                node: slot,
                kind: DisplayItemKind::RepeatedImage {
                    rect: strip,
                    tile: image_tile,
                },
                transform: TransformNodeId::ROOT,
                clip: None,
                effect: EffectNodeId::ROOT,
                scroll: ScrollNodeId::ROOT,
            });
        }
        (false, false) => {
            diagnostics.image_items += 1;
            items.push(DisplayItem {
                node: slot,
                kind: DisplayItemKind::Image(image_tile),
                transform: TransformNodeId::ROOT,
                clip: None,
                effect: EffectNodeId::ROOT,
                scroll: ScrollNodeId::ROOT,
            });
        }
    }
    if items.len() > start {
        let overflows = !repeat_x
            && !repeat_y
            && (tile.x0 < clip_area.x0
                || tile.y0 < clip_area.y0
                || tile.x1 > clip_area.x1
                || tile.y1 > clip_area.y1);
        if !clip_corners.is_zero() || overflows || clip_box != pos_area {
            clips.push(ItemClip {
                shape: clip_shape_for_corners(clip_area, clip_corners),
                items: start..items.len(),
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_gradient_layers(
    box_rect: BoxRect,
    corners: Corners,
    clip_rect: BoxRect,
    clip_corners: Corners,
    layers: Vec<gradient::ResolvedGradient>,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    clips: &mut Vec<ItemClip>,
    items: &mut Vec<DisplayItem>,
) {
    let Some(area) = box_rect.raster() else {
        diagnostics.invalid_rects += 1;
        return;
    };
    let start = items.len();
    let shape_path = if corners.is_zero() {
        None
    } else {
        let mut builder = PathBuilder::new();
        if rounded_rect_path(&mut builder, box_rect, corners, true).is_err() {
            diagnostics.invalid_rects += 1;
            return;
        }
        Some(builder.finish())
    };
    let rect_path = || -> Option<Path> {
        let mut builder = PathBuilder::new();
        builder.move_to(area.x0, area.y0).ok()?;
        builder.line_to(area.x1, area.y0).ok()?;
        builder.line_to(area.x1, area.y1).ok()?;
        builder.line_to(area.x0, area.y1).ok()?;
        builder.close();
        Some(builder.finish())
    };
    for layer in layers {
        match layer {
            gradient::ResolvedGradient::TwoStopLinear(linear) if corners.is_zero() => {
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
            other => {
                let Some(path) = shape_path.clone().or_else(rect_path) else {
                    diagnostics.invalid_rects += 1;
                    return;
                };
                let (kind, stops, repeating, space) = match other {
                    gradient::ResolvedGradient::TwoStopLinear(linear) => (
                        ae_raster::GradientKind::Linear {
                            x0: linear.x0,
                            y0: linear.y0,
                            x1: linear.x1,
                            y1: linear.y1,
                        },
                        vec![
                            ae_raster::GradientStop {
                                offset: linear.start_pos,
                                color: linear.start_color,
                            },
                            ae_raster::GradientStop {
                                offset: linear.end_pos,
                                color: linear.end_color,
                            },
                        ],
                        false,
                        match linear.interpolation {
                            ae_raster::ColorSpace::Srgb => ae_raster::GradientSpace::Srgb,
                            ae_raster::ColorSpace::LinearSrgb
                            | ae_raster::ColorSpace::DisplayP3 => {
                                ae_raster::GradientSpace::LinearSrgb
                            }
                        },
                    ),
                    gradient::ResolvedGradient::Multi {
                        kind,
                        stops,
                        repeating,
                        space,
                    } => (kind, stops, repeating, space),
                };
                diagnostics.image_items += 1;
                items.push(DisplayItem {
                    node: slot,
                    kind: DisplayItemKind::FillGradient {
                        path,
                        fill_rule: FillRule::NonZero,
                        kind,
                        stops,
                        repeating,
                        space,
                    },
                    transform: TransformNodeId::ROOT,
                    clip: None,
                    effect: EffectNodeId::ROOT,
                    scroll: ScrollNodeId::ROOT,
                });
            }
        }
    }
    // Spec: CSS Backgrounds and Borders 3 §3.8 — a layer paints inside its
    // background painting area (`background-clip`), which defaults to the
    // border box and can be the padding or content box. A shape that already
    // follows the painting area needs no second clip.
    if items.len() > start
        && (box_rect != clip_rect || clip_corners != corners)
        && let Some(clip_area) = clip_rect.raster()
    {
        clips.push(ItemClip {
            shape: clip_shape_for_corners(clip_area, clip_corners),
            items: start..items.len(),
        });
    }
}

fn gradient_box_supported_inner(computed: &ComputedStyle, allow_text_clip: bool) -> bool {
    let box_kw_ok = |prop: &str, allowed: &[&str]| match computed.get(prop) {
        None => true,
        Some(PropertyValue::Keyword(kw)) => allowed.iter().any(|a| kw.eq_ignore_ascii_case(a)),
        Some(PropertyValue::Tokens(tokens)) => tokens.iter().all(|t| match t {
            ComponentValue::PreservedToken(Token::Whitespace | Token::Comma) => true,
            ComponentValue::PreservedToken(Token::Ident(kw)) => {
                allowed.iter().any(|a| kw.eq_ignore_ascii_case(a))
            }
            _ => false,
        }),
        Some(_) => false,
    };
    let clip_allowed: &[&str] = if allow_text_clip {
        &["border-box", "padding-box", "content-box", "text"]
    } else {
        &["border-box", "padding-box", "content-box"]
    };
    if !box_kw_ok("background-clip", clip_allowed)
        || !box_kw_ok(
            "background-origin",
            &["padding-box", "border-box", "content-box"],
        )
    {
        return false;
    }
    if !box_kw_ok(
        "background-repeat",
        &["repeat", "no-repeat", "repeat-x", "repeat-y"],
    ) {
        return false;
    }
    let size_or_pos_full = |prop: &str, allowed_kw: &[&str]| match computed.get(prop) {
        None => true,
        Some(PropertyValue::Keyword(kw)) => allowed_kw.iter().any(|a| kw.eq_ignore_ascii_case(a)),
        Some(PropertyValue::Percentage(value)) => {
            prop == "background-position"
                && (*value == 0.0 || (*value - 50.0).abs() <= f64::EPSILON)
                || prop == "background-size" && (*value - 100.0).abs() <= f64::EPSILON
        }
        Some(PropertyValue::Number(value)) => *value == 0.0,
        Some(PropertyValue::Tokens(tokens)) => tokens.iter().all(|t| match t {
            ComponentValue::PreservedToken(Token::Whitespace | Token::Comma) => true,
            ComponentValue::PreservedToken(Token::Ident(kw)) => {
                allowed_kw.iter().any(|a| kw.eq_ignore_ascii_case(a))
            }
            ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
                prop == "background-position"
                    && (*value == 0.0 || (*value - 50.0).abs() <= f64::EPSILON)
                    || prop == "background-size" && (*value - 100.0).abs() <= f64::EPSILON
            }
            ComponentValue::PreservedToken(Token::Number { value, .. }) => *value == 0.0,
            _ => false,
        }),
        Some(_) => false,
    };
    size_or_pos_full("background-size", &["auto", "cover", "contain"])
        && size_or_pos_full(
            "background-position",
            &["center", "top", "bottom", "left", "right"],
        )
}

/// Paints a `background-color` modulated by a gradient `mask-image` when
/// CSS Masking 1 §7.4 applies. Returns `true` when a gradient mask handled
/// (or skipped as unsupported) painting so solid unmasked fallback does not run.
#[allow(clippy::too_many_arguments)]
fn emit_gradient_masked_background(
    rect: BoxRect,
    corners: Corners,
    computed: &ComputedStyle,
    base: LinearColor,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    clips: &mut Vec<ItemClip>,
    items: &mut Vec<DisplayItem>,
) -> bool {
    let gradient::BackgroundGradients::Layers(mut layers) =
        gradient::resolve_mask_gradients(computed, rect)
    else {
        return false;
    };
    if layers.len() != 1 {
        return false;
    }
    let luminance_mode = matches!(
        computed.get("mask-mode"),
        Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("luminance")
    );
    let mask_alpha = |stop: LinearColor| -> f32 {
        let factor = if luminance_mode {
            let luma = (0.2126 * stop.r + 0.7152 * stop.g + 0.0722 * stop.b).clamp(0.0, 1.0);
            luma * stop.a
        } else {
            stop.a
        };
        (base.a * factor).clamp(0.0, 1.0)
    };
    let tint = |stop: LinearColor| -> Option<LinearColor> {
        LinearColor::new(base.r, base.g, base.b, mask_alpha(stop)).ok()
    };
    for layer in &mut layers {
        match layer {
            gradient::ResolvedGradient::TwoStopLinear(linear) => {
                let (Some(start), Some(end)) = (tint(linear.start_color), tint(linear.end_color))
                else {
                    return false;
                };
                linear.start_color = start;
                linear.end_color = end;
            }
            gradient::ResolvedGradient::Multi { stops, .. } => {
                for stop in stops {
                    let Some(color) = tint(stop.color) else {
                        return false;
                    };
                    stop.color = color;
                }
            }
        }
    }
    emit_gradient_layers(
        rect,
        corners,
        rect,
        corners,
        layers,
        slot,
        diagnostics,
        clips,
        items,
    );
    true
}

/// First `url()` reference in CSS `mask-image` / `-webkit-mask-image` / `mask` / `-webkit-mask`.
///
/// Spec: CSS Masking Module Level 1 §5.1.
fn mask_image_url(computed: &ComputedStyle) -> Option<String> {
    for property in ["mask-image", "-webkit-mask-image", "mask", "-webkit-mask"] {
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

/// Parsed position, size, and repeat tokens from a single layer of CSS
/// `mask` / `-webkit-mask` shorthand.
///
/// Spec: CSS Masking Module Level 1 §7.9 (`<mask-layer>`).
struct MaskShorthandLayer<'a> {
    position: Vec<&'a ComponentValue>,
    size: Vec<&'a ComponentValue>,
    repeat: Vec<&'a ComponentValue>,
}

fn parse_mask_shorthand_layer(computed: &ComputedStyle) -> Option<MaskShorthandLayer<'_>> {
    let tokens =
        ["mask", "-webkit-mask"]
            .into_iter()
            .find_map(|prop| match computed.get(prop) {
                Some(PropertyValue::Tokens(tokens)) => Some(tokens.as_slice()),
                _ => None,
            })?;
    let parts = split_top_level_commas(tokens);
    let layer = parts.first().copied().unwrap_or(tokens);
    let mut position = Vec::new();
    let mut size = Vec::new();
    let mut repeat = Vec::new();
    let mut in_size = false;
    for comp in layer {
        match comp {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Delim('/')) => {
                in_size = true;
            }
            ComponentValue::PreservedToken(Token::Url(_)) => {
                in_size = false;
            }
            ComponentValue::Function { name, .. } if gradient::is_image_function(name) => {
                in_size = false;
            }
            ComponentValue::PreservedToken(Token::Ident(kw)) => {
                let lower = kw.to_ascii_lowercase();
                match lower.as_str() {
                    "repeat" | "no-repeat" | "repeat-x" | "repeat-y" | "space" | "round" => {
                        in_size = false;
                        repeat.push(comp);
                    }
                    "cover" | "contain" | "auto" if in_size => {
                        size.push(comp);
                    }
                    "left" | "right" | "top" | "bottom" | "center" => {
                        in_size = false;
                        position.push(comp);
                    }
                    _ => {
                        in_size = false;
                    }
                }
            }
            other => {
                if in_size {
                    size.push(other);
                    if size.len() >= 2 {
                        in_size = false;
                    }
                } else {
                    position.push(other);
                }
            }
        }
    }
    Some(MaskShorthandLayer {
        position,
        size,
        repeat,
    })
}

fn mask_size_from_comps(
    comps: &[&ComponentValue],
    area_w: f64,
    area_h: f64,
    img_w: f64,
    img_h: f64,
    ctx: &ValueContext,
) -> Option<(f64, f64)> {
    let parse_axis = |comp: &ComponentValue, basis: f64| -> Option<Option<f64>> {
        if let ComponentValue::PreservedToken(Token::Ident(kw)) = comp
            && kw.eq_ignore_ascii_case("auto")
        {
            return Some(None);
        }
        resolve_bg_len_pct(comp, basis, ctx).map(|px| Some(px.max(0.0)))
    };
    match comps {
        [] => Some((img_w, img_h)),
        [ComponentValue::PreservedToken(Token::Ident(kw))] => {
            if kw.eq_ignore_ascii_case("auto") {
                Some((img_w, img_h))
            } else if kw.eq_ignore_ascii_case("cover") {
                let scale = (area_w / img_w).max(area_h / img_h);
                Some((img_w * scale, img_h * scale))
            } else if kw.eq_ignore_ascii_case("contain") {
                let scale = (area_w / img_w).min(area_h / img_h);
                Some((img_w * scale, img_h * scale))
            } else {
                None
            }
        }
        [single] => match parse_axis(single, area_w)? {
            None => Some((img_w, img_h)),
            Some(w) => Some((w, (w * img_h / img_w).max(0.0))),
        },
        [first, second] => match (parse_axis(first, area_w)?, parse_axis(second, area_h)?) {
            (None, None) => Some((img_w, img_h)),
            (Some(w), None) => Some((w, (w * img_h / img_w).max(0.0))),
            (None, Some(h)) => Some(((h * img_w / img_h).max(0.0), h)),
            (Some(w), Some(h)) => Some((w, h)),
        },
        _ => None,
    }
}

fn mask_position_from_comps(
    comps: &[&ComponentValue],
    area_w: f64,
    area_h: f64,
    tile_w: f64,
    tile_h: f64,
    ctx: &ValueContext,
) -> Option<(f64, f64)> {
    let pct_pos = |pct: f64, area: f64, tile: f64| (area - tile) * pct / 100.0;
    let len_or_pct = |cv: &ComponentValue, area: f64, tile: f64| -> Option<f64> {
        match cv {
            ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
                Some(pct_pos(*value, area, tile))
            }
            ComponentValue::PreservedToken(Token::Number { value, .. }) if *value == 0.0 => {
                Some(0.0)
            }
            other => {
                let lp = LengthPercentage::parse(std::slice::from_ref(other)).ok()?;
                match lp {
                    LengthPercentage::Percentage(p) => Some(pct_pos(p, area, tile)),
                    _ => resolve_bg_len_pct(other, area - tile, ctx),
                }
            }
        }
    };
    let resolve_kw_x = |kw: &str| -> Option<f64> {
        if kw.eq_ignore_ascii_case("left") {
            Some(0.0)
        } else if kw.eq_ignore_ascii_case("center") {
            Some(pct_pos(50.0, area_w, tile_w))
        } else if kw.eq_ignore_ascii_case("right") {
            Some(area_w - tile_w)
        } else {
            None
        }
    };
    let resolve_kw_y = |kw: &str| -> Option<f64> {
        if kw.eq_ignore_ascii_case("top") {
            Some(0.0)
        } else if kw.eq_ignore_ascii_case("center") {
            Some(pct_pos(50.0, area_h, tile_h))
        } else if kw.eq_ignore_ascii_case("bottom") {
            Some(area_h - tile_h)
        } else {
            None
        }
    };
    match comps {
        [] => Some((0.0, 0.0)),
        [single] => {
            if let ComponentValue::PreservedToken(Token::Ident(kw)) = single {
                if let Some(x) = resolve_kw_x(kw) {
                    return Some((x, pct_pos(50.0, area_h, tile_h)));
                }
                if let Some(y) = resolve_kw_y(kw) {
                    return Some((pct_pos(50.0, area_w, tile_w), y));
                }
                return None;
            }
            Some((
                len_or_pct(single, area_w, tile_w)?,
                pct_pos(50.0, area_h, tile_h),
            ))
        }
        [a, b] => {
            if let (
                ComponentValue::PreservedToken(Token::Ident(ka)),
                ComponentValue::PreservedToken(Token::Ident(kb)),
            ) = (a, b)
            {
                if let (Some(x), Some(y)) = (resolve_kw_x(ka), resolve_kw_y(kb)) {
                    return Some((x, y));
                }
                if let (Some(y), Some(x)) = (resolve_kw_y(ka), resolve_kw_x(kb)) {
                    return Some((x, y));
                }
                return None;
            }
            let x = match a {
                ComponentValue::PreservedToken(Token::Ident(kw)) => resolve_kw_x(kw)?,
                other => len_or_pct(other, area_w, tile_w)?,
            };
            let y = match b {
                ComponentValue::PreservedToken(Token::Ident(kw)) => resolve_kw_y(kw)?,
                other => len_or_pct(other, area_h, tile_h)?,
            };
            Some((x, y))
        }
        _ => None,
    }
}

fn mask_repeat_from_comps(comps: &[&ComponentValue]) -> Option<(bool, bool)> {
    let parse_kw = |kw: &str| -> Option<(bool, bool)> {
        match kw.to_ascii_lowercase().as_str() {
            "repeat" | "space" | "round" => Some((true, true)),
            "no-repeat" => Some((false, false)),
            "repeat-x" => Some((true, false)),
            "repeat-y" => Some((false, true)),
            _ => None,
        }
    };
    let parse_axis = |kw: &str| -> Option<bool> {
        match kw.to_ascii_lowercase().as_str() {
            "repeat" | "space" | "round" => Some(true),
            "no-repeat" => Some(false),
            _ => None,
        }
    };
    let idents: Vec<&str> = comps
        .iter()
        .filter_map(|t| match t {
            ComponentValue::PreservedToken(Token::Ident(s)) => Some(s.as_str()),
            _ => None,
        })
        .collect();
    match idents.as_slice() {
        [] => Some((true, true)),
        [single] => parse_kw(single),
        [rx, ry] => Some((parse_axis(rx)?, parse_axis(ry)?)),
        _ => None,
    }
}

fn resolve_mask_placement(
    computed: &ComputedStyle,
    rect: BoxRect,
    img_w: f64,
    img_h: f64,
) -> Option<(f64, f64, f64, f64, bool, bool)> {
    let shorthand = parse_mask_shorthand_layer(computed);
    let has_size_longhand =
        computed.get("mask-size").is_some() || computed.get("-webkit-mask-size").is_some();
    let has_pos_longhand =
        computed.get("mask-position").is_some() || computed.get("-webkit-mask-position").is_some();
    let has_repeat_longhand =
        computed.get("mask-repeat").is_some() || computed.get("-webkit-mask-repeat").is_some();
    let has_shorthand_layout = shorthand
        .as_ref()
        .is_some_and(|s| !s.size.is_empty() || !s.position.is_empty() || !s.repeat.is_empty());
    if !has_size_longhand && !has_pos_longhand && !has_repeat_longhand && !has_shorthand_layout {
        return None;
    }
    let ctx = gradient::gradient_value_context(computed);
    let area_w = rect.width();
    let area_h = rect.height();
    let (tile_w, tile_h) = if let Some(prop) = ["mask-size", "-webkit-mask-size"]
        .into_iter()
        .find(|p| computed.get(p).is_some())
    {
        match computed.get(prop) {
            Some(PropertyValue::Keyword(kw)) => {
                let cv = ComponentValue::PreservedToken(Token::Ident(kw.clone()));
                mask_size_from_comps(&[&cv], area_w, area_h, img_w, img_h, &ctx)
                    .unwrap_or((area_w, area_h))
            }
            Some(PropertyValue::Tokens(_)) => {
                let slice = property_layer_slice(computed, prop, 0).unwrap_or(&[]);
                let comps: Vec<&ComponentValue> = slice
                    .iter()
                    .filter(|t| !matches!(t, ComponentValue::PreservedToken(Token::Whitespace)))
                    .collect();
                mask_size_from_comps(&comps, area_w, area_h, img_w, img_h, &ctx)
                    .unwrap_or((area_w, area_h))
            }
            _ => (area_w, area_h),
        }
    } else if let Some(ref sh) = shorthand
        && !sh.size.is_empty()
    {
        mask_size_from_comps(&sh.size, area_w, area_h, img_w, img_h, &ctx)
            .unwrap_or((area_w, area_h))
    } else {
        (img_w, img_h)
    };
    let (pos_x, pos_y) = if let Some(prop) = ["mask-position", "-webkit-mask-position"]
        .into_iter()
        .find(|p| computed.get(p).is_some())
    {
        resolve_position_property(
            computed,
            prop,
            0,
            (0.0, 0.0),
            area_w,
            area_h,
            tile_w,
            tile_h,
            &ctx,
        )
        .unwrap_or((0.0, 0.0))
    } else if let Some(ref sh) = shorthand
        && !sh.position.is_empty()
    {
        mask_position_from_comps(&sh.position, area_w, area_h, tile_w, tile_h, &ctx)
            .unwrap_or((0.0, 0.0))
    } else {
        (0.0, 0.0)
    };
    let (repeat_x, repeat_y) = if let Some(prop) = ["mask-repeat", "-webkit-mask-repeat"]
        .into_iter()
        .find(|p| computed.get(p).is_some())
    {
        match computed.get(prop) {
            Some(PropertyValue::Keyword(kw)) => {
                let cv = ComponentValue::PreservedToken(Token::Ident(kw.clone()));
                mask_repeat_from_comps(&[&cv]).unwrap_or((true, true))
            }
            Some(PropertyValue::Tokens(_)) => {
                let slice = property_layer_slice(computed, prop, 0).unwrap_or(&[]);
                let comps: Vec<&ComponentValue> = slice
                    .iter()
                    .filter(|t| !matches!(t, ComponentValue::PreservedToken(Token::Whitespace)))
                    .collect();
                mask_repeat_from_comps(&comps).unwrap_or((true, true))
            }
            _ => (true, true),
        }
    } else if let Some(ref sh) = shorthand
        && !sh.repeat.is_empty()
    {
        mask_repeat_from_comps(&sh.repeat).unwrap_or((true, true))
    } else {
        (true, true)
    };
    Some((tile_w, tile_h, pos_x, pos_y, repeat_x, repeat_y))
}

/// Paints a masked `background-color` by modulating the resolved mask image's
/// alpha (or luminance when `mask-mode: luminance`) with the background color,
/// honoring `mask-size`, `mask-position`, `mask-repeat`, and `mask` shorthand.
///
/// Spec: CSS Masking Module Level 1 §§5, 7.4–7.9.
#[allow(clippy::too_many_arguments)]
fn emit_masked_background(
    rect: BoxRect,
    computed: &ComputedStyle,
    rgba: Rgba,
    mask_url: &str,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) -> bool {
    let Some(store) = images else {
        return false;
    };
    let Some(resolve) = store.resolve_url.as_ref() else {
        return false;
    };
    let Some(key) = resolve(mask_url) else {
        return false;
    };
    let Some(mask) = store.by_url.get(&key) else {
        return false;
    };
    if mask.width == 0 || mask.height == 0 {
        return false;
    }
    let Some(area) = rect.raster() else {
        diagnostics.invalid_rects += 1;
        return true;
    };
    let luminance_mode = matches!(
        computed.get("mask-mode"),
        Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("luminance")
    );
    let r = (rgba.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (rgba.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (rgba.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    let base_alpha = f64::from(rgba.a.clamp(0.0, 1.0));
    let mut pixels = Vec::with_capacity(mask.pixels.len());
    for px in mask.pixels.as_chunks::<4>().0 {
        let mask_factor = if luminance_mode {
            let a = f64::from(px[3]) / 255.0;
            let luma =
                (0.2126 * f64::from(px[0]) + 0.7152 * f64::from(px[1]) + 0.0722 * f64::from(px[2]))
                    / 255.0;
            luma * a
        } else {
            f64::from(px[3]) / 255.0
        };
        let out_a = ((base_alpha * mask_factor).clamp(0.0, 1.0) * 255.0).round() as u8;
        pixels.extend_from_slice(&[r, g, b, out_a]);
    }
    let Ok(tinted) = ae_raster::Image::new(mask.width, mask.height, pixels) else {
        return false;
    };
    let tinted = std::sync::Arc::new(tinted);
    if let Some((tile_w, tile_h, pos_x, pos_y, repeat_x, repeat_y)) = resolve_mask_placement(
        computed,
        rect,
        f64::from(mask.width),
        f64::from(mask.height),
    ) {
        const MAX_MASK_TILES: u32 = 256;
        let origin_x = rect.x0 + pos_x;
        let origin_y = rect.y0 + pos_y;
        if !(tile_w.is_finite()
            && tile_h.is_finite()
            && tile_w > 0.0
            && tile_h > 0.0
            && origin_x.is_finite()
            && origin_y.is_finite())
        {
            return true;
        }
        let start_x = if repeat_x {
            let rem = (origin_x - rect.x0).rem_euclid(tile_w);
            if !rem.is_finite() {
                return true;
            }
            if rem == 0.0 {
                rect.x0
            } else {
                rect.x0 + rem - tile_w
            }
        } else {
            origin_x
        };
        let start_y = if repeat_y {
            let rem = (origin_y - rect.y0).rem_euclid(tile_h);
            if !rem.is_finite() {
                return true;
            }
            if rem == 0.0 {
                rect.y0
            } else {
                rect.y0 + rem - tile_h
            }
        } else {
            origin_y
        };
        let mut emitted = 0_u32;
        let max_rows = if repeat_y { MAX_MASK_TILES } else { 1 };
        let max_cols = if repeat_x { MAX_MASK_TILES } else { 1 };
        'rows: for row in 0..max_rows {
            let y = start_y + f64::from(row) * tile_h;
            if repeat_y && y >= rect.y1 {
                break;
            }
            for col in 0..max_cols {
                if emitted >= MAX_MASK_TILES {
                    break 'rows;
                }
                let x = start_x + f64::from(col) * tile_w;
                if repeat_x && x >= rect.x1 {
                    break;
                }
                let tile_box = BoxRect {
                    x0: x,
                    y0: y,
                    x1: x + tile_w,
                    y1: y + tile_h,
                };
                if tile_box.x1 > rect.x0
                    && tile_box.x0 < rect.x1
                    && tile_box.y1 > rect.y0
                    && tile_box.y0 < rect.y1
                    && let Some(tile_rect) = tile_box.raster()
                {
                    diagnostics.image_items += 1;
                    items.push(DisplayItem {
                        node: slot,
                        kind: DisplayItemKind::Image(crate::display::ImageTile {
                            rect: tile_rect,
                            image: std::sync::Arc::clone(&tinted),
                        }),
                        transform: crate::properties::TransformNodeId::ROOT,
                        clip: None,
                        effect: crate::properties::EffectNodeId::ROOT,
                        scroll: crate::properties::ScrollNodeId::ROOT,
                    });
                    emitted += 1;
                }
            }
        }
        return true;
    }
    diagnostics.image_items += 1;
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::Image(crate::display::ImageTile {
            rect: area,
            image: tinted,
        }),
        transform: crate::properties::TransformNodeId::ROOT,
        clip: None,
        effect: crate::properties::EffectNodeId::ROOT,
        scroll: crate::properties::ScrollNodeId::ROOT,
    });
    true
}

const MAX_MASKED_GRAD_DIM: f64 = 1024.0;

/// Paints a CSS gradient background modulated by a `mask-image: url(...)`
/// (honoring `mask-size`, `mask-position`, `mask-repeat`, and `mask-mode`).
///
/// Spec: CSS Masking Module Level 1 §§5, 7.4–7.9.
#[allow(clippy::too_many_arguments)]
fn emit_masked_gradient_layer(
    grad_box: BoxRect,
    corners: Corners,
    computed: &ComputedStyle,
    resolved: gradient::ResolvedGradient,
    mask_url: &str,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) -> bool {
    let Some(store) = images else {
        return false;
    };
    let Some(resolve) = store.resolve_url.as_ref() else {
        return false;
    };
    let Some(key) = resolve(mask_url) else {
        return false;
    };
    let Some(mask) = store.by_url.get(&key) else {
        return false;
    };
    if mask.width == 0 || mask.height == 0 {
        return false;
    }
    let Some(area) = grad_box.raster() else {
        diagnostics.invalid_rects += 1;
        return true;
    };
    let grad_w = grad_box.x1 - grad_box.x0;
    let grad_h = grad_box.y1 - grad_box.y0;
    if !(grad_w.is_finite() && grad_h.is_finite() && grad_w > 0.0 && grad_h > 0.0) {
        return true;
    }
    let scale = (MAX_MASKED_GRAD_DIM / grad_w.max(grad_h)).min(1.0);
    let rw = (grad_w * scale).round().clamp(1.0, MAX_MASKED_GRAD_DIM) as u32;
    let rh = (grad_h * scale).round().clamp(1.0, MAX_MASKED_GRAD_DIM) as u32;
    let sx = f64::from(rw) / grad_w;
    let sy = f64::from(rh) / grad_h;
    let Some(cmd) = local_gradient_command(grad_box, corners, resolved, rw, rh, sx, sy) else {
        return false;
    };
    let Ok(scene) = ae_raster::DisplayScene::new(rw, rh, LinearColor::TRANSPARENT, vec![cmd])
    else {
        return false;
    };
    let Ok(rasterized) = ae_raster::CpuRasterizer::new().rasterize(&scene) else {
        return false;
    };
    let placement = resolve_mask_placement(
        computed,
        grad_box,
        f64::from(mask.width),
        f64::from(mask.height),
    );
    let luminance_mode = matches!(
        computed.get("mask-mode"),
        Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("luminance")
    );
    let mut pixels = rasterized.pixels;
    let mask_w = mask.width as usize;
    let mask_h = mask.height as usize;
    for py in 0..rh as usize {
        let by = (py as f64 + 0.5) / sy;
        for px in 0..rw as usize {
            let bx = (px as f64 + 0.5) / sx;
            let factor = sample_mask_factor(
                &mask.pixels,
                mask_w,
                mask_h,
                bx,
                by,
                grad_w,
                grad_h,
                placement,
                luminance_mode,
            );
            let idx = (py * rw as usize + px) * 4;
            if let Some(alpha) = pixels.get_mut(idx + 3) {
                *alpha = (f64::from(*alpha) * factor).clamp(0.0, 255.0).round() as u8;
            }
        }
    }
    let Ok(image) = ae_raster::Image::new(rw, rh, pixels) else {
        return false;
    };
    diagnostics.image_items += 1;
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::Image(crate::display::ImageTile {
            rect: area,
            image: std::sync::Arc::new(image),
        }),
        transform: crate::properties::TransformNodeId::ROOT,
        clip: None,
        effect: crate::properties::EffectNodeId::ROOT,
        scroll: crate::properties::ScrollNodeId::ROOT,
    });
    true
}

fn local_gradient_command(
    grad_box: BoxRect,
    corners: Corners,
    resolved: gradient::ResolvedGradient,
    rw: u32,
    rh: u32,
    sx: f64,
    sy: f64,
) -> Option<ae_raster::DisplayCommand> {
    let local_box = BoxRect {
        x0: 0.0,
        y0: 0.0,
        x1: f64::from(rw),
        y1: f64::from(rh),
    };
    let scaled_corners = Corners {
        top_left: Radius {
            x: corners.top_left.x * sx,
            y: corners.top_left.y * sy,
        },
        top_right: Radius {
            x: corners.top_right.x * sx,
            y: corners.top_right.y * sy,
        },
        bottom_right: Radius {
            x: corners.bottom_right.x * sx,
            y: corners.bottom_right.y * sy,
        },
        bottom_left: Radius {
            x: corners.bottom_left.x * sx,
            y: corners.bottom_left.y * sy,
        },
    };
    let mut builder = PathBuilder::new();
    if scaled_corners.is_zero() {
        builder.move_to(0.0, 0.0).ok()?;
        builder.line_to(rw as f32, 0.0).ok()?;
        builder.line_to(rw as f32, rh as f32).ok()?;
        builder.line_to(0.0, rh as f32).ok()?;
        builder.close();
    } else {
        rounded_rect_path(&mut builder, local_box, scaled_corners, true).ok()?;
    }
    let path = builder.finish();
    let (raw_kind, stops, repeating, space) = match resolved {
        gradient::ResolvedGradient::TwoStopLinear(linear) => (
            ae_raster::GradientKind::Linear {
                x0: linear.x0,
                y0: linear.y0,
                x1: linear.x1,
                y1: linear.y1,
            },
            vec![
                ae_raster::GradientStop {
                    offset: linear.start_pos,
                    color: linear.start_color,
                },
                ae_raster::GradientStop {
                    offset: linear.end_pos,
                    color: linear.end_color,
                },
            ],
            false,
            match linear.interpolation {
                ae_raster::ColorSpace::Srgb => ae_raster::GradientSpace::Srgb,
                ae_raster::ColorSpace::LinearSrgb | ae_raster::ColorSpace::DisplayP3 => {
                    ae_raster::GradientSpace::LinearSrgb
                }
            },
        ),
        gradient::ResolvedGradient::Multi {
            kind,
            stops,
            repeating,
            space,
        } => (kind, stops, repeating, space),
    };
    let map_x = |x: f32| ((f64::from(x) - grad_box.x0) * sx) as f32;
    let map_y = |y: f32| ((f64::from(y) - grad_box.y0) * sy) as f32;
    let kind = match raw_kind {
        ae_raster::GradientKind::Linear { x0, y0, x1, y1 } => ae_raster::GradientKind::Linear {
            x0: map_x(x0),
            y0: map_y(y0),
            x1: map_x(x1),
            y1: map_y(y1),
        },
        ae_raster::GradientKind::Radial { cx, cy, rx, ry } => ae_raster::GradientKind::Radial {
            cx: map_x(cx),
            cy: map_y(cy),
            rx: (f64::from(rx) * sx) as f32,
            ry: (f64::from(ry) * sy) as f32,
        },
        ae_raster::GradientKind::Conic { cx, cy, angle_rad } => ae_raster::GradientKind::Conic {
            cx: map_x(cx),
            cy: map_y(cy),
            angle_rad,
        },
    };
    Some(ae_raster::DisplayCommand::FillGradient {
        path,
        fill_rule: FillRule::NonZero,
        kind,
        stops,
        repeating,
        space,
        clip: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn sample_mask_factor(
    pixels: &[u8],
    mask_w: usize,
    mask_h: usize,
    bx: f64,
    by: f64,
    grad_w: f64,
    grad_h: f64,
    placement: Option<(f64, f64, f64, f64, bool, bool)>,
    luminance_mode: bool,
) -> f64 {
    let (u, v) = if let Some((tile_w, tile_h, pos_x, pos_y, repeat_x, repeat_y)) = placement {
        if !(tile_w.is_finite() && tile_h.is_finite() && tile_w > 0.0 && tile_h > 0.0) {
            return 0.0;
        }
        let tx = bx - pos_x;
        let ty = by - pos_y;
        let u = if repeat_x {
            tx.rem_euclid(tile_w) / tile_w
        } else if tx < 0.0 || tx >= tile_w {
            return 0.0;
        } else {
            tx / tile_w
        };
        let v = if repeat_y {
            ty.rem_euclid(tile_h) / tile_h
        } else if ty < 0.0 || ty >= tile_h {
            return 0.0;
        } else {
            ty / tile_h
        };
        (u, v)
    } else {
        (bx / grad_w, by / grad_h)
    };
    if !(u.is_finite() && v.is_finite()) {
        return 0.0;
    }
    let mx = (u * mask_w as f64).floor().clamp(0.0, (mask_w - 1) as f64) as usize;
    let my = (v * mask_h as f64).floor().clamp(0.0, (mask_h - 1) as f64) as usize;
    let offset = (my * mask_w + mx) * 4;
    let Some(px) = pixels.get(offset..offset + 4) else {
        return 0.0;
    };
    if luminance_mode {
        let a = f64::from(px[3]) / 255.0;
        let luma =
            (0.2126 * f64::from(px[0]) + 0.7152 * f64::from(px[1]) + 0.0722 * f64::from(px[2]))
                / 255.0;
        (luma * a).clamp(0.0, 1.0)
    } else {
        (f64::from(px[3]) / 255.0).clamp(0.0, 1.0)
    }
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

/// Resolves the background painting area and its corner radii from
/// `background-clip` (`border-box`, `padding-box`, or `content-box`).
///
/// Spec: CSS Backgrounds 3 §3.7 (bottom-most layer governs `background-color`)
/// and §5.3 (inner border radii shrink by the border/padding thickness).
fn background_clip_box(
    rect: BoxRect,
    padding_box: BoxRect,
    corners: Corners,
    fragment: &Fragment,
    computed: &ComputedStyle,
) -> Option<(BoxRect, Corners)> {
    let keyword = match computed.get("background-clip") {
        None => return Some((rect, corners)),
        Some(PropertyValue::Keyword(kw)) => kw.as_str(),
        Some(PropertyValue::Tokens(tokens)) => {
            let layers = split_top_level_commas(tokens);
            let bottom = layers.last().copied().unwrap_or(tokens.as_slice());
            let mut idents = bottom.iter().filter_map(|t| match t {
                ComponentValue::PreservedToken(Token::Whitespace) => None,
                ComponentValue::PreservedToken(Token::Ident(s)) => Some(s.as_str()),
                _ => Some(""),
            });
            let kw = idents.next()?;
            if idents.next().is_some() {
                return None;
            }
            kw
        }
        Some(_) => return None,
    };
    if keyword.eq_ignore_ascii_case("border-box") {
        Some((rect, corners))
    } else if keyword.eq_ignore_ascii_case("padding-box") {
        let border_edges = Edges {
            top: fragment.border.top,
            right: fragment.border.right,
            bottom: fragment.border.bottom,
            left: fragment.border.left,
        };
        let pad_corners = if corners.is_zero() || padding_box.is_empty() {
            Corners::default()
        } else {
            shrink_corners_by_edges(corners, border_edges)
                .normalize(padding_box.width(), padding_box.height())
        };
        Some((padding_box, pad_corners))
    } else if keyword.eq_ignore_ascii_case("content-box") {
        let ctx = gradient::gradient_value_context(computed);
        Some(content_box_and_corners(
            rect, corners, fragment, computed, &ctx,
        ))
    } else {
        None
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
    emit_borders_with_sides(
        kind,
        rect,
        corners,
        sides,
        computed,
        slot,
        diagnostics,
        items,
    );
}

#[allow(clippy::too_many_arguments)]
fn emit_borders_with_sides(
    kind: &FragmentKind,
    rect: BoxRect,
    corners: Corners,
    sides: Edges<Option<BorderSide>>,
    computed: &ComputedStyle,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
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
    let widths = Edges {
        top: sides.top.map_or(0.0, |side| side.width),
        right: sides.right.map_or(0.0, |side| side.width),
        bottom: sides.bottom.map_or(0.0, |side| side.width),
        left: sides.left.map_or(0.0, |side| side.width),
    };
    let inner = rect.inset(widths);
    // Spec: CSS Backgrounds 3 §4.4 & §5.2 — when every painted side is solid
    // with the same color there is no color transition at any corner, so the
    // outer border box minus the inner padding-edge box paints the exact ring
    // (including partial or asymmetric sides with border-radius) without
    // diagonal seam antialiasing.
    let present = [sides.top, sides.right, sides.bottom, sides.left];
    if let Some(first) = present.iter().flatten().next()
        && present
            .iter()
            .flatten()
            .all(|border| border.style == BorderStyle::Solid && border.color == first.color)
    {
        push_ring_item(
            Ring {
                outer: rect,
                outer_corners: corners,
                inner,
                inner_corners: shrink_corners_by_edges(corners, widths),
            },
            first.color,
            Count::Border,
            slot,
            diagnostics,
            items,
        );
        return;
    }
    if !corners.is_zero() {
        diagnostics.unsupported_radius_borders += 1;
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
    let ctx = gradient::gradient_value_context(computed);
    let shorthand = computed.get("outline").and_then(|value| {
        if let Ok(shorthand) = border_shorthand(value, current, &ctx) {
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
        .map(|value| width_spec_from_property(value, &ctx))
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
    let Some(offset) = outline_offset(computed, &ctx) else {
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
///
/// Spec: CSS UI 4 §4.4 — `<length>` (negative values are valid; percentages are
/// invalid) and CSS Values 4 §6, §10 (relative lengths and math functions).
fn outline_offset(computed: &ComputedStyle, ctx: &ValueContext) -> Option<f64> {
    let no_percent = ValueContext {
        percentage_basis: None,
        ..*ctx
    };
    let resolve_length = |length: &LengthPercentage| {
        if matches!(length, LengthPercentage::Percentage(_)) {
            return None;
        }
        length.resolve(&no_percent).filter(|px| px.is_finite())
    };
    match computed.get("outline-offset") {
        None => Some(0.0),
        Some(PropertyValue::LengthPercentage(length)) => resolve_length(length),
        Some(PropertyValue::Number(number)) if number.abs() <= EPS => Some(0.0),
        Some(PropertyValue::Tokens(values)) => LengthPercentage::parse(values)
            .ok()
            .and_then(|length| resolve_length(&length)),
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

/// One resolved CSS `box-shadow` layer (CSS Backgrounds 3 §7.1).
#[derive(Debug, Clone, Copy)]
struct BoxShadowSpec {
    inset: bool,
    offset_x: f64,
    offset_y: f64,
    blur: f64,
    spread: f64,
    color: Rgba,
}

/// Maximum aggregate raster pixels allocated for blurred/masked box-shadow tiles
/// per display-list build (shared with `diagnostics.svg_surface_pixels`).
const MAX_BOX_SHADOW_PIXELS: usize = 16 * 1024 * 1024;

/// Parses and resolves `computed.get("box-shadow")` into paintable shadow layers.
///
/// Spec: CSS Backgrounds 3 §7.1. Grammar per comma-separated item:
/// `<color>? && [<length>{2} <length [0,∞]>? <length>?] && inset?`.
fn resolve_box_shadows(computed: &ComputedStyle) -> Vec<BoxShadowSpec> {
    let Some(value) = computed.get("box-shadow") else {
        return Vec::new();
    };
    let tokens = match value {
        PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => return Vec::new(),
        PropertyValue::Tokens(tokens) => tokens,
        _ => return Vec::new(),
    };
    let font_size = computed.font_size_px().unwrap_or(16.0);
    let root_font_size = computed.root_font_size_px.unwrap_or(16.0);
    let ctx = ae_css::ValueContext {
        font_size,
        root_font_size,
        line_height: font_size * 1.2,
        root_line_height: root_font_size * 1.2,
        percentage_basis: None,
        ..ae_css::ValueContext::default()
    };
    let current = computed.current_color();
    let dark = computed.dark_color_scheme;
    let items = ae_css::parser::split_top_level_commas(tokens);
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(spec) = parse_box_shadow_item(item, &ctx, current, dark) else {
            return Vec::new();
        };
        if spec.color.a > 0.0 {
            out.push(spec);
        }
    }
    out
}

fn parse_box_shadow_item(
    tokens: &[ComponentValue],
    ctx: &ae_css::ValueContext,
    current: Rgba,
    dark: bool,
) -> Option<BoxShadowSpec> {
    let groups = value_groups(tokens);
    if groups.is_empty() {
        return None;
    }
    let mut inset = false;
    let mut color: Option<Rgba> = None;
    let mut lengths: Option<Vec<f64>> = None;
    let mut idx = 0;
    while idx < groups.len() {
        let group = groups[idx];
        if let [ComponentValue::PreservedToken(Token::Ident(ident))] = group
            && ident.eq_ignore_ascii_case("inset")
        {
            if inset {
                return None;
            }
            inset = true;
            idx += 1;
            continue;
        }
        if let Some(px) = box_shadow_length_px(group, ctx) {
            if lengths.is_some() {
                return None;
            }
            let mut run = vec![px];
            idx += 1;
            while idx < groups.len() && run.len() < 4 {
                if let Some(next_px) = box_shadow_length_px(groups[idx], ctx) {
                    run.push(next_px);
                    idx += 1;
                } else {
                    break;
                }
            }
            if run.len() < 2 {
                return None;
            }
            lengths = Some(run);
            continue;
        }
        if color.is_none()
            && let Ok(parsed) = parse_color_from_values(group)
        {
            color = Some(parsed.resolve(current, dark));
            idx += 1;
            continue;
        }
        return None;
    }
    let lengths = lengths?;
    let blur = lengths.get(2).copied().unwrap_or(0.0);
    if blur < 0.0 || !blur.is_finite() {
        return None;
    }
    let spread = lengths.get(3).copied().unwrap_or(0.0);
    if !spread.is_finite() {
        return None;
    }
    Some(BoxShadowSpec {
        inset,
        offset_x: lengths[0],
        offset_y: lengths[1],
        blur,
        spread,
        color: color.unwrap_or(current),
    })
}

fn box_shadow_length_px(group: &[ComponentValue], ctx: &ae_css::ValueContext) -> Option<f64> {
    let lp = LengthPercentage::parse(group).ok()?;
    if matches!(lp, LengthPercentage::Percentage(_)) {
        return None;
    }
    lp.resolve(ctx).filter(|px| px.is_finite())
}

fn shrink_corners_by_edges(corners: Corners, edges: Edges<f64>) -> Corners {
    Corners {
        top_left: Radius {
            x: (corners.top_left.x - edges.left).max(0.0),
            y: (corners.top_left.y - edges.top).max(0.0),
        },
        top_right: Radius {
            x: (corners.top_right.x - edges.right).max(0.0),
            y: (corners.top_right.y - edges.top).max(0.0),
        },
        bottom_right: Radius {
            x: (corners.bottom_right.x - edges.right).max(0.0),
            y: (corners.bottom_right.y - edges.bottom).max(0.0),
        },
        bottom_left: Radius {
            x: (corners.bottom_left.x - edges.left).max(0.0),
            y: (corners.bottom_left.y - edges.bottom).max(0.0),
        },
    }
}

/// Adjusts one corner radius axis by outward `spread` per CSS Backgrounds 3 §7.1.
fn spread_corner_axis(r: f64, spread: f64) -> f64 {
    if spread >= 0.0 {
        if r <= EPS {
            0.0
        } else if r >= spread || spread <= EPS {
            r + spread
        } else {
            let ratio = r / spread - 1.0;
            r + spread * (1.0 + ratio * ratio * ratio)
        }
    } else {
        (r + spread).max(0.0)
    }
}

fn spread_outer_corners(corners: Corners, spread: f64) -> Corners {
    let map = |radius: Radius| Radius {
        x: spread_corner_axis(radius.x, spread),
        y: spread_corner_axis(radius.y, spread),
    };
    Corners {
        top_left: map(corners.top_left),
        top_right: map(corners.top_right),
        bottom_right: map(corners.bottom_right),
        bottom_left: map(corners.bottom_left),
    }
}

/// Emits one outer `box-shadow` layer behind the box's background.
///
/// Spec: CSS Backgrounds 3 §7.1–§7.3. An outer box-shadow is clipped out inside
/// the element's border-box as if the border-box were opaque.
fn emit_outer_box_shadow(
    border_box: BoxRect,
    border_corners: Corners,
    shadow: &BoxShadowSpec,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let shadow_rect = BoxRect {
        x0: border_box.x0 + shadow.offset_x - shadow.spread,
        y0: border_box.y0 + shadow.offset_y - shadow.spread,
        x1: border_box.x1 + shadow.offset_x + shadow.spread,
        y1: border_box.y1 + shadow.offset_y + shadow.spread,
    };
    if shadow_rect.is_empty() {
        return;
    }
    let shadow_corners = spread_outer_corners(border_corners, shadow.spread)
        .normalize(shadow_rect.width(), shadow_rect.height());

    if shadow.blur <= 0.05 {
        let Some(color) = linear_color(shadow.color) else {
            return;
        };
        let disjoint = border_box.is_empty()
            || shadow_rect.x1 <= border_box.x0 + EPS
            || shadow_rect.x0 >= border_box.x1 - EPS
            || shadow_rect.y1 <= border_box.y0 + EPS
            || shadow_rect.y0 >= border_box.y1 - EPS;
        if disjoint {
            if shadow_corners.is_zero() {
                if let Some(raster) = shadow_rect.raster() {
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
                }
            } else {
                let mut builder = Path::builder();
                if rounded_rect_path(&mut builder, shadow_rect, shadow_corners, true).is_ok() {
                    items.push(fill_item(slot, builder.finish(), color));
                }
            }
            return;
        }
        if shadow_corners.is_zero() && border_corners.is_zero() {
            for band in subtract_rect(shadow_rect, border_box) {
                if let Some(raster) = band.raster() {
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
                }
            }
            return;
        }
        let encloses = shadow.offset_x.abs() <= shadow.spread + EPS
            && shadow.offset_y.abs() <= shadow.spread + EPS
            && shadow_rect.x0 <= border_box.x0 + EPS
            && shadow_rect.y0 <= border_box.y0 + EPS
            && shadow_rect.x1 >= border_box.x1 - EPS
            && shadow_rect.y1 >= border_box.y1 - EPS;
        if encloses {
            let mut builder = Path::builder();
            let outer_ok = if shadow_corners.is_zero() {
                rect_path(&mut builder, shadow_rect, true)
            } else {
                rounded_rect_path(&mut builder, shadow_rect, shadow_corners, true)
            };
            let inner_ok = if border_corners.is_zero() {
                rect_path(&mut builder, border_box, false)
            } else {
                rounded_rect_path(&mut builder, border_box, border_corners, false)
            };
            if outer_ok.is_ok() && inner_ok.is_ok() {
                items.push(fill_item(slot, builder.finish(), color));
                return;
            }
        }
    }

    if let Some(item) = rasterize_outer_box_shadow(
        border_box,
        border_corners,
        shadow_rect,
        shadow_corners,
        shadow.blur,
        shadow.color,
        slot,
        diagnostics,
    ) {
        items.push(item);
    }
}

/// Emits one `inset` `box-shadow` layer inside the padding box.
fn emit_inset_box_shadow(
    padding_box: BoxRect,
    padding_corners: Corners,
    shadow: &BoxShadowSpec,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let hole_rect = BoxRect {
        x0: padding_box.x0 + shadow.offset_x + shadow.spread,
        y0: padding_box.y0 + shadow.offset_y + shadow.spread,
        x1: padding_box.x1 + shadow.offset_x - shadow.spread,
        y1: padding_box.y1 + shadow.offset_y - shadow.spread,
    };
    let hole_corners = if hole_rect.is_empty() {
        Corners::default()
    } else {
        spread_outer_corners(padding_corners, -shadow.spread)
            .normalize(hole_rect.width(), hole_rect.height())
    };
    if shadow.blur <= 0.05 {
        let Some(color) = linear_color(shadow.color) else {
            return;
        };
        if hole_rect.is_empty() {
            if padding_corners.is_zero() {
                if let Some(raster) = padding_box.raster() {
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
                }
            } else {
                let mut builder = Path::builder();
                if rounded_rect_path(&mut builder, padding_box, padding_corners, true).is_ok() {
                    items.push(fill_item(slot, builder.finish(), color));
                }
            }
            return;
        }
        if padding_corners.is_zero() && hole_corners.is_zero() {
            for band in subtract_rect(padding_box, hole_rect) {
                if let Some(raster) = band.raster() {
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
                }
            }
            return;
        }
        let inside = shadow.offset_x.abs() <= shadow.spread + EPS
            && shadow.offset_y.abs() <= shadow.spread + EPS
            && hole_rect.x0 >= padding_box.x0 - EPS
            && hole_rect.y0 >= padding_box.y0 - EPS
            && hole_rect.x1 <= padding_box.x1 + EPS
            && hole_rect.y1 <= padding_box.y1 + EPS;
        if inside {
            let mut builder = Path::builder();
            let outer_ok = if padding_corners.is_zero() {
                rect_path(&mut builder, padding_box, true)
            } else {
                rounded_rect_path(&mut builder, padding_box, padding_corners, true)
            };
            let inner_ok = if hole_corners.is_zero() {
                rect_path(&mut builder, hole_rect, false)
            } else {
                rounded_rect_path(&mut builder, hole_rect, hole_corners, false)
            };
            if outer_ok.is_ok() && inner_ok.is_ok() {
                items.push(fill_item(slot, builder.finish(), color));
                return;
            }
        }
    }

    if let Some(item) = rasterize_inset_box_shadow(
        padding_box,
        padding_corners,
        hole_rect,
        hole_corners,
        shadow.blur,
        shadow.color,
        slot,
        diagnostics,
    ) {
        items.push(item);
    }
}

/// Decomposes `outer \ cutout` into up to four disjoint axis-aligned rectangles.
fn subtract_rect(outer: BoxRect, cutout: BoxRect) -> Vec<BoxRect> {
    let cx0 = cutout.x0.clamp(outer.x0, outer.x1);
    let cy0 = cutout.y0.clamp(outer.y0, outer.y1);
    let cx1 = cutout.x1.clamp(outer.x0, outer.x1);
    let cy1 = cutout.y1.clamp(outer.y0, outer.y1);
    if cx0 >= cx1 || cy0 >= cy1 {
        return vec![outer];
    }
    let mut bands = Vec::with_capacity(4);
    for candidate in [
        BoxRect {
            x0: outer.x0,
            y0: outer.y0,
            x1: outer.x1,
            y1: cy0,
        },
        BoxRect {
            x0: outer.x0,
            y0: cy1,
            x1: outer.x1,
            y1: outer.y1,
        },
        BoxRect {
            x0: outer.x0,
            y0: cy0,
            x1: cx0,
            y1: cy1,
        },
        BoxRect {
            x0: cx1,
            y0: cy0,
            x1: outer.x1,
            y1: cy1,
        },
    ] {
        if !candidate.is_empty() {
            bands.push(candidate);
        }
    }
    bands
}

#[inline]
fn ellipse_dist_sq(x: f64, y: f64, cx: f64, cy: f64, r: Radius) -> f64 {
    let dx = (x - cx) / r.x;
    let dy = (y - cy) / r.y;
    dx * dx + dy * dy
}

/// Subpixel coverage (`[0, 1]`) of pixel `[px, px+1] x [py, py+1]` against `(rect, corners)`.
fn rounded_rect_pixel_coverage(rect: BoxRect, corners: Corners, px: f64, py: f64) -> f32 {
    if rect.is_empty()
        || px + 1.0 <= rect.x0
        || px >= rect.x1
        || py + 1.0 <= rect.y0
        || py >= rect.y1
    {
        return 0.0;
    }
    let in_corner = !corners.is_zero()
        && ((px < rect.x0 + corners.top_left.x && py < rect.y0 + corners.top_left.y)
            || (px + 1.0 > rect.x1 - corners.top_right.x && py < rect.y0 + corners.top_right.y)
            || (px + 1.0 > rect.x1 - corners.bottom_right.x
                && py + 1.0 > rect.y1 - corners.bottom_right.y)
            || (px < rect.x0 + corners.bottom_left.x
                && py + 1.0 > rect.y1 - corners.bottom_left.y));
    if !in_corner {
        let ox = (px + 1.0).min(rect.x1) - px.max(rect.x0);
        let oy = (py + 1.0).min(rect.y1) - py.max(rect.y0);
        if ox <= 0.0 || oy <= 0.0 {
            return 0.0;
        }
        return (ox * oy).clamp(0.0, 1.0) as f32;
    }
    // Bit-exact fast accept/reject for corner pixels wholly inside one normalized quadrant:
    // because ellipse distance is monotone in both axes per quadrant, checking only the
    // farthest/closest pixel corners eliminates 16x supersampling away from the 1px arc.
    if px >= rect.x0 && px + 1.0 <= rect.x1 && py >= rect.y0 && py + 1.0 <= rect.y1 {
        if px + 1.0 <= rect.x0 + corners.top_left.x && py + 1.0 <= rect.y0 + corners.top_left.y {
            let r = corners.top_left;
            if r.x <= EPS || r.y <= EPS {
                return 1.0;
            }
            let (cx, cy) = (rect.x0 + r.x, rect.y0 + r.y);
            if ellipse_dist_sq(px, py, cx, cy, r) <= 1.0 {
                return 1.0;
            }
            if ellipse_dist_sq(px + 1.0, py + 1.0, cx, cy, r) > 1.0 {
                return 0.0;
            }
        } else if px >= rect.x1 - corners.top_right.x && py + 1.0 <= rect.y0 + corners.top_right.y {
            let r = corners.top_right;
            if r.x <= EPS || r.y <= EPS {
                return 1.0;
            }
            let (cx, cy) = (rect.x1 - r.x, rect.y0 + r.y);
            if ellipse_dist_sq(px + 1.0, py, cx, cy, r) <= 1.0 {
                return 1.0;
            }
            if ellipse_dist_sq(px, py + 1.0, cx, cy, r) > 1.0 {
                return 0.0;
            }
        } else if px >= rect.x1 - corners.bottom_right.x && py >= rect.y1 - corners.bottom_right.y {
            let r = corners.bottom_right;
            if r.x <= EPS || r.y <= EPS {
                return 1.0;
            }
            let (cx, cy) = (rect.x1 - r.x, rect.y1 - r.y);
            if ellipse_dist_sq(px + 1.0, py + 1.0, cx, cy, r) <= 1.0 {
                return 1.0;
            }
            if ellipse_dist_sq(px, py, cx, cy, r) > 1.0 {
                return 0.0;
            }
        } else if px + 1.0 <= rect.x0 + corners.bottom_left.x
            && py >= rect.y1 - corners.bottom_left.y
        {
            let r = corners.bottom_left;
            if r.x <= EPS || r.y <= EPS {
                return 1.0;
            }
            let (cx, cy) = (rect.x0 + r.x, rect.y1 - r.y);
            if ellipse_dist_sq(px, py + 1.0, cx, cy, r) <= 1.0 {
                return 1.0;
            }
            if ellipse_dist_sq(px + 1.0, py, cx, cy, r) > 1.0 {
                return 0.0;
            }
        }
    }
    let mut hits = 0u32;
    for sy in 0..4 {
        let y = py + (f64::from(sy) + 0.5) * 0.25;
        for sx in 0..4 {
            let x = px + (f64::from(sx) + 0.5) * 0.25;
            if point_in_rounded_rect(rect, corners, x, y) {
                hits += 1;
            }
        }
    }
    hits as f32 / 16.0
}

fn point_in_rounded_rect(rect: BoxRect, corners: Corners, x: f64, y: f64) -> bool {
    if x < rect.x0 || x > rect.x1 || y < rect.y0 || y > rect.y1 {
        return false;
    }
    let check = |cx: f64, cy: f64, r: Radius| -> bool {
        if r.x <= EPS || r.y <= EPS {
            return true;
        }
        let dx = (x - cx) / r.x;
        let dy = (y - cy) / r.y;
        dx * dx + dy * dy <= 1.0
    };
    if x < rect.x0 + corners.top_left.x && y < rect.y0 + corners.top_left.y {
        return check(
            rect.x0 + corners.top_left.x,
            rect.y0 + corners.top_left.y,
            corners.top_left,
        );
    }
    if x > rect.x1 - corners.top_right.x && y < rect.y0 + corners.top_right.y {
        return check(
            rect.x1 - corners.top_right.x,
            rect.y0 + corners.top_right.y,
            corners.top_right,
        );
    }
    if x > rect.x1 - corners.bottom_right.x && y > rect.y1 - corners.bottom_right.y {
        return check(
            rect.x1 - corners.bottom_right.x,
            rect.y1 - corners.bottom_right.y,
            corners.bottom_right,
        );
    }
    if x < rect.x0 + corners.bottom_left.x && y > rect.y1 - corners.bottom_left.y {
        return check(
            rect.x0 + corners.bottom_left.x,
            rect.y1 - corners.bottom_left.y,
            corners.bottom_left,
        );
    }
    true
}

// Both masks need exactly the padding sampled by the finite kernel.
fn shadow_blur_radius(blur: f64) -> usize {
    (blur * 1.5).ceil().min(96.0) as usize
}

/// Separable 2D Gaussian blur (`sigma = blur * 0.5`, CSS Backgrounds 3 §7.2).
///
/// Small blurs use exact Gaussian weights; larger blurs use a three-pass
/// sliding-window box blur (`O(W * H)` independent of radius, matching
/// `ae-raster`'s layer blur).
fn gaussian_blur_alpha(alpha: &mut [f32], width: usize, height: usize, blur: f64) {
    let sigma = blur * 0.5;
    if sigma <= 0.1 || width == 0 || height == 0 {
        return;
    }
    if blur > 4.0 {
        let ideal = (12.0 * sigma * sigma / 3.0 + 1.0).sqrt();
        let mut box_width = (ideal.round() as i64) | 1;
        if box_width < 1 {
            box_width = 1;
        }
        let box_radius = usize::try_from((box_width - 1) / 2)
            .unwrap_or(0)
            .min(shadow_blur_radius(blur));
        if box_radius > 0 {
            let mut scratch = vec![0.0_f32; alpha.len()];
            for _ in 0..3 {
                box_blur_horizontal_alpha(alpha, &mut scratch, width, height, box_radius);
                box_blur_vertical_alpha(&scratch, alpha, width, height, box_radius);
            }
            return;
        }
    }
    let radius = shadow_blur_radius(blur);
    let inv_two_sigma_sq = 1.0 / (2.0 * sigma * sigma);
    let mut weights = Vec::with_capacity(radius * 2 + 1);
    let mut sum = 0.0_f64;
    for offset in -radius.cast_signed()..=radius.cast_signed() {
        let d = offset as f64;
        let w = (-d * d * inv_two_sigma_sq).exp();
        weights.push(w as f32);
        sum += w;
    }
    let inv_sum = (1.0 / sum) as f32;
    for w in &mut weights {
        *w *= inv_sum;
    }
    let mut temp = vec![0.0_f32; alpha.len()];
    let w_isize = width.cast_signed();
    let h_isize = height.cast_signed();
    let r_isize = radius.cast_signed();
    for y in 0..height {
        let row_offset = y * width;
        for x in 0..width {
            let mut acc = 0.0_f32;
            let xi = x.cast_signed();
            for k in -r_isize..=r_isize {
                let sx = xi + k;
                if sx >= 0 && sx < w_isize {
                    acc += alpha[row_offset + sx as usize] * weights[(k + r_isize) as usize];
                }
            }
            temp[row_offset + x] = acc;
        }
    }
    for y in 0..height {
        let yi = y.cast_signed();
        let row_offset = y * width;
        for x in 0..width {
            let mut acc = 0.0_f32;
            for k in -r_isize..=r_isize {
                let sy = yi + k;
                if sy >= 0 && sy < h_isize {
                    acc += temp[sy as usize * width + x] * weights[(k + r_isize) as usize];
                }
            }
            alpha[row_offset + x] = acc;
        }
    }
}

fn box_blur_horizontal_alpha(
    src: &[f32],
    dst: &mut [f32],
    width: usize,
    height: usize,
    radius: usize,
) {
    let inv_window = 1.0 / (radius * 2 + 1) as f32;
    for y in 0..height {
        let row = y * width;
        let mut sum = 0.0_f32;
        for sample in 0..=radius.min(width - 1) {
            sum += src[row + sample];
        }
        for x in 0..width {
            dst[row + x] = sum * inv_window;
            if let Some(added) = x.checked_add(radius + 1)
                && added < width
            {
                sum += src[row + added];
            }
            if let Some(removed) = x.checked_sub(radius) {
                sum -= src[row + removed];
            }
        }
    }
}

fn box_blur_vertical_alpha(
    src: &[f32],
    dst: &mut [f32],
    width: usize,
    height: usize,
    radius: usize,
) {
    if width == 0 || height == 0 {
        return;
    }
    let inv_window = 1.0 / (radius * 2 + 1) as f32;
    let mut col_sums = vec![0.0_f32; width];
    let init_end = radius.min(height - 1);
    for sample in 0..=init_end {
        let row = &src[sample * width..(sample + 1) * width];
        for (sum, &val) in col_sums.iter_mut().zip(row) {
            *sum += val;
        }
    }
    for y in 0..height {
        let dst_row = &mut dst[y * width..(y + 1) * width];
        for (out, &sum) in dst_row.iter_mut().zip(&col_sums) {
            *out = sum * inv_window;
        }
        if let Some(added) = y.checked_add(radius + 1)
            && added < height
        {
            let add_row = &src[added * width..(added + 1) * width];
            for (sum, &val) in col_sums.iter_mut().zip(add_row) {
                *sum += val;
            }
        }
        if let Some(removed) = y.checked_sub(radius) {
            let rem_row = &src[removed * width..(removed + 1) * width];
            for (sum, &val) in col_sums.iter_mut().zip(rem_row) {
                *sum -= val;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ShadowKind {
    Outer,
    Inset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct BoxRectKey([i64; 4]);

impl BoxRectKey {
    fn from_rect(rect: BoxRect) -> Self {
        Self([
            quantize_coord(rect.x0),
            quantize_coord(rect.y0),
            quantize_coord(rect.x1),
            quantize_coord(rect.y1),
        ])
    }

    const ZERO: Self = Self([0; 4]);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CornersKey([i64; 8]);

impl CornersKey {
    fn from_corners(c: Corners) -> Self {
        Self([
            quantize_coord(c.top_left.x),
            quantize_coord(c.top_left.y),
            quantize_coord(c.top_right.x),
            quantize_coord(c.top_right.y),
            quantize_coord(c.bottom_right.x),
            quantize_coord(c.bottom_right.y),
            quantize_coord(c.bottom_left.x),
            quantize_coord(c.bottom_left.y),
        ])
    }

    const ZERO: Self = Self([0; 8]);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ShadowCacheKey {
    kind: ShadowKind,
    width: u32,
    height: u32,
    primary_rect: BoxRectKey,
    primary_corners: CornersKey,
    secondary_rect: BoxRectKey,
    secondary_corners: CornersKey,
    blur_bits: u64,
    rgb: [u8; 3],
    alpha_bits: u32,
}

/// Quantizes relative shadow coordinates to `1/65536` CSS pixel (~1.5e-5 px,
/// far below the 1/4 px supersampling grid) so identical boxes at different
/// document offsets do not miss the cache due to IEEE-754 subtraction ULP noise.
fn quantize_coord(value: f64) -> i64 {
    if !value.is_finite() {
        return 0;
    }
    (value * 65_536.0).round() as i64
}

fn canonical_f64_bits(value: f64) -> u64 {
    if value == 0.0 { 0 } else { value.to_bits() }
}

fn canonical_f32_bits(value: f32) -> u32 {
    if value == 0.0 { 0 } else { value.to_bits() }
}

fn relative_box(rect: BoxRect, origin_x: f64, origin_y: f64) -> BoxRect {
    BoxRect {
        x0: rect.x0 - origin_x,
        y0: rect.y0 - origin_y,
        x1: rect.x1 - origin_x,
        y1: rect.y1 - origin_y,
    }
}

/// Bounded LRU shadow cache sized to match `MAX_BOX_SHADOW_PIXELS * 4` (64 MiB)
/// so a single page's full shadow working set does not self-evict on rebuilds.
const SHADOW_CACHE_MAX_ENTRIES: usize = 512;
const SHADOW_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;

struct ShadowCacheEntry {
    image: std::sync::Arc<ae_raster::scene::Image>,
    bytes: usize,
    last_used: u64,
}

/// Bounded LRU cache of translation-invariant rasterized box-shadow bitmaps.
///
/// Spec: CSS Backgrounds 3 §7.2 (blurred outer and inset shadows depend only
/// on relative box geometry, corner radii, blur sigma, and color).
struct ShadowImageCache {
    entries: std::collections::HashMap<ShadowCacheKey, ShadowCacheEntry>,
    total_bytes: usize,
    clock: u64,
    max_entries: usize,
    max_bytes: usize,
}

impl ShadowImageCache {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: std::collections::HashMap::new(),
            total_bytes: 0,
            clock: 0,
            max_entries,
            max_bytes,
        }
    }

    fn get(&mut self, key: &ShadowCacheKey) -> Option<std::sync::Arc<ae_raster::scene::Image>> {
        let entry = self.entries.get_mut(key)?;
        self.clock = self.clock.wrapping_add(1);
        entry.last_used = self.clock;
        Some(std::sync::Arc::clone(&entry.image))
    }

    fn insert(&mut self, key: ShadowCacheKey, image: std::sync::Arc<ae_raster::scene::Image>) {
        let bytes = image.pixels.len();
        if self.max_entries == 0 || bytes > self.max_bytes / 2 {
            return;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.bytes);
        }
        while self.entries.len() >= self.max_entries
            || self.total_bytes.saturating_add(bytes) > self.max_bytes
        {
            let Some(evict_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| *k)
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&evict_key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
        self.clock = self.clock.wrapping_add(1);
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.insert(
            key,
            ShadowCacheEntry {
                image,
                bytes,
                last_used: self.clock,
            },
        );
    }
}

fn shadow_image_cache() -> &'static std::sync::Mutex<ShadowImageCache> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<ShadowImageCache>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        std::sync::Mutex::new(ShadowImageCache::new(
            SHADOW_CACHE_MAX_ENTRIES,
            SHADOW_CACHE_MAX_BYTES,
        ))
    })
}

fn cached_shadow_image(
    key: ShadowCacheKey,
    build: impl FnOnce() -> Option<std::sync::Arc<ae_raster::scene::Image>>,
) -> Option<std::sync::Arc<ae_raster::scene::Image>> {
    if let Ok(mut cache) = shadow_image_cache().lock()
        && let Some(hit) = cache.get(&key)
    {
        return Some(hit);
    }
    let rendered = build()?;
    if let Ok(mut cache) = shadow_image_cache().lock() {
        cache.insert(key, std::sync::Arc::clone(&rendered));
    }
    Some(rendered)
}

#[allow(clippy::too_many_arguments)]
fn rasterize_outer_box_shadow(
    border_box: BoxRect,
    border_corners: Corners,
    shadow_rect: BoxRect,
    shadow_corners: Corners,
    blur: f64,
    color: Rgba,
    node: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
) -> Option<DisplayItem> {
    let pad = shadow_blur_radius(blur) as f64;
    let bounds = BoxRect {
        x0: (shadow_rect.x0 - pad).floor(),
        y0: (shadow_rect.y0 - pad).floor(),
        x1: (shadow_rect.x1 + pad).ceil(),
        y1: (shadow_rect.y1 + pad).ceil(),
    };
    if bounds.is_empty() {
        return None;
    }
    let width = bounds.width() as u32;
    let height = bounds.height() as u32;
    let byte_len = ae_raster::scene::pixel_byte_len(width, height).ok()?;
    let px_count = byte_len / 4;
    let total = diagnostics.svg_surface_pixels.checked_add(px_count)?;
    if total > MAX_BOX_SHADOW_PIXELS {
        return None;
    }
    let dest = bounds.raster()?;
    let local_shadow = relative_box(shadow_rect, bounds.x0, bounds.y0);
    let local_border = relative_box(border_box, bounds.x0, bounds.y0);
    let [r_u8, g_u8, b_u8, _] = color.to_u8_rgba();
    let key = ShadowCacheKey {
        kind: ShadowKind::Outer,
        width,
        height,
        primary_rect: BoxRectKey::from_rect(local_shadow),
        primary_corners: CornersKey::from_corners(shadow_corners),
        secondary_rect: BoxRectKey::from_rect(local_border),
        secondary_corners: CornersKey::from_corners(border_corners),
        blur_bits: canonical_f64_bits(blur),
        rgb: [r_u8, g_u8, b_u8],
        alpha_bits: canonical_f32_bits(color.a),
    };
    let image = cached_shadow_image(key, || {
        let w_usize = width as usize;
        let h_usize = height as usize;
        let mut alpha = vec![0.0_f32; px_count];
        let row_start = (local_shadow.y0.floor().max(0.0) as usize).min(h_usize);
        let row_end = (local_shadow.y1.ceil().max(0.0) as usize).min(h_usize);
        let col_start = (local_shadow.x0.floor().max(0.0) as usize).min(w_usize);
        let col_end = (local_shadow.x1.ceil().max(0.0) as usize).min(w_usize);
        for row in row_start..row_end {
            let py = row as f64;
            let row_off = row * w_usize;
            for col in col_start..col_end {
                let px = col as f64;
                alpha[row_off + col] =
                    rounded_rect_pixel_coverage(local_shadow, shadow_corners, px, py);
            }
        }
        gaussian_blur_alpha(&mut alpha, w_usize, h_usize, blur);
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(byte_len).ok()?;
        for row in 0..h_usize {
            let py = row as f64;
            let row_off = row * w_usize;
            let row_hits_border = py + 1.0 > local_border.y0 && py < local_border.y1;
            for col in 0..w_usize {
                let blurred = alpha[row_off + col];
                if blurred <= 0.0 {
                    pixels.extend_from_slice(&[r_u8, g_u8, b_u8, 0]);
                    continue;
                }
                let mask = if row_hits_border {
                    let px = col as f64;
                    if px + 1.0 > local_border.x0 && px < local_border.x1 {
                        1.0 - rounded_rect_pixel_coverage(local_border, border_corners, px, py)
                    } else {
                        1.0
                    }
                } else {
                    1.0
                };
                let a = (blurred * mask * color.a).clamp(0.0, 1.0);
                let a_u8 = (a * 255.0).round() as u8;
                pixels.extend_from_slice(&[r_u8, g_u8, b_u8, a_u8]);
            }
        }
        Some(std::sync::Arc::new(
            ae_raster::scene::Image::new(width, height, pixels).ok()?,
        ))
    })?;
    diagnostics.svg_surface_pixels = total;
    Some(DisplayItem {
        node,
        kind: DisplayItemKind::Image(crate::display::ImageTile { rect: dest, image }),
        transform: TransformNodeId::ROOT,
        clip: None,
        effect: EffectNodeId::ROOT,
        scroll: ScrollNodeId::ROOT,
    })
}

#[allow(clippy::too_many_arguments)]
fn rasterize_inset_box_shadow(
    padding_box: BoxRect,
    padding_corners: Corners,
    hole_rect: BoxRect,
    hole_corners: Corners,
    blur: f64,
    color: Rgba,
    node: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
) -> Option<DisplayItem> {
    let bounds = BoxRect {
        x0: padding_box.x0.floor(),
        y0: padding_box.y0.floor(),
        x1: padding_box.x1.ceil(),
        y1: padding_box.y1.ceil(),
    };
    if bounds.is_empty() {
        return None;
    }
    let pad = shadow_blur_radius(blur);
    let width = bounds.width() as u32;
    let height = bounds.height() as u32;
    let byte_len = ae_raster::scene::pixel_byte_len(width, height).ok()?;
    let px_count = byte_len / 4;
    let total = diagnostics.svg_surface_pixels.checked_add(px_count)?;
    if total > MAX_BOX_SHADOW_PIXELS {
        return None;
    }
    let w_usize = width as usize;
    let h_usize = height as usize;
    let gw = w_usize + pad * 2;
    let gh = h_usize + pad * 2;
    let mask_pixels = gw.checked_mul(gh)?;
    if mask_pixels > MAX_BOX_SHADOW_PIXELS {
        return None;
    }
    let dest = bounds.raster()?;
    let local_padding = relative_box(padding_box, bounds.x0, bounds.y0);
    let local_hole = relative_box(hole_rect, bounds.x0, bounds.y0);
    let hole_empty = hole_rect.is_empty();
    let [r_u8, g_u8, b_u8, _] = color.to_u8_rgba();
    let key = ShadowCacheKey {
        kind: ShadowKind::Inset,
        width,
        height,
        primary_rect: BoxRectKey::from_rect(local_padding),
        primary_corners: CornersKey::from_corners(padding_corners),
        secondary_rect: if hole_empty {
            BoxRectKey::ZERO
        } else {
            BoxRectKey::from_rect(local_hole)
        },
        secondary_corners: if hole_empty {
            CornersKey::ZERO
        } else {
            CornersKey::from_corners(hole_corners)
        },
        blur_bits: canonical_f64_bits(blur),
        rgb: [r_u8, g_u8, b_u8],
        alpha_bits: canonical_f32_bits(color.a),
    };
    let image = cached_shadow_image(key, || {
        let mut alpha = vec![1.0_f32; mask_pixels];
        if !hole_empty {
            let pad_f = pad as f64;
            let row_start = ((local_hole.y0 + pad_f).floor().max(0.0) as usize).min(gh);
            let row_end = ((local_hole.y1 + pad_f).ceil().max(0.0) as usize).min(gh);
            let col_start = ((local_hole.x0 + pad_f).floor().max(0.0) as usize).min(gw);
            let col_end = ((local_hole.x1 + pad_f).ceil().max(0.0) as usize).min(gw);
            for row in row_start..row_end {
                let py = row as f64 - pad_f;
                let row_off = row * gw;
                for col in col_start..col_end {
                    let px = col as f64 - pad_f;
                    alpha[row_off + col] =
                        1.0 - rounded_rect_pixel_coverage(local_hole, hole_corners, px, py);
                }
            }
            gaussian_blur_alpha(&mut alpha, gw, gh, blur);
        }
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(byte_len).ok()?;
        for row in 0..h_usize {
            let py = row as f64;
            let row_off = (row + pad) * gw;
            for col in 0..w_usize {
                let blurred = alpha[row_off + col + pad];
                if blurred <= 0.0 {
                    pixels.extend_from_slice(&[r_u8, g_u8, b_u8, 0]);
                    continue;
                }
                let px = col as f64;
                let clip_cov = rounded_rect_pixel_coverage(local_padding, padding_corners, px, py);
                let a = (blurred * clip_cov * color.a).clamp(0.0, 1.0);
                let a_u8 = (a * 255.0).round() as u8;
                pixels.extend_from_slice(&[r_u8, g_u8, b_u8, a_u8]);
            }
        }
        Some(std::sync::Arc::new(
            ae_raster::scene::Image::new(width, height, pixels).ok()?,
        ))
    })?;
    diagnostics.svg_surface_pixels = total;
    Some(DisplayItem {
        node,
        kind: DisplayItemKind::Image(crate::display::ImageTile { rect: dest, image }),
        transform: TransformNodeId::ROOT,
        clip: None,
        effect: EffectNodeId::ROOT,
        scroll: ScrollNodeId::ROOT,
    })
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
    fn shadow_masks_use_kernel_padding_in_document_coordinates() {
        let rect = BoxRect {
            y0: 20_000.0,
            y1: 20_010.0,
            ..unit_square()
        };
        let mut diagnostics = BuildDiagnostics::default();
        for rasterize in [rasterize_inset_box_shadow, rasterize_outer_box_shadow] {
            let item = rasterize(
                rect,
                Corners::default(),
                rect,
                Corners::default(),
                1e30,
                Rgba::BLACK,
                NodeSlot::new(0, 0),
                &mut diagnostics,
            );
            assert!(item.is_some());
        }
        assert_eq!(diagnostics.svg_surface_pixels, 10 * 10 + 202 * 202);
    }

    #[test]
    fn rounded_rect_coverage_and_vertical_blur_match_reference() {
        // Pill geometry: radius equals half-height, so straight middle strip must
        // take the exact rectangular coverage path while rounded ends stay smooth.
        let pill = BoxRect {
            x0: 10.0,
            y0: 10.0,
            x1: 70.0,
            y1: 30.0,
        };
        let corners = Corners::all(Radius { x: 10.0, y: 10.0 });
        assert_eq!(rounded_rect_pixel_coverage(pill, corners, 35.0, 10.0), 1.0);
        assert_eq!(rounded_rect_pixel_coverage(pill, corners, 35.0, 29.0), 1.0);
        assert_eq!(rounded_rect_pixel_coverage(pill, corners, 10.0, 10.0), 0.0);
        assert!(rounded_rect_pixel_coverage(pill, corners, 13.0, 12.0) > 0.0);
        assert!(rounded_rect_pixel_coverage(pill, corners, 13.0, 12.0) < 1.0);

        let (w, h, r) = (7, 9, 2);
        let src: Vec<f32> = (0..(w * h)).map(|i| (i % 5) as f32 * 0.25).collect();
        let mut dst = vec![0.0_f32; w * h];
        box_blur_vertical_alpha(&src, &mut dst, w, h, r);
        let inv = 1.0 / (r * 2 + 1) as f32;
        for y in 0..h {
            for x in 0..w {
                let mut sum = 0.0_f32;
                let y0 = y.saturating_sub(r);
                let y1 = (y + r).min(h - 1);
                for sy in y0..=y1 {
                    sum += src[sy * w + x];
                }
                let expected = sum * inv;
                assert!(
                    (dst[y * w + x] - expected).abs() < 1e-6,
                    "vertical blur mismatch at ({x}, {y}): got {}, expected {expected}",
                    dst[y * w + x]
                );
            }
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
    fn line_width_resolves_absolute_relative_and_math_lengths_and_rejects_percentages() {
        let ctx = ValueContext {
            font_size: 20.0,
            root_font_size: 16.0,
            ..ValueContext::default()
        };
        assert_eq!(width_spec_length(&px(4.0), &ctx), WidthSpec::Px(4.0));
        assert_eq!(
            width_spec_length(&LengthPercentage::Length(1.0, LengthUnit::In), &ctx),
            WidthSpec::Px(96.0)
        );
        assert_eq!(
            width_spec_length(&LengthPercentage::Length(0.25, LengthUnit::Em), &ctx),
            WidthSpec::Px(5.0)
        );
        assert_eq!(
            width_spec_length(&LengthPercentage::Length(0.0625, LengthUnit::Rem), &ctx),
            WidthSpec::Px(1.0)
        );
        assert_eq!(
            width_spec_from_property(&value("border-top-width", "max(1px, 0.125rem)"), &ctx),
            WidthSpec::Px(2.0)
        );
        assert_eq!(
            width_spec_length(&LengthPercentage::Percentage(10.0), &ctx),
            WidthSpec::Unresolved
        );
        assert_eq!(
            width_spec_from_property(&value("border-top-width", "calc(10% + 1px)"), &ctx),
            WidthSpec::Unresolved
        );
    }

    #[test]
    fn border_shorthand_reads_width_style_and_color_in_any_order() {
        let ctx = ValueContext::default();
        let parsed = border_shorthand(&value("border", "red solid 2px"), Rgba::BLACK, &ctx).ok();
        assert_eq!(
            parsed,
            Some(BorderShorthand {
                width: WidthSpec::Px(2.0),
                style: StyleSpec::Style(BorderStyle::Solid),
                color: ColorSpec::Color(Rgba::from_u8(255, 0, 0, 255)),
            })
        );
        let math_parsed = border_shorthand(
            &value("border", "max(1px, .0625rem) solid red"),
            Rgba::BLACK,
            &ctx,
        )
        .ok();
        assert_eq!(
            math_parsed,
            Some(BorderShorthand {
                width: WidthSpec::Px(1.0),
                style: StyleSpec::Style(BorderStyle::Solid),
                color: ColorSpec::Color(Rgba::from_u8(255, 0, 0, 255)),
            })
        );
        assert!(border_shorthand(&value("border", "2px 3px"), Rgba::BLACK, &ctx).is_err());
        assert!(border_shorthand(&value("border", "nonsense"), Rgba::BLACK, &ctx).is_err());
        assert!(border_shorthand(&value("border", "solid dashed"), Rgba::BLACK, &ctx).is_err());
    }

    #[test]
    fn edge_shorthands_expand_clockwise_from_the_top() {
        let ctx = ValueContext::default();
        let widths = edge_widths(&value("border-width", "1px 2px 3px"), &ctx);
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

    #[test]
    fn replaced_image_border_radius_and_object_fit_clip_to_content_box() -> Result<(), String> {
        // Spec: CSS Backgrounds 3 §5.3 & CSS Images 3 §4.5 — replaced `<img>`
        // trims to its `border-radius` curve even when `overflow: visible`,
        // and `object-fit: cover` / `contain` + `object-position` size and
        // position the concrete image within the content box.
        let slot = NodeSlot::new(7, 0);
        let img = std::sync::Arc::new(
            ae_raster::scene::Image::new(200, 100, vec![255; 200 * 100 * 4])
                .map_err(|err| err.to_string())?,
        );
        let mut store = crate::display::ImagePaintStore::default();
        store.by_slot.insert(slot, "img://avatar".to_owned());
        store.by_url.insert("img://avatar".to_owned(), img);

        let mut box_style = ComputedStyle::default();
        box_style
            .properties
            .insert("display".to_owned(), value("display", "block"));
        box_style
            .properties
            .insert("width".to_owned(), value("width", "80px"));
        box_style
            .properties
            .insert("height".to_owned(), value("height", "80px"));
        let el = ae_layout::ElementNode {
            node: Some(slot),
            first_line: None,
            marker: None,
            name: "img",
            style: &box_style,
            children: Vec::new(),
        };
        let laid = ae_layout::layout(
            &el,
            &ae_text::FontSet::new(Vec::new()),
            &ae_layout::ConstraintSpace::horizontal(80.0),
        )
        .map_err(|err| err.to_string())?;
        let fragment = &laid.fragment_tree.root;

        // 1. `border-radius: 50%` + `object-fit: cover` on a 200x100 image in an 80x80 box:
        //    scale = max(80/200, 80/100) = 0.8 -> 160x80 centered at (-40, 0)..(120, 80),
        //    clipped to a circle of radius 40 on (0, 0, 80, 80).
        let mut cover_style = ComputedStyle::default();
        cover_style.properties.insert(
            "border-top-left-radius".to_owned(),
            value("border-top-left-radius", "50%"),
        );
        cover_style.properties.insert(
            "border-top-right-radius".to_owned(),
            value("border-top-right-radius", "50%"),
        );
        cover_style.properties.insert(
            "border-bottom-right-radius".to_owned(),
            value("border-bottom-right-radius", "50%"),
        );
        cover_style.properties.insert(
            "border-bottom-left-radius".to_owned(),
            value("border-bottom-left-radius", "50%"),
        );
        cover_style
            .properties
            .insert("object-fit".to_owned(), value("object-fit", "cover"));
        let mut text = super::super::text::TextDiagnostics::default();
        let mut paint = BoxPaint {
            images: Some(&store),
            text: &mut text,
            canvas_source: None,
        };
        let mut diagnostics = BuildDiagnostics::default();
        let mut items = Vec::new();
        let (clips, _, _) = emit_box(
            fragment,
            None,
            slot,
            &cover_style,
            &mut paint,
            &mut diagnostics,
            &mut items,
        );
        assert_eq!(items.len(), 1);
        let DisplayItemKind::Image(tile) = &items[0].kind else {
            return Err("expected image display item".to_owned());
        };
        assert!((tile.rect.x0 - (-40.0)).abs() < 1e-3);
        assert!((tile.rect.x1 - 120.0).abs() < 1e-3);
        assert!((tile.rect.y0 - 0.0).abs() < 1e-3);
        assert!((tile.rect.y1 - 80.0).abs() < 1e-3);
        assert_eq!(clips.len(), 1);
        assert_eq!(
            clips[0].shape,
            ClipShape::RoundedRect {
                rect: Rect::new(0.0, 0.0, 80.0, 80.0).map_err(|err| err.to_string())?,
                radius: 40.0,
            }
        );

        // 2. `object-fit: contain; object-position: left top` on 200x100 in 80x80:
        //    scale = min(80/200, 80/100) = 0.4 -> 80x40 at (0, 0)..(80, 40), no clip needed.
        let mut contain_style = ComputedStyle::default();
        contain_style
            .properties
            .insert("object-fit".to_owned(), value("object-fit", "contain"));
        contain_style.properties.insert(
            "object-position".to_owned(),
            value("object-position", "left top"),
        );
        let mut items = Vec::new();
        let (clips, _, _) = emit_box(
            fragment,
            None,
            slot,
            &contain_style,
            &mut paint,
            &mut diagnostics,
            &mut items,
        );
        assert_eq!(items.len(), 1);
        let DisplayItemKind::Image(tile) = &items[0].kind else {
            return Err("expected image display item".to_owned());
        };
        assert!((tile.rect.x0 - 0.0).abs() < 1e-3);
        assert!((tile.rect.x1 - 80.0).abs() < 1e-3);
        assert!((tile.rect.y0 - 0.0).abs() < 1e-3);
        assert!((tile.rect.y1 - 40.0).abs() < 1e-3);
        assert!(clips.is_empty());
        Ok(())
    }

    #[test]
    fn outer_and_inset_box_shadows_reuse_cached_image_across_translations() -> Result<(), String> {
        let mut diag = BuildDiagnostics::default();
        let corners = Corners {
            top_left: Radius { x: 8.0, y: 8.0 },
            top_right: Radius { x: 8.0, y: 8.0 },
            bottom_right: Radius { x: 8.0, y: 8.0 },
            bottom_left: Radius { x: 8.0, y: 8.0 },
        };
        let color = Rgba::from_u8(12, 24, 48, 128);
        let slot = NodeSlot::new(1, 0);

        let outer_a = rasterize_outer_box_shadow(
            BoxRect {
                x0: 10.0,
                y0: 20.0,
                x1: 70.0,
                y1: 50.0,
            },
            corners,
            BoxRect {
                x0: 12.0,
                y0: 24.0,
                x1: 72.0,
                y1: 54.0,
            },
            corners,
            6.0,
            color,
            slot,
            &mut diag,
        )
        .ok_or_else(|| "missing outer_a".to_owned())?;
        let outer_b = rasterize_outer_box_shadow(
            BoxRect {
                x0: 110.0,
                y0: 220.0,
                x1: 170.0,
                y1: 250.0,
            },
            corners,
            BoxRect {
                x0: 112.0,
                y0: 224.0,
                x1: 172.0,
                y1: 254.0,
            },
            corners,
            6.0,
            color,
            slot,
            &mut diag,
        )
        .ok_or_else(|| "missing outer_b".to_owned())?;
        let (DisplayItemKind::Image(tile_a), DisplayItemKind::Image(tile_b)) =
            (&outer_a.kind, &outer_b.kind)
        else {
            return Err("expected outer shadow images".to_owned());
        };
        assert!(std::sync::Arc::ptr_eq(&tile_a.image, &tile_b.image));
        assert!((tile_b.rect.x0 - tile_a.rect.x0 - 100.0).abs() < 1e-3);
        assert!((tile_b.rect.y0 - tile_a.rect.y0 - 200.0).abs() < 1e-3);

        let inset_a = rasterize_inset_box_shadow(
            BoxRect {
                x0: 10.0,
                y0: 20.0,
                x1: 70.0,
                y1: 50.0,
            },
            corners,
            BoxRect {
                x0: 14.0,
                y0: 24.0,
                x1: 66.0,
                y1: 46.0,
            },
            corners,
            4.0,
            color,
            slot,
            &mut diag,
        )
        .ok_or_else(|| "missing inset_a".to_owned())?;
        let inset_b = rasterize_inset_box_shadow(
            BoxRect {
                x0: 310.0,
                y0: 420.0,
                x1: 370.0,
                y1: 450.0,
            },
            corners,
            BoxRect {
                x0: 314.0,
                y0: 424.0,
                x1: 366.0,
                y1: 446.0,
            },
            corners,
            4.0,
            color,
            slot,
            &mut diag,
        )
        .ok_or_else(|| "missing inset_b".to_owned())?;
        let (DisplayItemKind::Image(in_a), DisplayItemKind::Image(in_b)) =
            (&inset_a.kind, &inset_b.kind)
        else {
            return Err("expected inset shadow images".to_owned());
        };
        assert!(std::sync::Arc::ptr_eq(&in_a.image, &in_b.image));
        Ok(())
    }

    #[test]
    fn shadow_image_cache_enforces_lru_entry_and_byte_bounds() -> Result<(), String> {
        let mut cache = ShadowImageCache::new(2, 64);
        let mk_img = |val: u8| -> Result<std::sync::Arc<ae_raster::scene::Image>, String> {
            Ok(std::sync::Arc::new(
                ae_raster::scene::Image::new(2, 2, vec![val; 16]).map_err(|e| e.to_string())?,
            ))
        };
        let mk_key = |id: u32| ShadowCacheKey {
            kind: ShadowKind::Outer,
            width: 2,
            height: 2,
            primary_rect: BoxRectKey::ZERO,
            primary_corners: CornersKey::ZERO,
            secondary_rect: BoxRectKey::ZERO,
            secondary_corners: CornersKey::ZERO,
            blur_bits: u64::from(id),
            rgb: [0, 0, 0],
            alpha_bits: 0,
        };
        let k1 = mk_key(1);
        let k2 = mk_key(2);
        let k3 = mk_key(3);
        cache.insert(k1, mk_img(1)?);
        cache.insert(k2, mk_img(2)?);
        assert!(cache.get(&k1).is_some()); // k1 is now MRU; k2 is LRU
        cache.insert(k3, mk_img(3)?);
        assert!(cache.entries.len() <= 2);
        assert!(cache.total_bytes <= 64);
        assert!(cache.get(&k1).is_some());
        assert!(cache.get(&k2).is_none());
        assert!(cache.get(&k3).is_some());
        Ok(())
    }

    #[test]
    fn fast_rounded_rect_coverage_is_bit_exact_and_ulp_noise_hits_shadow_cache()
    -> Result<(), String> {
        let cases = [
            (
                BoxRect {
                    x0: 0.25,
                    y0: 0.75,
                    x1: 40.25,
                    y1: 20.75,
                },
                Corners {
                    top_left: Radius { x: 10.0, y: 10.0 },
                    top_right: Radius { x: 10.0, y: 10.0 },
                    bottom_right: Radius { x: 10.0, y: 10.0 },
                    bottom_left: Radius { x: 10.0, y: 10.0 },
                },
            ),
            (
                BoxRect {
                    x0: 1.0,
                    y0: 2.0,
                    x1: 31.0,
                    y1: 32.0,
                },
                Corners {
                    top_left: Radius { x: 15.0, y: 15.0 },
                    top_right: Radius { x: 8.0, y: 12.0 },
                    bottom_right: Radius { x: 0.0, y: 0.0 },
                    bottom_left: Radius { x: 12.0, y: 6.0 },
                },
            ),
        ];
        for (rect, corners) in cases {
            for py in 0..35 {
                for px in 0..45 {
                    let got =
                        rounded_rect_pixel_coverage(rect, corners, f64::from(px), f64::from(py));
                    let mut hits = 0u32;
                    for sy in 0..4 {
                        let y = f64::from(py) + (f64::from(sy) + 0.5) * 0.25;
                        for sx in 0..4 {
                            let x = f64::from(px) + (f64::from(sx) + 0.5) * 0.25;
                            if point_in_rounded_rect(rect, corners, x, y) {
                                hits += 1;
                            }
                        }
                    }
                    let brute = hits as f32 / 16.0;
                    // On straight edges outside corners, analytical coverage matches exact area;
                    // inside corner quadrants both paths must agree bit-for-bit.
                    let in_corner = (f64::from(px) < rect.x0 + corners.top_left.x
                        && f64::from(py) < rect.y0 + corners.top_left.y)
                        || (f64::from(px) + 1.0 > rect.x1 - corners.top_right.x
                            && f64::from(py) < rect.y0 + corners.top_right.y)
                        || (f64::from(px) + 1.0 > rect.x1 - corners.bottom_right.x
                            && f64::from(py) + 1.0 > rect.y1 - corners.bottom_right.y)
                        || (f64::from(px) < rect.x0 + corners.bottom_left.x
                            && f64::from(py) + 1.0 > rect.y1 - corners.bottom_left.y);
                    if in_corner {
                        assert_eq!(got.to_bits(), brute.to_bits(), "mismatch at ({px},{py})");
                    }
                }
            }
        }
        // Identical boxes separated by fractional-safe integer offsets with IEEE-754
        // subtraction ULP noise must share the same cached shadow image.
        let mut diag = BuildDiagnostics::default();
        let corners = Corners {
            top_left: Radius { x: 12.0, y: 12.0 },
            top_right: Radius { x: 12.0, y: 12.0 },
            bottom_right: Radius { x: 12.0, y: 12.0 },
            bottom_left: Radius { x: 12.0, y: 12.0 },
        };
        let color = Rgba::from_u8(0, 0, 0, 96);
        let slot = NodeSlot::new(9, 0);
        let a_box = BoxRect {
            x0: 100.3,
            y0: 200.3,
            x1: 180.3,
            y1: 240.3,
        };
        let b_box = BoxRect {
            x0: 1100.3,
            y0: 2200.3,
            x1: 1180.3,
            y1: 2240.3,
        };
        let a = rasterize_outer_box_shadow(
            a_box, corners, a_box, corners, 12.0, color, slot, &mut diag,
        )
        .ok_or_else(|| "missing a".to_owned())?;
        let b = rasterize_outer_box_shadow(
            b_box, corners, b_box, corners, 12.0, color, slot, &mut diag,
        )
        .ok_or_else(|| "missing b".to_owned())?;
        let (DisplayItemKind::Image(ta), DisplayItemKind::Image(tb)) = (&a.kind, &b.kind) else {
            return Err("expected image tiles".to_owned());
        };
        assert!(std::sync::Arc::ptr_eq(&ta.image, &tb.image));
        Ok(())
    }

    #[test]
    fn single_percentage_and_zero_background_size_and_position_resolve() -> Result<(), String> {
        // Spec: CSS Backgrounds 3 §3.6 & §3.9, CSS Values 4 §4.2 — single-value
        // percentages and bare `0` stored as `PropertyValue::Percentage`/`Number`
        // by `compute_property` must resolve rather than dropping the layer.
        let ctx = ValueContext::default();

        let mut pct_size = ComputedStyle::default();
        pct_size.properties.insert(
            "background-size".to_owned(),
            value("background-size", "100%"),
        );
        pct_size.properties.insert(
            "background-position".to_owned(),
            value("background-position", "50%"),
        );
        let natural = BackgroundIntrinsic {
            width: Some(176.0),
            height: Some(880.0),
            ratio: None,
        };
        let (w, h) = background_layer_size(&pct_size, 0, 150.0, 25.0, natural, &ctx)
            .ok_or_else(|| "expected background-size: 100% to resolve".to_owned())?;
        assert!((w - 150.0).abs() < 1e-6);
        assert!((h - 750.0).abs() < 1e-6);
        let (px, py) = background_layer_position(&pct_size, 0, 150.0, 25.0, 50.0, 15.0, &ctx)
            .ok_or_else(|| "expected background-position: 50% to resolve".to_owned())?;
        assert!((px - 50.0).abs() < 1e-6);
        assert!((py - 5.0).abs() < 1e-6);
        assert!(gradient_box_supported_inner(&pct_size, false));

        let mut zero_style = ComputedStyle::default();
        zero_style
            .properties
            .insert("background-size".to_owned(), value("background-size", "0"));
        zero_style.properties.insert(
            "background-position".to_owned(),
            value("background-position", "0"),
        );
        assert_eq!(
            background_layer_size(
                &zero_style,
                0,
                100.0,
                50.0,
                BackgroundIntrinsic {
                    width: Some(200.0),
                    height: Some(100.0),
                    ratio: None,
                },
                &ctx,
            ),
            Some((0.0, 0.0))
        );
        assert_eq!(
            background_layer_position(&zero_style, 0, 100.0, 50.0, 20.0, 10.0, &ctx),
            Some((0.0, 20.0))
        );
        Ok(())
    }

    #[test]
    fn auto_background_size_falls_back_to_the_area_without_intrinsic_axes() {
        // Spec: CSS Backgrounds 3 §3.9 — `auto` uses the intrinsic dimension,
        // and a missing intrinsic dimension (or a missing intrinsic ratio)
        // resolves to the background positioning area instead of the decoded
        // fallback bitmap. An SVG with only a percentage width therefore fills
        // the area height.
        let ctx = ValueContext::default();
        let no_intrinsic = BackgroundIntrinsic::default();
        let assert_size = |style: &ComputedStyle, expected: (f64, f64)| {
            let got = background_layer_size(style, 0, 128.0, 384.0, no_intrinsic, &ctx)
                .unwrap_or((f64::NAN, f64::NAN));
            assert!(
                (got.0 - expected.0).abs() < 1e-6 && (got.1 - expected.1).abs() < 1e-6,
                "got {got:?}, expected {expected:?}"
            );
        };
        let style = |text: &str| {
            let mut style = ComputedStyle::default();
            style
                .properties
                .insert("background-size".to_owned(), value("background-size", text));
            style
        };

        assert_size(&style("auto"), (128.0, 384.0));
        assert_size(&style("16px auto"), (16.0, 384.0));
        assert_size(&style("auto 40px"), (128.0, 40.0));
        assert_size(&style("cover"), (128.0, 384.0));
        assert_size(&style("contain"), (128.0, 384.0));

        // A known ratio still wins over the area fallback.
        let ratio = BackgroundIntrinsic {
            width: Some(1.0),
            height: Some(2.0),
            ratio: None,
        };
        let got = background_layer_size(&style("16px auto"), 0, 128.0, 384.0, ratio, &ctx)
            .unwrap_or((f64::NAN, f64::NAN));
        assert!(
            (got.0 - 16.0).abs() < 1e-6 && (got.1 - 32.0).abs() < 1e-6,
            "{got:?}"
        );
        let got = background_layer_size(&style("auto"), 0, 128.0, 384.0, ratio, &ctx)
            .unwrap_or((f64::NAN, f64::NAN));
        assert!(
            (got.0 - 1.0).abs() < 1e-6 && (got.1 - 2.0).abs() < 1e-6,
            "{got:?}"
        );
    }

    #[test]
    fn inline_box_emits_padded_rounded_background_and_border() -> Result<(), String> {
        // Spec: CSS 2.2 §§8.4, 9.4.2, 10.6.1 & CSS Backgrounds 3 §§3.2, 4 —
        // non-replaced inline elements (`<code>`, `<kbd>`, including nested
        // `<code><span>...</span></code>`) paint background and border expanded
        // outward by padding + border width.
        let mut root_style = ComputedStyle::default();
        root_style
            .properties
            .insert("display".to_owned(), value("display", "block"));
        root_style
            .properties
            .insert("width".to_owned(), value("width", "200px"));

        let mut code_style = ComputedStyle::default();
        for (prop, raw) in [
            ("background-color", "rgb(248, 249, 250)"),
            ("border", "1px solid rgb(234, 236, 240)"),
            ("border-radius", "2px"),
            ("padding-top", "1px"),
            ("padding-bottom", "1px"),
            ("padding-left", "4px"),
            ("padding-right", "4px"),
        ] {
            code_style
                .properties
                .insert(prop.to_owned(), value(prop, raw));
        }
        let span_style = ComputedStyle::default();

        let code_slot = NodeSlot::new(2, 0);
        let span_slot = NodeSlot::new(3, 0);
        let root_slot = NodeSlot::new(1, 0);

        let span_el = ae_layout::ElementNode {
            node: Some(span_slot),
            first_line: None,
            marker: None,
            name: "span",
            style: &span_style,
            children: vec![ae_layout::Node::Text("http:")],
        };
        let code_el = ae_layout::ElementNode {
            node: Some(code_slot),
            first_line: None,
            marker: None,
            name: "code",
            style: &code_style,
            children: vec![ae_layout::Node::Element(span_el)],
        };
        let root_el = ae_layout::ElementNode {
            node: Some(root_slot),
            first_line: None,
            marker: None,
            name: "div",
            style: &root_style,
            children: vec![ae_layout::Node::Element(code_el)],
        };
        let fonts = ae_text::FontSet::builtin().map_err(|err| err.to_string())?;
        let laid = ae_layout::layout(
            &root_el,
            &fonts,
            &ae_layout::ConstraintSpace::horizontal(200.0),
        )
        .map_err(|err| err.to_string())?;
        let mut map = crate::StyleMap::default();
        map.insert(root_slot, std::sync::Arc::new(root_style));
        map.insert(code_slot, std::sync::Arc::new(code_style));
        map.insert(span_slot, std::sync::Arc::new(span_style));

        let mut builder = crate::DisplayListBuilder::new(&laid.fragment_tree, &map);
        let list = builder.build();
        let code_items: Vec<_> = list
            .items
            .iter()
            .filter(|item| item.node == code_slot)
            .collect();
        assert!(
            code_items.len() >= 2,
            "expected nested inline <code><span> to emit both background and border items, got {}",
            code_items.len()
        );
        Ok(())
    }

    #[test]
    fn inline_box_slices_horizontal_edges_across_line_breaks() -> Result<(), String> {
        fn fill_style_map(
            fragment: &Fragment,
            idx: &mut u32,
            by_node: &std::collections::HashMap<NodeSlot, std::sync::Arc<ComputedStyle>>,
            out: &mut crate::StyleMap,
        ) {
            let slot = crate::fragment_slot(*idx);
            *idx += 1;
            if let Some(node) = fragment.node
                && let Some(style) = by_node.get(&node)
            {
                out.insert(slot, std::sync::Arc::clone(style));
            }
            for child in &fragment.children {
                fill_style_map(child, idx, by_node, out);
            }
        }
        // Spec: CSS Fragmentation 3 §5 (`box-decoration-break: slice`) —
        // a line-broken RTL inline element omits its left border on the first
        // line and omits its right border on the last line.
        let mut root_style = ComputedStyle::default();
        root_style
            .properties
            .insert("display".to_owned(), value("display", "block"));
        root_style
            .properties
            .insert("width".to_owned(), value("width", "200px"));
        root_style
            .properties
            .insert("direction".to_owned(), value("direction", "rtl"));

        let mut span_style = ComputedStyle::default();
        span_style
            .properties
            .insert("border".to_owned(), value("border", "5px solid blue"));
        span_style
            .properties
            .insert("direction".to_owned(), value("direction", "rtl"));

        let br_style = ComputedStyle::default();

        let root_slot = NodeSlot::new(1, 0);
        let span_slot = NodeSlot::new(2, 0);
        let br_slot = NodeSlot::new(3, 0);

        let br_el = ae_layout::ElementNode {
            node: Some(br_slot),
            first_line: None,
            marker: None,
            name: "br",
            style: &br_style,
            children: Vec::new(),
        };
        let span_el = ae_layout::ElementNode {
            node: Some(span_slot),
            first_line: None,
            marker: None,
            name: "span",
            style: &span_style,
            children: vec![
                ae_layout::Node::Text("Run-in"),
                ae_layout::Node::Element(br_el),
                ae_layout::Node::Text("header"),
            ],
        };
        let root_el = ae_layout::ElementNode {
            node: Some(root_slot),
            first_line: None,
            marker: None,
            name: "div",
            style: &root_style,
            children: vec![ae_layout::Node::Element(span_el)],
        };
        let fonts = ae_text::FontSet::builtin().map_err(|err| err.to_string())?;
        let laid = ae_layout::layout(
            &root_el,
            &fonts,
            &ae_layout::ConstraintSpace::horizontal(200.0),
        )
        .map_err(|err| err.to_string())?;
        let mut by_node = std::collections::HashMap::new();
        by_node.insert(root_slot, std::sync::Arc::new(root_style));
        by_node.insert(span_slot, std::sync::Arc::new(span_style));
        by_node.insert(br_slot, std::sync::Arc::new(br_style));
        let mut map = crate::StyleMap::default();
        let mut idx = 0_u32;
        fill_style_map(&laid.fragment_tree.root, &mut idx, &by_node, &mut map);

        let mut builder = crate::DisplayListBuilder::new(&laid.fragment_tree, &map);
        let list = builder.build();
        let border_paths: Vec<_> = list
            .items
            .iter()
            .filter_map(|item| match &item.kind {
                DisplayItemKind::FillPath { path, .. } => path.control_bounds(),
                _ => None,
            })
            .collect();
        let text_rects: Vec<_> = laid
            .fragment_tree
            .root
            .children
            .iter()
            .flat_map(|line| &line.children)
            .filter(|frag| matches!(frag.kind, FragmentKind::Text))
            .map(|frag| frag.rect)
            .collect();
        assert_eq!(border_paths.len(), 2, "expected 2 sliced line border paths");
        assert_eq!(text_rects.len(), 2, "expected 2 line text fragments");
        // Line 1 (RTL start): no left border expansion, +5px right border expansion.
        assert!((f64::from(border_paths[0].x0) - text_rects[0].x).abs() < 1e-2);
        assert!(
            (f64::from(border_paths[0].x1) - (text_rects[0].x + text_rects[0].width + 5.0)).abs()
                < 1e-2
        );
        // Line 2 (RTL end): +5px left border expansion, no right border expansion.
        assert!((f64::from(border_paths[1].x0) - (text_rects[1].x - 5.0)).abs() < 1e-2);
        assert!(
            (f64::from(border_paths[1].x1) - (text_rects[1].x + text_rects[1].width)).abs() < 1e-2
        );
        Ok(())
    }
}
