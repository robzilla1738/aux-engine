//! SVG 2 §13–§14: vector path draws emitted as ordinary display commands.

use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::color::Rgba;
use ae_layout::{
    SvgDraw, SvgFillRule, SvgLineCap, SvgLineJoin, SvgPaint, SvgPathDraw, SvgPathOp,
    SvgRadialGradient, SvgSpread, SvgStroke,
};
use ae_raster::scene::Image;
use ae_raster::{
    CpuRasterizer, DisplayCommand, DisplayScene, FillRule, GradientKind, GradientSpace,
    GradientStop, LinearColor, Path, PathBuilder,
};

use super::{
    BoxRect, BuildDiagnostics, DisplayItem, DisplayItemKind, EffectNodeId, ScrollNodeId,
    TransformNodeId, linear_color,
};

// Cap the aggregate allocation per display list, including many small SVGs.
pub(super) const MAX_SURFACE_PIXELS: usize = 16 * 1024 * 1024;

/// Device-space destination and content rectangles for an `<image>` draw.
///
/// Spec: SVG 2 §12.3 and §8.7 — `preserveAspectRatio` scales the natural
/// size into the destination, aligning the slack or slicing the overflow.
fn image_draw_rects(
    draw: &ae_layout::SvgImageDraw,
    natural: (f64, f64),
    viewport: BoxRect,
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
    let x0 = t[0] * draw.x + t[4] + viewport.x0;
    let y0 = t[3] * draw.y + t[5] + viewport.y0;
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

/// Emits one SVG `<image>` draw as image display items, clipping the content
/// to the destination rectangle (and any mask) through an alpha-masked group.
pub(super) fn emit_image_draw(
    viewport: BoxRect,
    draw: &ae_layout::SvgImageDraw,
    images: Option<&crate::display::ImagePaintStore>,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) -> bool {
    let Some(store) = images else {
        diagnostics.unresolved_images += 1;
        return false;
    };
    let key = store
        .resolve_url
        .as_ref()
        .and_then(|resolve| resolve(&draw.href))
        .unwrap_or_else(|| draw.href.clone());
    let Some(image) = store.by_url.get(&key) else {
        diagnostics.unresolved_images += 1;
        return false;
    };
    let natural = (f64::from(image.width), f64::from(image.height));
    let Some((dest, content)) = image_draw_rects(draw, natural, viewport) else {
        diagnostics.unresolved_images += 1;
        return false;
    };
    let (Some(dest_rect), Some(content_rect)) = (dest.raster(), content.raster()) else {
        diagnostics.invalid_rects += 1;
        return false;
    };
    let image_kind = DisplayItemKind::Image(crate::display::ImageTile {
        rect: content_rect,
        image: Arc::clone(image),
    });
    #[allow(clippy::cast_possible_truncation)]
    let opacity = (draw.opacity as f32).clamp(0.0, 1.0);
    if opacity <= 0.0 {
        return false;
    }
    let needs_dest_clip = content.x0 < dest.x0 - 1e-6
        || content.y0 < dest.y0 - 1e-6
        || content.x1 > dest.x1 + 1e-6
        || content.y1 > dest.y1 + 1e-6
        || opacity < 1.0;
    let kind = if needs_dest_clip || draw.mask.is_some() {
        // The destination rectangle clips sliced content, and its alpha
        // carries the element opacity into the masked composite.
        let Some(dest_fill) = dest_fill_kind(dest_rect, opacity) else {
            diagnostics.invalid_rects += 1;
            return false;
        };
        let inner = DisplayItemKind::AlphaMaskedGroup {
            layers: vec![image_kind],
            mask_layers: vec![dest_fill],
            bounds: dest_rect,
        };
        if let Some(mask) = &draw.mask {
            let mut mask_layers = Vec::new();
            for mask_draw in mask.iter() {
                let _ = collect_path_draw_kinds(viewport, mask_draw, diagnostics, &mut mask_layers);
            }
            if mask_layers.is_empty() {
                return false;
            }
            DisplayItemKind::AlphaMaskedGroup {
                layers: vec![inner],
                mask_layers,
                bounds: dest_rect,
            }
        } else {
            inner
        }
    } else {
        image_kind
    };
    push_image_item(slot, kind, diagnostics, items);
    overflows_viewport(dest, viewport)
}

fn overflows_viewport(dest: BoxRect, viewport: BoxRect) -> bool {
    dest.x0 < viewport.x0 || dest.y0 < viewport.y0 || dest.x1 > viewport.x1 || dest.y1 > viewport.y1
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

fn push_image_item(
    slot: NodeSlot,
    kind: DisplayItemKind,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    diagnostics.image_items += 1;
    items.push(DisplayItem {
        node: slot,
        kind,
        transform: TransformNodeId::ROOT,
        clip: None,
        effect: EffectNodeId::ROOT,
        scroll: ScrollNodeId::ROOT,
    });
}

pub(super) fn emit_path_draw(
    viewport: BoxRect,
    draw: &SvgPathDraw,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) -> bool {
    let mut kinds = Vec::new();
    let overflows = collect_path_draw_kinds(viewport, draw, diagnostics, &mut kinds);
    for kind in kinds {
        diagnostics.image_items += 1;
        items.push(DisplayItem {
            node: slot,
            kind,
            transform: TransformNodeId::ROOT,
            clip: None,
            effect: EffectNodeId::ROOT,
            scroll: ScrollNodeId::ROOT,
        });
    }
    overflows
}

/// Emits one [`DisplayItemKind::AlphaMaskedGroup`] for a batch of SVG paths
/// sharing an `<mask>` definition (CSS Masking 1 §7).
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_masked_path_group(
    viewport: BoxRect,
    bounds: ae_raster::Rect,
    draws: &[&SvgPathDraw],
    mask_draws: &[SvgPathDraw],
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) -> bool {
    let mut overflows = false;
    let mut layers = Vec::new();
    for draw in draws {
        overflows |= collect_path_draw_kinds(viewport, draw, diagnostics, &mut layers);
    }
    if layers.is_empty() {
        return overflows;
    }
    let mut mask_layers = Vec::new();
    for mask_draw in mask_draws {
        let _ = collect_path_draw_kinds(viewport, mask_draw, diagnostics, &mut mask_layers);
    }
    if mask_layers.is_empty() {
        return overflows;
    }
    diagnostics.image_items += 1;
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::AlphaMaskedGroup {
            layers,
            mask_layers,
            bounds,
        },
        transform: TransformNodeId::ROOT,
        clip: None,
        effect: EffectNodeId::ROOT,
        scroll: ScrollNodeId::ROOT,
    });
    overflows
}

fn collect_path_draw_kinds(
    viewport: BoxRect,
    draw: &SvgPathDraw,
    diagnostics: &mut BuildDiagnostics,
    kinds: &mut Vec<DisplayItemKind>,
) -> bool {
    let mut overflows = false;
    if let Some((paint, rule, opacity)) = &draw.fill
        && let Some(path) = ops_to_raster_path(&draw.ops, draw.transform, viewport.x0, viewport.y0)
    {
        if let Some(bounds) = path.control_bounds() {
            overflows |= f64::from(bounds.x0) < viewport.x0
                || f64::from(bounds.y0) < viewport.y0
                || f64::from(bounds.x1) > viewport.x1
                || f64::from(bounds.y1) > viewport.y1;
        }
        let fill_rule = match rule {
            SvgFillRule::NonZero => FillRule::NonZero,
            SvgFillRule::EvenOdd => FillRule::EvenOdd,
        };
        push_svg_paint_kind(
            path,
            fill_rule,
            paint,
            None,
            *opacity,
            viewport,
            diagnostics,
            kinds,
        );
    } else if let Some((radial, rule, opacity)) = &draw.radial_fill
        && let Some(path) = ops_to_raster_path(&draw.ops, draw.transform, viewport.x0, viewport.y0)
    {
        if let Some(bounds) = path.control_bounds() {
            overflows |= f64::from(bounds.x0) < viewport.x0
                || f64::from(bounds.y0) < viewport.y0
                || f64::from(bounds.x1) > viewport.x1
                || f64::from(bounds.y1) > viewport.y1;
        }
        let fill_rule = match rule {
            SvgFillRule::NonZero => FillRule::NonZero,
            SvgFillRule::EvenOdd => FillRule::EvenOdd,
        };
        push_svg_paint_kind(
            path,
            fill_rule,
            &SvgPaint::Solid(Rgba::TRANSPARENT),
            Some(radial),
            *opacity,
            viewport,
            diagnostics,
            kinds,
        );
    }
    if let Some(stroke) = &draw.stroke
        && stroke.width > 0.0
        && let Some(path) =
            stroke_ops_to_path(&draw.ops, draw.transform, viewport.x0, viewport.y0, stroke)
    {
        if let Some(bounds) = path.control_bounds() {
            overflows |= f64::from(bounds.x0) < viewport.x0
                || f64::from(bounds.y0) < viewport.y0
                || f64::from(bounds.x1) > viewport.x1
                || f64::from(bounds.y1) > viewport.y1;
        }
        push_svg_paint_kind(
            path,
            FillRule::NonZero,
            &stroke.paint,
            stroke.radial.as_ref(),
            stroke.opacity,
            viewport,
            diagnostics,
            kinds,
        );
    }
    overflows
}

#[allow(clippy::too_many_arguments)]
fn push_svg_paint_kind(
    path: Path,
    fill_rule: FillRule,
    paint: &SvgPaint,
    radial: Option<&SvgRadialGradient>,
    opacity: f64,
    viewport: BoxRect,
    diagnostics: &mut BuildDiagnostics,
    kinds: &mut Vec<DisplayItemKind>,
) {
    let Some(kind) = paint_to_display_kind(path, fill_rule, paint, radial, opacity, viewport)
    else {
        diagnostics.unresolved_images += 1;
        return;
    };
    kinds.push(kind);
}

fn paint_to_display_kind(
    path: Path,
    fill_rule: FillRule,
    paint: &SvgPaint,
    radial: Option<&SvgRadialGradient>,
    opacity: f64,
    viewport: BoxRect,
) -> Option<DisplayItemKind> {
    let alpha_scale = (opacity as f32).clamp(0.0, 1.0);
    if alpha_scale <= 0.0 {
        return None;
    }
    if let Some(grad) = radial {
        if !(grad.rx > 0.0 && grad.ry > 0.0 && grad.rx.is_finite() && grad.ry.is_finite()) {
            return None;
        }
        let stops = grad
            .stops
            .iter()
            .filter_map(|(offset, rgba)| {
                let mut color = linear_color(*rgba)?;
                color.a *= alpha_scale;
                Some(GradientStop {
                    offset: *offset as f32,
                    color,
                })
            })
            .collect::<Vec<_>>();
        if stops.is_empty() {
            return None;
        }
        let (stops, repeating, extent) = apply_spread(stops, grad.spread);
        return Some(DisplayItemKind::FillGradient {
            path,
            fill_rule,
            kind: GradientKind::Radial {
                cx: (viewport.x0 + grad.cx) as f32,
                cy: (viewport.y0 + grad.cy) as f32,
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
            let stops = grad
                .stops
                .iter()
                .filter_map(|(offset, rgba)| {
                    let mut color = linear_color(*rgba)?;
                    color.a *= alpha_scale;
                    Some(GradientStop {
                        offset: *offset as f32,
                        color,
                    })
                })
                .collect::<Vec<_>>();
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
                    x0: (viewport.x0 + sx) as f32,
                    y0: (viewport.y0 + sy) as f32,
                    x1: (viewport.x0 + fx) as f32,
                    y1: (viewport.y0 + fy) as f32,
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
    rasterize_svg_draws_with_images(width, height, draws, &std::collections::HashMap::new())
}

/// [`rasterize_svg_draws`] with pre-decoded pixels for `<image>` references
/// (standalone `.svg` documents may only reference `data:` images).
#[must_use]
#[allow(clippy::implicit_hasher)]
pub fn rasterize_svg_draws_with_images(
    width: u32,
    height: u32,
    draws: &[SvgDraw],
    image_pixels: &std::collections::HashMap<String, Arc<Image>>,
) -> Option<Image> {
    if width == 0
        || height == 0
        || usize::try_from(width)
            .ok()?
            .saturating_mul(usize::try_from(height).ok()?)
            > MAX_SURFACE_PIXELS
    {
        return None;
    }
    let viewport = BoxRect {
        x0: 0.0,
        y0: 0.0,
        x1: f64::from(width),
        y1: f64::from(height),
    };
    let mut commands = Vec::new();
    let mut idx = 0;
    while idx < draws.len() {
        if let SvgDraw::Image(image_draw) = &draws[idx] {
            push_image_draw_commands(image_draw, viewport, image_pixels, &mut commands);
            idx += 1;
            continue;
        }
        let SvgDraw::Path(path_draw) = &draws[idx] else {
            idx += 1;
            continue;
        };
        if let Some(filter) = &path_draw.filter {
            let mut end = idx + 1;
            while end < draws.len() {
                if let SvgDraw::Path(next) = &draws[end]
                    && next
                        .filter
                        .as_ref()
                        .is_some_and(|other| Arc::ptr_eq(filter, other))
                {
                    end += 1;
                } else {
                    break;
                }
            }
            let group: Vec<&SvgPathDraw> = draws[idx..end]
                .iter()
                .filter_map(|draw| match draw {
                    SvgDraw::Path(p) => Some(p.as_ref()),
                    SvgDraw::Text(_) | SvgDraw::Image(_) => None,
                })
                .collect();
            let mut scratch = BuildDiagnostics::default();
            if let Some((x0, y0, image)) =
                super::svg_filter::filtered_group_image(viewport, &group, filter, &mut scratch)
                && let Some(rect) = (BoxRect {
                    x0,
                    y0,
                    x1: x0 + f64::from(image.width),
                    y1: y0 + f64::from(image.height),
                })
                .raster()
            {
                commands.push(DisplayCommand::Image {
                    rect,
                    image: Arc::new(image),
                    opacity: 1.0,
                    clip: None,
                });
            }
            idx = end;
            continue;
        }
        if let Some(mask) = &path_draw.mask {
            let mut end = idx + 1;
            while end < draws.len() {
                if let SvgDraw::Path(next) = &draws[end]
                    && next
                        .mask
                        .as_ref()
                        .is_some_and(|other| Arc::ptr_eq(mask, other) || mask == other)
                {
                    end += 1;
                } else {
                    break;
                }
            }
            let mut content_cmds = Vec::new();
            for draw in &draws[idx..end] {
                if let SvgDraw::Path(p) = draw {
                    push_path_draw_commands(p, viewport, &mut content_cmds);
                }
            }
            let mut mask_cmds = Vec::new();
            for mask_draw in mask.iter() {
                push_path_draw_commands(mask_draw, viewport, &mut mask_cmds);
            }
            if !content_cmds.is_empty() && !mask_cmds.is_empty() {
                commands.push(DisplayCommand::BeginLayer);
                commands.extend(content_cmds);
                commands.push(DisplayCommand::BeginAlphaMask);
                commands.extend(mask_cmds);
                commands.push(DisplayCommand::EndAlphaMask);
                commands.push(DisplayCommand::EndLayer {
                    opacity: 1.0,
                    filter: ae_raster::LayerFilter::None,
                });
            }
            idx = end;
            continue;
        }
        push_path_draw_commands(path_draw, viewport, &mut commands);
        idx += 1;
    }
    let scene = DisplayScene::new(width, height, LinearColor::TRANSPARENT, commands).ok()?;
    CpuRasterizer::new().rasterize(&scene).ok()
}

/// Emits one `<image>` draw as display commands, using pre-decoded pixels.
fn push_image_draw_commands(
    draw: &ae_layout::SvgImageDraw,
    viewport: BoxRect,
    image_pixels: &std::collections::HashMap<String, Arc<Image>>,
    commands: &mut Vec<DisplayCommand>,
) {
    let Some(image) = image_pixels.get(&draw.href) else {
        return;
    };
    let natural = (f64::from(image.width), f64::from(image.height));
    let Some((dest, content)) = image_draw_rects(draw, natural, viewport) else {
        return;
    };
    let (Some(dest_rect), Some(content_rect)) = (dest.raster(), content.raster()) else {
        return;
    };
    #[allow(clippy::cast_possible_truncation)]
    let opacity = (draw.opacity as f32).clamp(0.0, 1.0);
    if opacity <= 0.0 {
        return;
    }
    let image_cmd = DisplayCommand::Image {
        rect: content_rect,
        image: Arc::clone(image),
        opacity,
        clip: Some(dest_rect),
    };
    if let Some(mask) = &draw.mask {
        let mut mask_cmds = Vec::new();
        for mask_draw in mask.iter() {
            push_path_draw_commands(mask_draw, viewport, &mut mask_cmds);
        }
        if mask_cmds.is_empty() {
            return;
        }
        commands.push(DisplayCommand::BeginLayer);
        commands.push(image_cmd);
        commands.push(DisplayCommand::BeginAlphaMask);
        commands.extend(mask_cmds);
        commands.push(DisplayCommand::EndAlphaMask);
        commands.push(DisplayCommand::EndLayer {
            opacity: 1.0,
            filter: ae_raster::LayerFilter::None,
        });
    } else {
        commands.push(image_cmd);
    }
}

fn push_path_draw_commands(
    path_draw: &SvgPathDraw,
    viewport: BoxRect,
    commands: &mut Vec<DisplayCommand>,
) {
    if let Some((paint, rule, opacity)) = &path_draw.fill
        && let Some(path) = ops_to_raster_path(&path_draw.ops, path_draw.transform, 0.0, 0.0)
    {
        let fill_rule = match rule {
            SvgFillRule::NonZero => FillRule::NonZero,
            SvgFillRule::EvenOdd => FillRule::EvenOdd,
        };
        if let Some(kind) = paint_to_display_kind(path, fill_rule, paint, None, *opacity, viewport)
            && let Some(cmd) = display_kind_to_command(kind)
        {
            commands.push(cmd);
        }
    } else if let Some((radial, rule, opacity)) = &path_draw.radial_fill
        && let Some(path) = ops_to_raster_path(&path_draw.ops, path_draw.transform, 0.0, 0.0)
    {
        let fill_rule = match rule {
            SvgFillRule::NonZero => FillRule::NonZero,
            SvgFillRule::EvenOdd => FillRule::EvenOdd,
        };
        if let Some(kind) = paint_to_display_kind(
            path,
            fill_rule,
            &SvgPaint::Solid(Rgba::TRANSPARENT),
            Some(radial),
            *opacity,
            viewport,
        ) && let Some(cmd) = display_kind_to_command(kind)
        {
            commands.push(cmd);
        }
    }
    if let Some(stroke) = &path_draw.stroke
        && stroke.width > 0.0
        && let Some(path) =
            stroke_ops_to_path(&path_draw.ops, path_draw.transform, 0.0, 0.0, stroke)
        && let Some(kind) = paint_to_display_kind(
            path,
            FillRule::NonZero,
            &stroke.paint,
            stroke.radial.as_ref(),
            stroke.opacity,
            viewport,
        )
        && let Some(cmd) = display_kind_to_command(kind)
    {
        commands.push(cmd);
    }
}

fn display_kind_to_command(kind: DisplayItemKind) -> Option<DisplayCommand> {
    match kind {
        DisplayItemKind::FillPath {
            path,
            fill_rule,
            color,
        } => Some(DisplayCommand::FillPath {
            path,
            fill_rule,
            color,
            clip: None,
        }),
        DisplayItemKind::FillGradient {
            path,
            fill_rule,
            kind,
            stops,
            repeating,
            space,
        } => Some(DisplayCommand::FillGradient {
            path,
            fill_rule,
            kind,
            stops,
            repeating,
            space,
            clip: None,
        }),
        _ => None,
    }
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

fn stroke_ops_to_path(
    ops: &[SvgPathOp],
    tx: [f64; 6],
    offset_x: f64,
    offset_y: f64,
    stroke: &SvgStroke,
) -> Option<Path> {
    // Spec: SVG 2 §13.6 — `non-scaling-stroke` keeps the stroke width (and
    // its dash pattern) in device pixels.
    let scale = if stroke.non_scaling {
        1.0
    } else {
        f64::midpoint(tx[0].hypot(tx[1]), tx[2].hypot(tx[3]))
    };
    let half_w = 0.5 * stroke.width * scale;
    if !(half_w > 0.0 && half_w.is_finite()) {
        return None;
    }
    let subpaths = flatten_ops_to_subpaths(ops, tx, offset_x, offset_y);
    let mut builder = PathBuilder::new();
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
    let pattern: Vec<f64> = stroke.dash_array.iter().map(|d| d * dash_scale).collect();
    for (pts, closed) in subpaths {
        if pattern.is_empty() {
            append_stroked_subpath(&pts, closed, half_w, stroke, &mut builder)?;
            continue;
        }
        // Spec: SVG 2 §13.5.6 — a closed subpath dashes along its ring; each
        // dash is an open segment with the stroke's caps.
        let mut ring = pts.clone();
        let needs_close = closed
            && match (ring.first(), ring.last()) {
                (Some(a), Some(b)) => (a[0] - b[0]).hypot(a[1] - b[1]) > 0.0,
                _ => false,
            };
        if needs_close {
            ring.extend(ring.first().copied());
        }
        for dash in dash_polyline(&ring, &pattern, stroke.dash_offset * dash_scale) {
            append_stroked_subpath(&dash, false, half_w, stroke, &mut builder)?;
        }
    }
    let path = builder.finish();
    (!path.is_empty()).then_some(path)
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

/// Splits one flattened polyline into the "on" runs of a dash pattern.
///
/// Spec: SVG 2 §13.5.6 — the pattern alternates dash and gap lengths starting
/// at `offset` into the pattern (negative offsets wrap).
fn dash_polyline(pts: &[[f64; 2]], pattern: &[f64], offset: f64) -> Vec<Vec<[f64; 2]>> {
    let total: f64 = pattern.iter().sum();
    if pts.len() < 2 || total <= 0.0 || !total.is_finite() {
        return vec![pts.to_vec()];
    }
    let mut phase = offset.rem_euclid(total);
    let mut index = 0;
    while phase >= pattern[index] {
        phase -= pattern[index];
        index = (index + 1) % pattern.len();
    }
    let mut on = index % 2 == 0;
    let mut remaining = pattern[index] - phase;
    let mut dashes: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut current: Vec<[f64; 2]> = if on { vec![pts[0]] } else { Vec::new() };
    for pair in pts.windows(2) {
        let [a, b] = [pair[0], pair[1]];
        let seg_len = (b[0] - a[0]).hypot(b[1] - a[1]);
        if seg_len <= 0.0 {
            continue;
        }
        let mut consumed = 0.0;
        while seg_len - consumed > remaining {
            consumed += remaining;
            let t = consumed / seg_len;
            let point = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
            if on {
                current.push(point);
                if current.len() > 1 {
                    dashes.push(std::mem::take(&mut current));
                } else {
                    current.clear();
                }
            } else {
                current = vec![point];
            }
            on = !on;
            index = (index + 1) % pattern.len();
            remaining = pattern[index];
            if remaining <= 0.0 {
                // Zero-length entries flip state without advancing.
                on = !on;
                index = (index + 1) % pattern.len();
                remaining = pattern[index].max(1e-9);
            }
        }
        remaining -= seg_len - consumed;
        if on {
            current.push(b);
        }
    }
    if on && current.len() > 1 {
        dashes.push(current);
    }
    dashes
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
    builder: &mut PathBuilder,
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
        emit_poly_ring(&outer, builder)?;
        inner.reverse();
        emit_poly_ring(&inner, builder)?;
        return Some(());
    }
    let mut ring = Vec::new();
    add_cap(
        clean[0],
        [-dirs[0][0], -dirs[0][1]],
        normals[0],
        half_w,
        stroke.line_cap,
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
        stroke.line_cap,
        &mut ring,
    );
    for i in (1..clean.len() - 1).rev() {
        let neg_cur = [-normals[i][0], -normals[i][1]];
        let neg_prev = [-normals[i - 1][0], -normals[i - 1][1]];
        add_join(clean[i], neg_cur, neg_prev, half_w, stroke, &mut ring);
    }
    emit_poly_ring(&ring, builder)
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
