//! SVG 2 §14.2 and Filter Effects 1 §9.10. Rasterize paint servers in
//! viewport space to a single bounded tile shared by all image backends.

use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::color::{Rgba, linear_to_srgb, srgb_to_linear};
use ae_layout::{
    PhysicalRect, SvgDiffuseLighting, SvgFill, SvgLinearGradient, SvgPaint, SvgRect, SvgSpread,
    ViewportTransform,
};
use ae_raster::scene::{Image, pixel_byte_len};

use super::{
    BoxRect, BuildDiagnostics, DisplayItem, DisplayItemKind, EffectNodeId, ScrollNodeId,
    TransformNodeId,
};
use crate::display::ImageTile;

// Cap the aggregate allocation per display list, including many small SVGs.
const MAX_SURFACE_PIXELS: usize = 16 * 1024 * 1024;
const MAX_COVERAGE_TESTS: usize = 64 * 1024 * 1024;

pub(super) fn surface(
    viewport: BoxRect,
    fill: &SvgFill,
    node: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
) -> Option<DisplayItem> {
    let first = fill.regions.first()?.rect;
    let mut bounds = BoxRect::from_physical(first)?;
    for region in &fill.regions[1..] {
        let r = BoxRect::from_physical(region.rect)?;
        bounds.x0 = bounds.x0.min(r.x0);
        bounds.x1 = bounds.x1.max(r.x1);
        bounds.y0 = bounds.y0.min(r.y0);
        bounds.y1 = bounds.y1.max(r.y1);
    }
    bounds.x0 = bounds.x0.floor().max(0.0);
    bounds.y0 = bounds.y0.floor().max(0.0);
    bounds.x1 = bounds.x1.ceil().min(viewport.width());
    bounds.y1 = bounds.y1.ceil().min(viewport.height());
    if bounds.is_empty() {
        return None;
    }
    let width = bounds.width().ceil() as u32;
    let height = bounds.height().ceil() as u32;
    let count = pixel_byte_len(width, height).ok()?;
    let total = diagnostics.svg_surface_pixels.checked_add(count / 4)?;
    if total > MAX_SURFACE_PIXELS
        || (count / 4).checked_mul(fill.regions.len())? > MAX_COVERAGE_TESTS
    {
        return None;
    }
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(count).ok()?;
    for row in 0..height {
        let y = bounds.y0 + f64::from(row) + 0.5;
        for col in 0..width {
            let x = bounds.x0 + f64::from(col) + 0.5;
            let color = if !fill.regions.iter().any(|rect| contains(*rect, x, y)) {
                Rgba::TRANSPARENT
            } else if let Some(light) = fill.lighting {
                diffuse(&light, &fill.paint, x, y)
            } else {
                sample(&fill.paint, x, y)
            };
            pixels.extend_from_slice(&color.to_u8_rgba());
        }
    }
    let rect = BoxRect {
        x0: bounds.x0 + viewport.x0,
        x1: bounds.x1 + viewport.x0,
        y0: bounds.y0 + viewport.y0,
        y1: bounds.y1 + viewport.y0,
    }
    .raster()?;
    let image = Arc::new(Image::new(width, height, pixels).ok()?);
    diagnostics.svg_surface_pixels = total;
    Some(DisplayItem {
        node,
        kind: DisplayItemKind::Image(ImageTile { rect, image }),
        transform: TransformNodeId::ROOT,
        clip: None,
        effect: EffectNodeId::ROOT,
        scroll: ScrollNodeId::ROOT,
    })
}

fn contains(shape: SvgRect, x: f64, y: f64) -> bool {
    let PhysicalRect {
        x: left,
        y: top,
        width,
        height,
    } = shape.rect;
    let (x, y) = (x - left, y - top);
    if x < 0.0 || x >= width || y < 0.0 || y >= height {
        return false;
    }
    if shape.rx == 0.0 || shape.ry == 0.0 {
        return true;
    }
    let dx = (shape.rx - x.min(width - x)).max(0.0) / shape.rx;
    let dy = (shape.ry - y.min(height - y)).max(0.0) / shape.ry;
    dx * dx + dy * dy <= 1.0
}

fn inverse(t: ViewportTransform, x: f64, y: f64) -> [f64; 2] {
    [
        (x - t.translate_x) / t.scale_x,
        (y - t.translate_y) / t.scale_y,
    ]
}

fn sample(paint: &SvgPaint, x: f64, y: f64) -> Rgba {
    match paint {
        SvgPaint::Solid(color) => *color,
        SvgPaint::Linear(gradient) => gradient_color(gradient, x, y),
    }
}

fn decode(value: f32, linear: bool) -> f64 {
    if linear {
        srgb_to_linear(f64::from(value))
    } else {
        f64::from(value)
    }
}

fn encode(value: f64, linear: bool) -> f32 {
    (if linear { linear_to_srgb(value) } else { value }) as f32
}

/// Spec: SVG 2 §§14.2.2, 14.2.4. Project before bounding-box stretching.
/// Coincident stops take the last stop at that offset.
fn gradient_color(g: &SvgLinearGradient, x: f64, y: f64) -> Rgba {
    let [x, y] = inverse(g.units, x, y);
    let [x0, y0] = g.start;
    let dx = g.end[0] - x0;
    let dy = g.end[1] - y0;
    let length = dx * dx + dy * dy;
    if length == 0.0 {
        return g.stops.last().map_or(Rgba::TRANSPARENT, |last| last.1);
    }
    let t = ((x - x0) * dx + (y - y0) * dy) / length;
    let t = match g.spread {
        SvgSpread::Pad => t.clamp(0.0, 1.0),
        SvgSpread::Repeat => t.rem_euclid(1.0),
        SvgSpread::Reflect => 1.0 - (t.rem_euclid(2.0) - 1.0).abs(),
    };
    let end = g.stops.partition_point(|stop| stop.0 <= t);
    let Some(&(to, b)) = g.stops.get(end) else {
        return g.stops.last().map_or(Rgba::TRANSPARENT, |last| last.1);
    };
    if end == 0 {
        return b;
    }
    let (from, a) = g.stops[end - 1];
    let f = (t - from) / (to - from);
    let channel = |u: f32, v: f32| {
        encode(
            decode(u, g.linear_rgb) * (1.0 - f) + decode(v, g.linear_rgb) * f,
            g.linear_rgb,
        )
    };
    Rgba::new(
        channel(a.r, b.r),
        channel(a.g, b.g),
        channel(a.b, b.b),
        a.a + (b.a - a.a) * f as f32,
    )
}

/// Spec: Filter Effects 1 §9.10. The Sobel matrix separates into a
/// [1,2,1] smoothing vector and a difference. One-sided differences at
/// input boundaries have half the span of the central difference.
fn normal(light: &SvgDiffuseLighting, paint: &SvgPaint, x: f64, y: f64) -> [f64; 3] {
    let r = light.region;
    let xs = [(x - 1.0 >= r.x), true, (x + 1.0 < r.x + r.width)];
    let ys = [(y - 1.0 >= r.y), true, (y + 1.0 < r.y + r.height)];
    let mut height = [[0.0; 3]; 3];
    let delta = [-1.0, 0.0, 1.0];
    for (row, &in_y) in ys.iter().enumerate() {
        for (col, &in_x) in xs.iter().enumerate() {
            let px = x + delta[col];
            let py = y + delta[row];
            if in_x && in_y && contains(light.source, px, py) {
                height[row][col] = light.surface_scale * f64::from(sample(paint, px, py).a);
            }
        }
    }
    let slope = |horizontal: bool, along: [bool; 3], across: [bool; 3]| {
        let start = usize::from(!along[0]);
        let end = 1 + usize::from(along[2]);
        if start == end {
            return 0.0;
        }
        let mut diff = 0.0;
        let mut weight = 0.0;
        for (i, &valid) in across.iter().enumerate() {
            if valid {
                let w = if i == 1 { 2.0 } else { 1.0 };
                let z = |j: usize| {
                    if horizontal {
                        height[i][j]
                    } else {
                        height[j][i]
                    }
                };
                diff += w * (z(end) - z(start));
                weight += w;
            }
        }
        2.0 * diff / ((end - start) as f64 * weight)
    };
    [
        -slope(true, xs, ys) * light.units.scale_x,
        -slope(false, ys, xs) * light.units.scale_y,
        height[1][1],
    ]
}

/// Spec: Filter Effects 1 §§9.10 and 10.2. Diffuse output is opaque.
fn diffuse(light: &SvgDiffuseLighting, paint: &SvgPaint, x: f64, y: f64) -> Rgba {
    let [nx, ny, z] = normal(light, paint, x, y);
    let [u, v] = inverse(light.units, x, y);
    let [lx, ly, lz] = light.light;
    let (dx, dy, dz) = (lx - u, ly - v, lz - z);
    let denominator = (dx * dx + dy * dy + dz * dz).sqrt() * (nx * nx + ny * ny + 1.0).sqrt();
    let intensity = if denominator > 0.0 {
        light.diffuse_constant * ((nx * dx + ny * dy + dz) / denominator).max(0.0)
    } else {
        0.0
    };
    let channel = |c| encode(decode(c, light.linear_rgb) * intensity, light.linear_rgb);
    let c = light.color;
    Rgba::new(channel(c.r), channel(c.g), channel(c.b), 1.0)
}
