//! SVG 2 §13–§14: vector path draws emitted as ordinary display commands.

use std::sync::Arc;

use ae_css::color::Rgba;
use ae_layout::{
    SvgDraw, SvgFillRule, SvgFilterKind, SvgGroupDraw, SvgImageDraw, SvgLineCap, SvgLineJoin,
    SvgPaint, SvgPathDraw, SvgPathOp, SvgRadialGradient, SvgSpread, SvgStroke, run_nested,
};
use ae_raster::scene::Image;
use ae_raster::{
    AffineTransform, CpuRasterizer, DisplayScene, FillRule, GradientKind, GradientSpace,
    GradientStop, LinearColor, Path, PathBuilder,
};

use super::svg_dash::{DashStroke, Dashing, for_each_dash};
use super::svg_filter::FilterPass;
use super::{BoxRect, BuildDiagnostics, DisplayItemKind, linear_color};
use crate::display::ImageTile;

// Cap the aggregate allocation per display list, including many small SVGs.
pub(super) const MAX_SURFACE_PIXELS: usize = 16 * 1024 * 1024;

/// Pixel budget for the filters of one standalone SVG image. Filtered groups
/// stay in memory until the image is rasterized.
/// Pixels the nested layers of one viewport may hold at the same time.
const MAX_NESTED_LAYER_PIXELS: f64 = (1u32 << 29) as f64;

/// Resolves an `<image>` reference to decoded pixels.
pub(super) type ImageLookup<'a> = &'a (dyn Fn(&SvgImageDraw) -> Option<Arc<Image>> + Sync);

/// Where SVG viewport coordinates land in the target.
#[derive(Clone, Copy)]
pub(super) struct Frame {
    /// Target position of the viewport's origin.
    pub(super) origin: [f64; 2],
    /// The part of the target that is shown, in target coordinates.
    pub(super) visible: BoxRect,
}

impl Frame {
    /// A viewport shown where it is placed.
    pub(super) const fn viewport(viewport: BoxRect) -> Self {
        Self {
            origin: [viewport.x0, viewport.y0],
            visible: viewport,
        }
    }

    fn overflows(&self, bounds: BoxRect) -> bool {
        bounds.x0 < self.visible.x0
            || bounds.y0 < self.visible.y0
            || bounds.x1 > self.visible.x1
            || bounds.y1 > self.visible.y1
    }
}

/// Turns SVG draws into display item kinds.
pub(super) struct SvgPainter<'a> {
    pub(super) images: ImageLookup<'a>,
    pub(super) diagnostics: &'a mut BuildDiagnostics,
}

/// How deeply groups, their masks, and their `feImage` content nest.
pub(super) fn nesting(draws: &[SvgDraw]) -> usize {
    let mut deepest = 0;
    let mut pending = vec![(draws, 0)];
    while let Some((draws, depth)) = pending.pop() {
        deepest = deepest.max(depth);
        for draw in draws {
            let SvgDraw::Group(group) = draw else {
                continue;
            };
            pending.push((&group.draws, depth + 1));
            // Each mask wraps the group in one more layer.
            let masked = depth + group.masks.len();
            pending.extend(group.masks.iter().map(|mask| (&mask[..], masked + 1)));
            let primitives = group.filter.iter().flat_map(|graph| &graph.primitives);
            pending.extend(primitives.filter_map(|primitive| match &primitive.kind {
                SvgFilterKind::Image { content } => Some((&content.0[..], depth + 1)),
                _ => None,
            }));
            deepest = deepest.max(masked);
        }
    }
    deepest
}

/// Whether `depth` layers of `area` stay within the memory they may hold.
fn layers_fit(depth: usize, area: BoxRect) -> bool {
    let pixels = (area.x1 - area.x0).max(0.0) * (area.y1 - area.y0).max(0.0);
    #[allow(clippy::cast_precision_loss)]
    let held = pixels * depth as f64;
    held <= MAX_NESTED_LAYER_PIXELS
}

impl SvgPainter<'_> {
    /// [`Self::collect`] on a stack deep enough for the nesting in `draws`.
    pub(super) fn collect_nested(
        &mut self,
        frame: Frame,
        draws: &[SvgDraw],
        kinds: &mut Vec<DisplayItemKind>,
    ) -> bool {
        let mut overflows = false;
        let depth = nesting(draws);
        if !layers_fit(depth, frame.visible)
            || !run_nested(depth, || overflows = self.collect(frame, draws, kinds))
        {
            self.diagnostics.unsupported_svg_surfaces += 1;
        }
        overflows
    }

    /// Appends the kinds of `draws` in paint order and reports whether any of
    /// them can paint outside the visible area.
    pub(super) fn collect(
        &mut self,
        frame: Frame,
        draws: &[SvgDraw],
        kinds: &mut Vec<DisplayItemKind>,
    ) -> bool {
        let mut overflows = false;
        for draw in draws {
            overflows |= match draw {
                SvgDraw::Path(path) => {
                    collect_path_draw_kinds(frame, path, self.diagnostics, kinds)
                }
                SvgDraw::Image(image) => self.collect_image(frame, image, kinds),
                SvgDraw::Group(group) => self.collect_group(frame, group, kinds),
                // Glyph runs need the lowering-time font provider, so text is
                // not drawn into an offscreen group.
                SvgDraw::Text(_) => {
                    self.diagnostics.unsupported_svg_surfaces += 1;
                    false
                }
            };
        }
        overflows
    }

    /// Spec: Filter Effects 1 §5 and CSS Masking 1 §2 — the group is filtered
    /// and then multiplied by each clip and mask.
    fn collect_group(
        &mut self,
        frame: Frame,
        group: &SvgGroupDraw,
        kinds: &mut Vec<DisplayItemKind>,
    ) -> bool {
        let Some(bounds) = frame.visible.raster() else {
            self.diagnostics.invalid_rects += 1;
            return false;
        };
        let mut content = Vec::new();
        let mut overflows = false;
        #[allow(clippy::cast_possible_truncation)]
        let opacity = (group.opacity as f32).clamp(0.0, 1.0);
        if group.filter.is_empty() {
            overflows = self.collect(frame, &group.draws, &mut content);
            if opacity < 1.0 && !content.is_empty() {
                let Some(veil) = dest_fill_kind(bounds, opacity) else {
                    return overflows;
                };
                content = vec![DisplayItemKind::AlphaMaskedGroup {
                    layers: content,
                    mask_layers: vec![veil],
                    bounds,
                }];
            }
        } else if let Some(filtered) = self.filtered_group(frame, group, opacity) {
            overflows = true;
            content.push(DisplayItemKind::Filtered(Arc::new(filtered)));
        }
        for mask in &group.masks {
            if content.is_empty() {
                break;
            }
            let mut mask_layers = Vec::new();
            self.collect(frame, mask, &mut mask_layers);
            if mask_layers.is_empty() {
                return false;
            }
            content = vec![DisplayItemKind::AlphaMaskedGroup {
                layers: content,
                mask_layers,
                bounds,
            }];
        }
        kinds.append(&mut content);
        overflows
    }

    /// Draws an `<image>`, clipping sliced content to the destination
    /// rectangle (SVG 2 §12.3).
    fn collect_image(
        &mut self,
        frame: Frame,
        draw: &SvgImageDraw,
        kinds: &mut Vec<DisplayItemKind>,
    ) -> bool {
        #[allow(clippy::cast_possible_truncation)]
        let opacity = (draw.opacity as f32).clamp(0.0, 1.0);
        if opacity <= 0.0 {
            return false;
        }
        let Some(image) = (self.images)(draw) else {
            self.diagnostics.unresolved_images += 1;
            return false;
        };
        let natural = (f64::from(image.width), f64::from(image.height));
        let Some((dest, content)) = image_draw_rects(draw, natural, frame.origin) else {
            self.diagnostics.unresolved_images += 1;
            return false;
        };
        let (Some(dest_rect), Some(content_rect)) = (dest.raster(), content.raster()) else {
            self.diagnostics.invalid_rects += 1;
            return false;
        };
        let tile = DisplayItemKind::Image(ImageTile {
            rect: content_rect,
            image,
        });
        let needs_dest_clip = content.x0 < dest.x0 - 1e-6
            || content.y0 < dest.y0 - 1e-6
            || content.x1 > dest.x1 + 1e-6
            || content.y1 > dest.y1 + 1e-6
            || opacity < 1.0;
        kinds.push(if needs_dest_clip {
            // The destination rectangle clips sliced content, and its alpha
            // carries the element opacity.
            let Some(dest_fill) = dest_fill_kind(dest_rect, opacity) else {
                self.diagnostics.invalid_rects += 1;
                return false;
            };
            DisplayItemKind::AlphaMaskedGroup {
                layers: vec![tile],
                mask_layers: vec![dest_fill],
                bounds: dest_rect,
            }
        } else {
            tile
        });
        frame.overflows(dest)
    }
}

/// Device-space destination and content rectangles for an `<image>` draw.
///
/// Spec: SVG 2 §12.3 and §8.7 — `preserveAspectRatio` scales the natural
/// size into the destination, aligning the slack or slicing the overflow.
fn image_draw_rects(
    draw: &ae_layout::SvgImageDraw,
    natural: (f64, f64),
    origin: [f64; 2],
) -> Option<(BoxRect, BoxRect)> {
    use ae_layout::{SvgAlign, SvgAlignX, SvgAlignY, SvgMeetOrSlice};
    let t = draw.transform;
    // Only axis-aligned placements map onto one image command.
    if t[1].abs() > 1e-9 || t[2].abs() > 1e-9 || t[0] <= 0.0 || t[3] <= 0.0 {
        return None;
    }
    let (nat_w, nat_h) = natural;
    if !(nat_w > 0.0 && nat_h > 0.0) {
        return None;
    }
    let dw = draw.width.unwrap_or(nat_w);
    let dh = draw.height.unwrap_or(nat_h);
    if !(dw > 0.0 && dh > 0.0) {
        return None;
    }
    let x0 = t[0] * draw.x + t[4] + origin[0];
    let y0 = t[3] * draw.y + t[5] + origin[1];
    let dest = BoxRect {
        x0,
        y0,
        x1: x0 + dw * t[0],
        y1: y0 + dh * t[3],
    };
    let (mut scale_x, mut scale_y) = (dest.width() / nat_w, dest.height() / nat_h);
    if draw.preserve.align != SvgAlign::None {
        let uniform = match draw.preserve.meet_or_slice {
            SvgMeetOrSlice::Meet => scale_x.min(scale_y),
            SvgMeetOrSlice::Slice => scale_x.max(scale_y),
        };
        scale_x = uniform;
        scale_y = uniform;
    }
    let (content_w, content_h) = (nat_w * scale_x, nat_h * scale_y);
    let (mut cx, mut cy) = (dest.x0, dest.y0);
    if let SvgAlign::Aligned { x, y } = draw.preserve.align {
        cx += match x {
            SvgAlignX::Min => 0.0,
            SvgAlignX::Mid => (dest.width() - content_w) / 2.0,
            SvgAlignX::Max => dest.width() - content_w,
        };
        cy += match y {
            SvgAlignY::Min => 0.0,
            SvgAlignY::Mid => (dest.height() - content_h) / 2.0,
            SvgAlignY::Max => dest.height() - content_h,
        };
    }
    let content = BoxRect {
        x0: cx,
        y0: cy,
        x1: cx + content_w,
        y1: cy + content_h,
    };
    Some((dest, content))
}

fn dest_fill_kind(rect: ae_raster::Rect, alpha: f32) -> Option<DisplayItemKind> {
    let mut builder = PathBuilder::new();
    builder.move_to(rect.x0, rect.y0).ok()?;
    builder.line_to(rect.x1, rect.y0).ok()?;
    builder.line_to(rect.x1, rect.y1).ok()?;
    builder.line_to(rect.x0, rect.y1).ok()?;
    builder.close();
    let mut color = LinearColor::WHITE;
    color.a = alpha;
    Some(DisplayItemKind::FillPath {
        path: builder.finish(),
        fill_rule: FillRule::NonZero,
        color,
    })
}

// Output is what costs memory, so it is what the limits count: the commands of
// the paths a display list holds, its gradient stops, and the dash entries
// walked to make them.

/// Output of the SVG content of one display list.
const MAX_SVG_OUTPUT: usize = 1 << 23;
/// Commands of one stroke outline piece, well within what flattening accepts.
const PIECE_COMMANDS: usize = 1 << 16;
/// Points of one stroked run; longer runs are stroked in overlapping pieces.
const PIECE_POINTS: usize = 1 << 13;
/// Gradient stops kept apart; stops closer than one part in this many merge.
const MAX_GRADIENT_STOPS: usize = 1024;

/// Stroke outlines cut into paths that a rasterizer can flatten.
struct Outline {
    pieces: Vec<Path>,
    builder: PathBuilder,
    /// Commands in `builder`.
    current: usize,
    total: usize,
    limit: usize,
}

impl Outline {
    fn new(limit: usize) -> Self {
        Self {
            pieces: Vec::new(),
            builder: PathBuilder::new(),
            current: 0,
            total: 0,
            limit,
        }
    }

    /// Adds one closed ring; `None` when the outline passes its limit.
    fn ring(&mut self, ring: &[[f64; 2]]) -> Option<()> {
        let commands = ring.len() + 1;
        self.total = self.total.checked_add(commands)?;
        if self.total > self.limit {
            return None;
        }
        emit_poly_ring(ring, &mut self.builder)?;
        self.current += commands;
        if self.current >= PIECE_COMMANDS {
            self.pieces
                .push(std::mem::replace(&mut self.builder, PathBuilder::new()).finish());
            self.current = 0;
        }
        Some(())
    }

    fn finish(mut self) -> Vec<Path> {
        let last = self.builder.finish();
        if !last.is_empty() {
            self.pieces.push(last);
        }
        self.pieces
    }
}

/// Takes `amount` of output from the display list's budget, or counts the
/// drawing as unsupported.
fn charge(diagnostics: &mut BuildDiagnostics, amount: usize) -> bool {
    let total = diagnostics.svg_output.saturating_add(amount);
    if total > MAX_SVG_OUTPUT {
        diagnostics.unsupported_svg_surfaces += 1;
        return false;
    }
    diagnostics.svg_output = total;
    true
}

/// A fill path the rasterizer can flatten at any device scale in use.
fn fillable(path: &Path) -> bool {
    let large = path
        .control_bounds()
        .is_some_and(|bounds| bounds.width() > 65_536.0 || bounds.height() > 65_536.0);
    if path.commands().len() <= PIECE_COMMANDS && !large {
        return true;
    }
    path.flatten(ae_raster::cpu::REFERENCE_FLATTEN_TOLERANCE / 4.0)
        .is_ok()
}

fn collect_path_draw_kinds(
    frame: Frame,
    draw: &SvgPathDraw,
    diagnostics: &mut BuildDiagnostics,
    kinds: &mut Vec<DisplayItemKind>,
) -> bool {
    let [left, top] = frame.origin;
    let solid = SvgPaint::Solid(Rgba::TRANSPARENT);
    let mut paints = Vec::new();
    let fill = match (&draw.fill, &draw.radial_fill) {
        (Some((paint, rule, opacity)), _) => Some((paint, None, rule, *opacity)),
        (None, Some((radial, rule, opacity))) => Some((&solid, Some(radial), rule, *opacity)),
        (None, None) => None,
    };
    if let Some((paint, radial, rule, opacity)) = fill
        && charge(diagnostics, draw.ops.len() + stop_count(paint, radial))
        && let Some(path) = ops_to_raster_path(&draw.ops, draw.transform, left, top)
    {
        let rule = match rule {
            SvgFillRule::NonZero => FillRule::NonZero,
            SvgFillRule::EvenOdd => FillRule::EvenOdd,
        };
        if fillable(&path) {
            paints.push((vec![path], rule, paint, radial, opacity));
        } else {
            diagnostics.unsupported_svg_surfaces += 1;
        }
    }
    if let Some(stroke) = &draw.stroke
        && stroke.width > 0.0
    {
        let radial = stroke.radial.as_ref();
        let entries = stroke.dash_array.len() + stop_count(&stroke.paint, radial);
        if charge(diagnostics, draw.ops.len() + entries) {
            let pieces = stroke_pieces(draw, frame, stroke, diagnostics);
            paints.push((
                pieces,
                FillRule::NonZero,
                &stroke.paint,
                radial,
                stroke.opacity,
            ));
        }
    }
    let mut overflows = false;
    for (pieces, rule, paint, radial, opacity) in paints {
        let Some(bounds) = union_bounds(&pieces) else {
            continue;
        };
        overflows |= frame.overflows(bounds);
        let fill = |path| paint_to_display_kind(path, rule, paint, radial, opacity, frame.origin);
        push_pieces(
            pieces,
            bounds,
            translucent(paint, radial, opacity),
            &fill,
            kinds,
        );
    }
    overflows
}

/// The stroke outline of `draw`, dashes included. Dashes that do not fit the
/// output budget are drawn as a solid stroke, so the line stays visible.
fn stroke_pieces(
    draw: &SvgPathDraw,
    frame: Frame,
    stroke: &SvgStroke,
    diagnostics: &mut BuildDiagnostics,
) -> Vec<Path> {
    let [left, top] = frame.origin;
    let outline = |dashed: bool, diagnostics: &BuildDiagnostics| {
        let remaining = MAX_SVG_OUTPUT.saturating_sub(diagnostics.svg_output);
        let mut outline = Outline::new(remaining);
        stroke_ops_to_path(
            &draw.ops,
            draw.transform,
            [left, top],
            stroke,
            dashed,
            frame.visible,
            &mut outline,
        )
        .map(|()| (outline.total, outline.finish()))
    };
    let made = outline(true, diagnostics).or_else(|| {
        diagnostics.unsupported_svg_surfaces += 1;
        outline(false, diagnostics)
    });
    let Some((commands, pieces)) = made else {
        return Vec::new();
    };
    diagnostics.svg_output += commands;
    pieces
}

fn stop_count(paint: &SvgPaint, radial: Option<&SvgRadialGradient>) -> usize {
    match (paint, radial) {
        (_, Some(radial)) => radial.stops.len(),
        (SvgPaint::Linear(linear), None) => linear.stops.len(),
        (SvgPaint::Solid(_), None) => 0,
    }
}

fn translucent(paint: &SvgPaint, radial: Option<&SvgRadialGradient>, opacity: f64) -> bool {
    let clear = |stops: &[(f64, Rgba)]| stops.iter().any(|(_, color)| color.a < 1.0);
    opacity < 1.0
        || match (paint, radial) {
            (_, Some(radial)) => clear(&radial.stops),
            (SvgPaint::Linear(linear), None) => clear(&linear.stops),
            (SvgPaint::Solid(color), None) => color.a < 1.0,
        }
}

fn union_bounds(pieces: &[Path]) -> Option<BoxRect> {
    pieces
        .iter()
        .filter_map(Path::control_bounds)
        .map(|bounds| BoxRect {
            x0: f64::from(bounds.x0),
            y0: f64::from(bounds.y0),
            x1: f64::from(bounds.x1),
            y1: f64::from(bounds.y1),
        })
        .reduce(|a, b| BoxRect {
            x0: a.x0.min(b.x0),
            y0: a.y0.min(b.y0),
            x1: a.x1.max(b.x1),
            y1: a.y1.max(b.y1),
        })
}

/// Paints the pieces of one outline. Pieces may overlap, so a translucent
/// paint goes once over their union.
fn push_pieces(
    mut pieces: Vec<Path>,
    bounds: BoxRect,
    translucent: bool,
    fill: &dyn Fn(Path) -> Option<DisplayItemKind>,
    kinds: &mut Vec<DisplayItemKind>,
) {
    if !translucent || pieces.len() <= 1 {
        kinds.extend(pieces.drain(..).filter_map(fill));
        return;
    }
    let Some(area) = bounds.raster() else {
        return;
    };
    let mut rect = PathBuilder::new();
    let corners = [
        [bounds.x0, bounds.y0],
        [bounds.x1, bounds.y0],
        [bounds.x1, bounds.y1],
        [bounds.x0, bounds.y1],
    ];
    if emit_poly_ring(&corners, &mut rect).is_none() {
        return;
    }
    let Some(layer) = fill(rect.finish()) else {
        return;
    };
    kinds.push(DisplayItemKind::AlphaMaskedGroup {
        layers: vec![layer],
        mask_layers: pieces
            .into_iter()
            .map(|path| DisplayItemKind::FillPath {
                path,
                fill_rule: FillRule::NonZero,
                color: LinearColor::WHITE,
            })
            .collect(),
        bounds: area,
    });
}

/// Gradient stops in the raster model, with stops too close to tell apart
/// merged so that the list stays short.
fn raster_stops(stops: &[(f64, Rgba)], alpha_scale: f32) -> Vec<GradientStop> {
    #[allow(clippy::cast_precision_loss)]
    let grid = (MAX_GRADIENT_STOPS / 2) as f64;
    let bucket = |offset: f64| (offset * grid).floor();
    let crowded = stops.len() > MAX_GRADIENT_STOPS;
    stops
        .iter()
        .enumerate()
        .filter(|&(index, &(offset, _))| {
            // The first and last stop of each cell keep hard edges.
            !crowded
                || index == 0
                || bucket(stops[index - 1].0) < bucket(offset)
                || stops
                    .get(index + 1)
                    .is_none_or(|next| bucket(next.0) > bucket(offset))
        })
        .filter_map(|(_, &(offset, rgba))| {
            let mut color = linear_color(rgba)?;
            color.a *= alpha_scale;
            Some(GradientStop {
                offset: offset as f32,
                color,
            })
        })
        .collect()
}

fn paint_to_display_kind(
    path: Path,
    fill_rule: FillRule,
    paint: &SvgPaint,
    radial: Option<&SvgRadialGradient>,
    opacity: f64,
    [left, top]: [f64; 2],
) -> Option<DisplayItemKind> {
    let alpha_scale = (opacity as f32).clamp(0.0, 1.0);
    if alpha_scale <= 0.0 {
        return None;
    }
    if let Some(grad) = radial {
        if !(grad.rx > 0.0 && grad.ry > 0.0 && grad.rx.is_finite() && grad.ry.is_finite()) {
            return None;
        }
        let stops = raster_stops(&grad.stops, alpha_scale);
        if stops.is_empty() {
            return None;
        }
        let (stops, repeating, extent) = apply_spread(stops, grad.spread);
        return Some(DisplayItemKind::FillGradient {
            path,
            fill_rule,
            kind: GradientKind::Radial {
                cx: (left + grad.cx) as f32,
                cy: (top + grad.cy) as f32,
                rx: (grad.rx * extent) as f32,
                ry: (grad.ry * extent) as f32,
            },
            stops,
            repeating,
            space: if grad.linear_rgb {
                GradientSpace::LinearSrgb
            } else {
                GradientSpace::Srgb
            },
        });
    }
    match paint {
        SvgPaint::Solid(rgba) => {
            let mut color = linear_color(*rgba)?;
            color.a *= alpha_scale;
            Some(DisplayItemKind::FillPath {
                path,
                fill_rule,
                color,
            })
        }
        SvgPaint::Linear(grad) => {
            // Spec: SVG 2 §14.2.2 — the gradient projects in gradient space
            // before the bounding-box stretch, so a non-uniform stretch
            // shears the bands. Solve for the device-space line whose
            // perpendicular projection reproduces `t(p)`.
            let (sx, sy, ex, ey) = linear_gradient_device_line(grad);
            let stops = raster_stops(&grad.stops, alpha_scale);
            if stops.is_empty() {
                return None;
            }
            let (stops, repeating, extent) = apply_spread(stops, grad.spread);
            let fx = ex + (ex - sx) * (extent - 1.0);
            let fy = ey + (ey - sy) * (extent - 1.0);
            Some(DisplayItemKind::FillGradient {
                path,
                fill_rule,
                kind: GradientKind::Linear {
                    x0: (left + sx) as f32,
                    y0: (top + sy) as f32,
                    x1: (left + fx) as f32,
                    y1: (top + fy) as f32,
                },
                stops,
                repeating,
                space: if grad.linear_rgb {
                    GradientSpace::LinearSrgb
                } else {
                    GradientSpace::Srgb
                },
            })
        }
    }
}

/// Device-space `(x0, y0, x1, y1)` whose perpendicular projection equals the
/// gradient-space offset `t` of [`SvgLinearGradient`] (SVG 2 §14.2.2).
fn linear_gradient_device_line(grad: &ae_layout::SvgLinearGradient) -> (f64, f64, f64, f64) {
    let u = &grad.units;
    let d0 = grad.end[0] - grad.start[0];
    let d1 = grad.end[1] - grad.start[1];
    let len = d0 * d0 + d1 * d1;
    let naive = (
        grad.start[0] * u.scale_x + u.translate_x,
        grad.start[1] * u.scale_y + u.translate_y,
        grad.end[0] * u.scale_x + u.translate_x,
        grad.end[1] * u.scale_y + u.translate_y,
    );
    if !(len > 0.0 && len.is_finite() && u.scale_x != 0.0 && u.scale_y != 0.0) {
        return naive;
    }
    // t(p) = a*px + b*py + c over device coordinates.
    let a = d0 / (u.scale_x * len);
    let b = d1 / (u.scale_y * len);
    let c =
        -(u.translate_x * a + u.translate_y * b) - (grad.start[0] * d0 + grad.start[1] * d1) / len;
    let norm = a * a + b * b;
    if !(norm > 0.0 && norm.is_finite() && c.is_finite()) {
        return naive;
    }
    let x0 = -c * a / norm;
    let y0 = -c * b / norm;
    (x0, y0, x0 + a / norm, y0 + b / norm)
}

/// Maps an SVG `spreadMethod` onto the raster gradient model.
///
/// Spec: SVG 2 §14.2.2 — `reflect` doubles the gradient vector and mirrors
/// the stops so one repeating period covers a forward and a reverse pass.
fn apply_spread(stops: Vec<GradientStop>, spread: SvgSpread) -> (Vec<GradientStop>, bool, f64) {
    match spread {
        SvgSpread::Pad => (stops, false, 1.0),
        SvgSpread::Repeat => (stops, true, 1.0),
        SvgSpread::Reflect => {
            let mut mirrored = Vec::with_capacity(stops.len() * 2);
            for stop in &stops {
                mirrored.push(GradientStop {
                    offset: stop.offset / 2.0,
                    color: stop.color,
                });
            }
            for stop in stops.iter().rev() {
                mirrored.push(GradientStop {
                    offset: 1.0 - stop.offset / 2.0,
                    color: stop.color,
                });
            }
            (mirrored, true, 2.0)
        }
    }
}

/// Rasterizes a standalone list of [`SvgDraw`] primitives into an RGBA [`Image`].
#[must_use]
pub fn rasterize_svg_draws(width: u32, height: u32, draws: &[SvgDraw]) -> Option<Image> {
    rasterize_svg_draws_with_images(width, height, draws, &|_| None)
}

/// [`rasterize_svg_draws`] with pre-decoded pixels for `<image>` references.
#[must_use]
pub fn rasterize_svg_draws_with_images(
    width: u32,
    height: u32,
    draws: &[SvgDraw],
    images: &(dyn Fn(&SvgImageDraw) -> Option<Arc<Image>> + Sync),
) -> Option<Image> {
    let pixels = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?;
    if pixels == 0 || pixels > MAX_SURFACE_PIXELS {
        return None;
    }
    let mut diagnostics = BuildDiagnostics::default();
    let mut kinds = Vec::new();
    let mut painter = SvgPainter {
        images,
        diagnostics: &mut diagnostics,
    };
    let frame = Frame::viewport(BoxRect {
        x0: 0.0,
        y0: 0.0,
        x1: f64::from(width),
        y1: f64::from(height),
    });
    let depth = nesting(draws);
    if !layers_fit(depth, frame.visible) {
        return None;
    }
    // Lowering and rasterizing recurse over the layers too.
    let mut image = None;
    run_nested(depth, || {
        painter.collect(frame, draws, &mut kinds);
        image = rasterize_kinds(width, height, &kinds);
    });
    image
}

/// Rasterizes display item kinds over transparent black.
fn rasterize_kinds(width: u32, height: u32, kinds: &[DisplayItemKind]) -> Option<Image> {
    let mut filters = FilterPass::new(width, height);
    let commands =
        crate::lower::lower_kinds(kinds, AffineTransform::IDENTITY, &mut filters).ok()?;
    let scene = DisplayScene::new(width, height, LinearColor::TRANSPARENT, commands).ok()?;
    CpuRasterizer::new().rasterize(&scene).ok()
}

fn ops_to_raster_path(
    ops: &[SvgPathOp],
    tx: [f64; 6],
    offset_x: f64,
    offset_y: f64,
) -> Option<Path> {
    let mut builder = PathBuilder::new();
    let map = |pt: [f64; 2]| -> (f32, f32) {
        let x = tx[0] * pt[0] + tx[2] * pt[1] + tx[4] + offset_x;
        let y = tx[1] * pt[0] + tx[3] * pt[1] + tx[5] + offset_y;
        (x as f32, y as f32)
    };
    for op in ops {
        match *op {
            SvgPathOp::MoveTo(p) => {
                let (x, y) = map(p);
                builder.move_to(x, y).ok()?;
            }
            SvgPathOp::LineTo(p) => {
                let (x, y) = map(p);
                builder.line_to(x, y).ok()?;
            }
            SvgPathOp::QuadTo { c, end } => {
                let (cx, cy) = map(c);
                let (x, y) = map(end);
                builder.quad_to(cx, cy, x, y).ok()?;
            }
            SvgPathOp::CubicTo { c1, c2, end } => {
                let (c1x, c1y) = map(c1);
                let (c2x, c2y) = map(c2);
                let (x, y) = map(end);
                builder.cubic_to(c1x, c1y, c2x, c2y, x, y).ok()?;
            }
            SvgPathOp::Close => builder.close(),
        }
    }
    let path = builder.finish();
    (!path.is_empty()).then_some(path)
}

/// Strokes `ops` into `outline`; `None` when it passes the outline's limit or
/// cannot be placed.
fn stroke_ops_to_path(
    ops: &[SvgPathOp],
    tx: [f64; 6],
    [offset_x, offset_y]: [f64; 2],
    stroke: &SvgStroke,
    dashed: bool,
    visible: BoxRect,
    outline: &mut Outline,
) -> Option<()> {
    // Spec: SVG 2 §13.6 — `non-scaling-stroke` keeps the stroke width (and
    // its dash pattern) in device pixels.
    let scale = if stroke.non_scaling {
        1.0
    } else {
        f64::midpoint(tx[0].hypot(tx[1]), tx[2].hypot(tx[3]))
    };
    let half_w = 0.5 * stroke.width * scale;
    if !(half_w > 0.0 && half_w.is_finite()) {
        return Some(());
    }
    let subpaths = flatten_ops_to_subpaths(ops, tx, offset_x, offset_y);
    // Spec: SVG 2 §9.9 — `pathLength` rescales distance-along-the-path, so
    // dash lengths multiply by computed length over the author's length.
    let dash_scale = match stroke.path_length {
        Some(author_length) => {
            let computed: f64 = subpaths
                .iter()
                .map(|(pts, closed)| polyline_length(pts, *closed))
                .sum();
            if computed > 0.0 {
                computed / author_length
            } else {
                scale
            }
        }
        None => scale,
    };
    if dashed && !stroke.dash_array.is_empty() {
        let lengths: Vec<f64> = stroke.dash_array.iter().map(|d| d * dash_scale).collect();
        // Spec: SVG 2 §13.5.7 — a closed subpath dashes along its ring; each
        // dash is an open segment with the stroke's caps.
        let rings: Vec<Vec<[f64; 2]>> = subpaths
            .iter()
            .map(|(pts, closed)| {
                let mut ring = pts.clone();
                if *closed && ring.first() != ring.last() {
                    ring.extend(ring.first().copied());
                }
                ring
            })
            .collect();
        let params = DashStroke {
            lengths: &lengths,
            offset: stroke.dash_offset * dash_scale,
            half_width: half_w,
            miter_limit: stroke.miter_limit,
            cap: stroke.line_cap,
            viewport: [visible.x0, visible.y0, visible.x1, visible.y1],
        };
        match for_each_dash(&rings, &params, &mut |dash, cap| {
            append_stroked_run(dash, false, half_w, stroke, cap, outline)
        }) {
            Dashing::Solid => {}
            Dashing::Stopped => return None,
            Dashing::Done => return Some(()),
        }
    }
    for (pts, closed) in subpaths {
        append_stroked_run(&pts, closed, half_w, stroke, stroke.line_cap, outline)?;
    }
    Some(())
}

/// Strokes one run of points. A run too long for one piece is cut into pieces
/// that share a segment, with flat ends at the cuts.
fn append_stroked_run(
    pts: &[[f64; 2]],
    closed: bool,
    half_w: f64,
    stroke: &SvgStroke,
    cap: SvgLineCap,
    outline: &mut Outline,
) -> Option<()> {
    if pts.len() <= PIECE_POINTS {
        return append_stroked_subpath(pts, closed, half_w, stroke, [cap; 2], outline);
    }
    let mut line = pts.to_vec();
    if closed {
        line.extend_from_slice(&pts[..2]);
    }
    let mut start = 0;
    loop {
        let end = (start + PIECE_POINTS + 2).min(line.len());
        let flat = SvgLineCap::Butt;
        let caps = [
            if start == 0 && !closed { cap } else { flat },
            if end == line.len() && !closed {
                cap
            } else {
                flat
            },
        ];
        append_stroked_subpath(&line[start..end], false, half_w, stroke, caps, outline)?;
        if end == line.len() {
            return Some(());
        }
        start += PIECE_POINTS;
    }
}

/// Total length of one flattened subpath in device pixels.
fn polyline_length(pts: &[[f64; 2]], closed: bool) -> f64 {
    let mut total: f64 = pts
        .windows(2)
        .map(|pair| (pair[1][0] - pair[0][0]).hypot(pair[1][1] - pair[0][1]))
        .sum();
    if closed && let (Some(first), Some(last)) = (pts.first(), pts.last()) {
        total += (first[0] - last[0]).hypot(first[1] - last[1]);
    }
    total
}

fn flatten_ops_to_subpaths(
    ops: &[SvgPathOp],
    tx: [f64; 6],
    offset_x: f64,
    offset_y: f64,
) -> Vec<(Vec<[f64; 2]>, bool)> {
    let map = |pt: [f64; 2]| -> [f64; 2] {
        [
            tx[0] * pt[0] + tx[2] * pt[1] + tx[4] + offset_x,
            tx[1] * pt[0] + tx[3] * pt[1] + tx[5] + offset_y,
        ]
    };
    let mut subpaths: Vec<(Vec<[f64; 2]>, bool)> = Vec::new();
    let mut current: Vec<[f64; 2]> = Vec::new();
    let mut cur_pt = [0.0, 0.0];
    let mut start_pt = [0.0, 0.0];
    for op in ops {
        match *op {
            SvgPathOp::MoveTo(p) => {
                if !current.is_empty() {
                    subpaths.push((std::mem::take(&mut current), false));
                }
                let pt = map(p);
                cur_pt = pt;
                start_pt = pt;
                current.push(pt);
            }
            SvgPathOp::LineTo(p) => {
                let pt = map(p);
                push_distinct(&mut current, pt);
                cur_pt = pt;
            }
            SvgPathOp::QuadTo { c, end } => {
                let c = map(c);
                let end = map(end);
                flatten_quad(cur_pt, c, end, 0, &mut current);
                cur_pt = end;
            }
            SvgPathOp::CubicTo { c1, c2, end } => {
                let c1 = map(c1);
                let c2 = map(c2);
                let end = map(end);
                flatten_cubic(cur_pt, c1, c2, end, 0, &mut current);
                cur_pt = end;
            }
            SvgPathOp::Close => {
                if current.len() >= 2 {
                    if dist(cur_pt, start_pt) > 1e-4 {
                        current.push(start_pt);
                    }
                    subpaths.push((std::mem::take(&mut current), true));
                } else if !current.is_empty() {
                    subpaths.push((std::mem::take(&mut current), false));
                }
                cur_pt = start_pt;
            }
        }
    }
    if !current.is_empty() {
        subpaths.push((current, false));
    }
    subpaths
}

fn push_distinct(pts: &mut Vec<[f64; 2]>, pt: [f64; 2]) {
    if pts.last().is_none_or(|prev| dist(*prev, pt) > 1e-5) {
        pts.push(pt);
    }
}

fn dist(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn flatten_quad(p0: [f64; 2], c: [f64; 2], p2: [f64; 2], depth: u8, out: &mut Vec<[f64; 2]>) {
    let mid_line = [f64::midpoint(p0[0], p2[0]), f64::midpoint(p0[1], p2[1])];
    if depth >= 10 || dist(c, mid_line) <= 0.25 {
        push_distinct(out, p2);
        return;
    }
    let m0 = [f64::midpoint(p0[0], c[0]), f64::midpoint(p0[1], c[1])];
    let m1 = [f64::midpoint(c[0], p2[0]), f64::midpoint(c[1], p2[1])];
    let mid = [f64::midpoint(m0[0], m1[0]), f64::midpoint(m0[1], m1[1])];
    flatten_quad(p0, m0, mid, depth + 1, out);
    flatten_quad(mid, m1, p2, depth + 1, out);
}

fn flatten_cubic(
    p0: [f64; 2],
    c1: [f64; 2],
    c2: [f64; 2],
    p3: [f64; 2],
    depth: u8,
    out: &mut Vec<[f64; 2]>,
) {
    let chord_len = dist(p0, p3);
    let ctrl_len = dist(p0, c1) + dist(c1, c2) + dist(c2, p3);
    if depth >= 10 || (ctrl_len - chord_len) <= 0.15 {
        push_distinct(out, p3);
        return;
    }
    let mid_pt = |a: [f64; 2], b: [f64; 2]| [f64::midpoint(a[0], b[0]), f64::midpoint(a[1], b[1])];
    let m0 = mid_pt(p0, c1);
    let m1 = mid_pt(c1, c2);
    let m2 = mid_pt(c2, p3);
    let n0 = mid_pt(m0, m1);
    let n1 = mid_pt(m1, m2);
    let mid = mid_pt(n0, n1);
    flatten_cubic(p0, m0, n0, mid, depth + 1, out);
    flatten_cubic(mid, n1, m2, p3, depth + 1, out);
}

fn append_stroked_subpath(
    pts: &[[f64; 2]],
    closed: bool,
    half_w: f64,
    stroke: &SvgStroke,
    [start_cap, end_cap]: [SvgLineCap; 2],
    outline: &mut Outline,
) -> Option<()> {
    if pts.len() < 2 {
        return Some(());
    }
    let clean = if closed && pts.len() > 2 && dist(pts[0], *pts.last()?) <= 1e-5 {
        &pts[..pts.len() - 1]
    } else {
        pts
    };
    if clean.len() < 2 {
        return Some(());
    }
    let seg_count = if closed { clean.len() } else { clean.len() - 1 };
    let mut normals = Vec::with_capacity(seg_count);
    let mut dirs = Vec::with_capacity(seg_count);
    for i in 0..seg_count {
        let a = clean[i];
        let b = clean[(i + 1) % clean.len()];
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len = dx.hypot(dy);
        if len <= 1e-9 {
            dirs.push([1.0, 0.0]);
            normals.push([0.0, 1.0]);
        } else {
            let ux = dx / len;
            let uy = dy / len;
            dirs.push([ux, uy]);
            normals.push([-uy, ux]);
        }
    }
    if closed {
        let mut outer = Vec::new();
        let mut inner = Vec::new();
        for i in 0..clean.len() {
            let prev = (i + clean.len() - 1) % clean.len();
            add_join(
                clean[i],
                normals[prev],
                normals[i],
                half_w,
                stroke,
                &mut outer,
            );
            let neg_prev = [-normals[prev][0], -normals[prev][1]];
            let neg_cur = [-normals[i][0], -normals[i][1]];
            add_join(clean[i], neg_cur, neg_prev, half_w, stroke, &mut inner);
        }
        outline.ring(&outer)?;
        inner.reverse();
        outline.ring(&inner)?;
        return Some(());
    }
    let mut ring = Vec::new();
    add_cap(
        clean[0],
        [-dirs[0][0], -dirs[0][1]],
        normals[0],
        half_w,
        start_cap,
        &mut ring,
    );
    for i in 1..clean.len() - 1 {
        add_join(
            clean[i],
            normals[i - 1],
            normals[i],
            half_w,
            stroke,
            &mut ring,
        );
    }
    let last_seg = seg_count - 1;
    let last_pt = clean[clean.len() - 1];
    add_cap(
        last_pt,
        dirs[last_seg],
        [-normals[last_seg][0], -normals[last_seg][1]],
        half_w,
        end_cap,
        &mut ring,
    );
    for i in (1..clean.len() - 1).rev() {
        let neg_cur = [-normals[i][0], -normals[i][1]];
        let neg_prev = [-normals[i - 1][0], -normals[i - 1][1]];
        add_join(clean[i], neg_cur, neg_prev, half_w, stroke, &mut ring);
    }
    outline.ring(&ring)
}

fn add_cap(
    pt: [f64; 2],
    out_dir: [f64; 2],
    normal: [f64; 2],
    half_w: f64,
    cap: SvgLineCap,
    out: &mut Vec<[f64; 2]>,
) {
    let start = [pt[0] - normal[0] * half_w, pt[1] - normal[1] * half_w];
    let end = [pt[0] + normal[0] * half_w, pt[1] + normal[1] * half_w];
    match cap {
        SvgLineCap::Butt => {
            out.push(start);
            out.push(end);
        }
        SvgLineCap::Square => {
            out.push([
                start[0] + out_dir[0] * half_w,
                start[1] + out_dir[1] * half_w,
            ]);
            out.push([end[0] + out_dir[0] * half_w, end[1] + out_dir[1] * half_w]);
        }
        SvgLineCap::Round => {
            const STEPS: usize = 6;
            let a0 = (-normal[1]).atan2(-normal[0]);
            let a1 = normal[1].atan2(normal[0]);
            let mut diff = a1 - a0;
            // Choose direction aligned with `out_dir`.
            let mid_ang = a0 + diff * 0.5;
            if mid_ang.cos() * out_dir[0] + mid_ang.sin() * out_dir[1] < 0.0 {
                diff = if diff > 0.0 {
                    diff - std::f64::consts::TAU
                } else {
                    diff + std::f64::consts::TAU
                };
            }
            for step in 0..=STEPS {
                let ang = a0 + diff * (step as f64 / STEPS as f64);
                out.push([pt[0] + ang.cos() * half_w, pt[1] + ang.sin() * half_w]);
            }
        }
    }
}

fn add_join(
    pt: [f64; 2],
    n0: [f64; 2],
    n1: [f64; 2],
    half_w: f64,
    stroke: &SvgStroke,
    out: &mut Vec<[f64; 2]>,
) {
    let p0 = [pt[0] + n0[0] * half_w, pt[1] + n0[1] * half_w];
    let p1 = [pt[0] + n1[0] * half_w, pt[1] + n1[1] * half_w];
    let dot = (n0[0] * n1[0] + n0[1] * n1[1]).clamp(-1.0, 1.0);
    if dot > 0.999 {
        out.push(p0);
        return;
    }
    let cross = n0[0] * n1[1] - n0[1] * n1[0];
    if cross < 0.0 {
        out.push(p0);
        out.push(p1);
        return;
    }
    match stroke.line_join {
        SvgLineJoin::Bevel => {
            out.push(p0);
            out.push(p1);
        }
        SvgLineJoin::Miter => {
            let sin_half = f64::midpoint(1.0, dot).max(0.0).sqrt();
            if sin_half > 1e-4 && (1.0 / sin_half) <= stroke.miter_limit {
                let sum = [n0[0] + n1[0], n0[1] + n1[1]];
                let len = sum[0].hypot(sum[1]).max(1e-9);
                let scale = half_w / sin_half;
                out.push([
                    pt[0] + (sum[0] / len) * scale,
                    pt[1] + (sum[1] / len) * scale,
                ]);
            } else {
                out.push(p0);
                out.push(p1);
            }
        }
        SvgLineJoin::Round => {
            let a0 = n0[1].atan2(n0[0]);
            let a1 = n1[1].atan2(n1[0]);
            let mut diff = a1 - a0;
            if diff < 0.0 {
                diff += std::f64::consts::TAU;
            }
            let steps = 5usize;
            for step in 0..=steps {
                let ang = a0 + diff * (step as f64 / steps as f64);
                out.push([pt[0] + ang.cos() * half_w, pt[1] + ang.sin() * half_w]);
            }
        }
    }
}

fn emit_poly_ring(ring: &[[f64; 2]], builder: &mut PathBuilder) -> Option<()> {
    let first = *ring.first()?;
    builder.move_to(first[0] as f32, first[1] as f32).ok()?;
    for pt in &ring[1..] {
        builder.line_to(pt[0] as f32, pt[1] as f32).ok()?;
    }
    builder.close();
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ae_layout::{SvgNode, collect_svg_node_draws};

    #[test]
    fn rasterize_svg_alpha_mask_modulates_content_alpha() -> Result<(), String> {
        // Spec: CSS Masking 1 §7 — an alpha mask with `stop-opacity: 0.1` -> `0`
        // attenuates a solid opaque stroke inside the center and fades to 0 at edges.
        let s0 = SvgNode::new(
            "stop",
            &[("stop-color", "#d9d9d9"), ("stop-opacity", "0.1")],
            &[],
        );
        let s1 = SvgNode::new(
            "stop",
            &[
                ("offset", "0.5"),
                ("stop-color", "#d9d9d9"),
                ("stop-opacity", "0"),
            ],
            &[],
        );
        let stops = [s0, s1];
        let rg = SvgNode::new(
            "radialGradient",
            &[
                ("id", "rg"),
                ("cx", "0"),
                ("cy", "0"),
                ("r", "1"),
                ("gradientUnits", "userSpaceOnUse"),
                ("gradientTransform", "translate(50 50) scale(50 50)"),
            ],
            &stops,
        );
        let defs_children = [rg];
        let defs = SvgNode::new("defs", &[], &defs_children);
        let mask_rect = SvgNode::new(
            "rect",
            &[("width", "100"), ("height", "100"), ("fill", "url(#rg)")],
            &[],
        );
        let mask_children = [mask_rect];
        let mask = SvgNode::new(
            "mask",
            &[("id", "m"), ("style", "mask-type:alpha")],
            &mask_children,
        );
        let line = SvgNode::new(
            "rect",
            &[
                ("x", "0"),
                ("y", "45"),
                ("width", "100"),
                ("height", "10"),
                ("fill", "#000000"),
            ],
            &[],
        );
        let group_children = [line];
        let group = SvgNode::new("g", &[("mask", "url(#m)")], &group_children);
        let root_children = [defs, mask, group];
        let svg = SvgNode::new("svg", &[("viewBox", "0 0 100 100")], &root_children);

        let draws = collect_svg_node_draws(&svg, 100.0, 100.0, Rgba::BLACK);
        let img = rasterize_svg_draws(100, 100, &draws).ok_or("rasterize_svg_draws failed")?;
        let center_alpha = img.pixels[(50 * 100 + 50) * 4 + 3];
        let edge_alpha = img.pixels[(50 * 100 + 5) * 4 + 3];
        assert!(
            (15..=40).contains(&center_alpha),
            "expected ~10% alpha at center, got {center_alpha}"
        );
        assert_eq!(
            edge_alpha, 0,
            "expected 0 alpha outside gradient fade radius"
        );
        Ok(())
    }
}
