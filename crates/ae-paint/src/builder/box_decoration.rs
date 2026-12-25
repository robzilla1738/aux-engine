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

mod background;
mod border;
mod border_image;
pub(super) mod canvas;
pub(super) mod gradient;
mod marker;
mod mask;
mod shadow;
mod svg;
pub(super) mod svg_dash;
mod svg_filter;
#[cfg(test)]
mod tests;

pub(super) use mask::build_group_mask;
pub use svg::{rasterize_svg_draws, rasterize_svg_draws_with_images};
pub use svg_filter::FilteredContent;
pub(crate) use svg_filter::{FilterPass, lower_filtered, lower_filtered_local};

use std::collections::HashSet;

use ae_base::NodeSlot;
use ae_css::color::Rgba;
use ae_css::values::LengthPercentage;
use ae_layout::{Fragment, FragmentKind, PhysicalRect};
use ae_raster::{Color, FillRule, LinearColor, Path, PathBuilder, RasterError, Rect};
use ae_style::ComputedStyle;
use ae_style::computed::PropertyValue;

use super::BuildDiagnostics;
use super::text;
use crate::display::{DisplayItem, DisplayItemKind};
use crate::properties::{ClipShape, EffectNodeId, ScrollNodeId, TransformNodeId};
use background::BackgroundColor;
use background::background_clip_box;
use background::background_color;
use background::background_image_tokens;
pub(super) use background::build_text_clip_background_layers;
use background::emit_background;
use background::emit_background_image;
use background::emit_canvas_bitmap;
use background::emit_element_image;
use background::emit_frame_bitmap;
use background::emit_svg;
use background::first_url;
pub(super) use background::has_background_clip_text;
use border::emit_borders_with_sides;
pub(super) use border::emit_column_rule;
use border::emit_outline;
use border::resolve_corners;
use border::resolve_sides;
use border::value_groups;
use shadow::emit_inset_box_shadow;
use shadow::emit_outer_box_shadow;
use shadow::resolve_box_shadows;
use shadow::shrink_corners_by_edges;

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
        let rows = table.children.iter().flat_map(|child| {
            if matches!(child.kind, FragmentKind::TableRowGroup) {
                child.children.iter()
            } else {
                std::slice::from_ref(child).iter()
            }
        });
        let boxes = rows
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
    pub group_masked: bool,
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
        (
            FragmentKind::TableRowGroup | FragmentKind::TableRow | FragmentKind::TableCell,
            Some(lines),
        ) => lines.align(rect),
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
                    paint.group_masked,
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
                paint.group_masked,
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
                images,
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
        let sides = resolve_sides(computed, diagnostics);
        if !border_image::emit_border_image(rect, sides, computed, slot, images, diagnostics, items)
        {
            emit_borders_with_sides(
                &fragment.kind,
                rect,
                corners,
                sides,
                computed,
                slot,
                diagnostics,
                items,
            );
        }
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
            false,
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
/// Converts straight-alpha sRGB channels to a linear-light color.
fn linear_color(rgba: Rgba) -> Option<LinearColor> {
    Color::srgb(rgba.r, rgba.g, rgba.b, rgba.a)
        .ok()
        .map(Color::to_linear_srgb)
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
