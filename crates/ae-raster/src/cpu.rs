//! Exact deterministic CPU reference rasterizer.
//!
//! This implementation uses ordered IEEE-754 binary32 arithmetic and never calls
//! `mul_add`/FMA. It is the canonical golden oracle for all GPU backends.
//!
//! Spec: Aux Engine SPEC §13 (Exact Deterministic CPU Rasterizer);
//! SVG 2 §9.4.3 (fill rules); Compositing and Blending 1 §5.1 (`source-over`).

use crate::RasterError;
use crate::color::{ColorSpace, LinearColor, PremulLinearColor, srgb_decode, srgb_encode};
use crate::geometry::{Rect, exact_u32_to_f32};
use crate::path::{FillRule, LineSegment, Path};
use crate::scene::{DisplayCommand, DisplayScene, GlyphPlacement, Image};

/// Anti-aliasing sample count per axis used by the canonical rasterizer.
pub const REFERENCE_SAMPLES_PER_AXIS: u32 = 8;
/// Flattening tolerance shared by CPU and hybrid GPU rasterization.
pub const REFERENCE_FLATTEN_TOLERANCE: f32 = 0.0625;

/// Deterministic CPU reference rasterizer.
#[derive(Debug, Default, Clone, Copy)]
pub struct CpuRasterizer;

impl CpuRasterizer {
    /// Creates a reference rasterizer.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Rasterizes a complete display scene with deterministic ordered arithmetic.
    ///
    /// # Errors
    /// Returns validation errors for malformed scene geometry or memory-size overflow.
    pub fn rasterize(&self, scene: &DisplayScene) -> Result<Image, RasterError> {
        scene.validate()?;
        let width = usize::try_from(scene.width)
            .map_err(|_| RasterError::Validation("scene width does not fit usize".into()))?;
        let height = usize::try_from(scene.height)
            .map_err(|_| RasterError::Validation("scene height does not fit usize".into()))?;
        let pixel_count = width
            .checked_mul(height)
            .ok_or_else(|| RasterError::Validation("scene pixel count overflows usize".into()))?;
        let mut stack = vec![vec![
            PremulLinearColor::from_straight(scene.background);
            pixel_count
        ]];

        for command in &scene.commands {
            match command {
                DisplayCommand::BeginLayer | DisplayCommand::BeginClipLayer => {
                    stack.push(vec![
                        PremulLinearColor::from_straight(
                            LinearColor::TRANSPARENT
                        );
                        pixel_count
                    ]);
                }
                DisplayCommand::EndLayer { opacity, filter } => {
                    composite_top_layer(&mut stack, *opacity, *filter, scene.width, scene.height)?;
                }
                DisplayCommand::EndClipLayer {
                    path,
                    fill_rule,
                    clip,
                } => {
                    composite_clip_layer(
                        &mut stack,
                        path,
                        *fill_rule,
                        *clip,
                        scene.width,
                        scene.height,
                    )?;
                }
                drawn => {
                    let frame = current_frame(&mut stack)?;
                    draw_command(frame, scene.width, scene.height, drawn)?;
                }
            }
        }
        if stack.len() != 1 {
            return Err(RasterError::Validation(
                "opacity layer was not closed".into(),
            ));
        }
        let framebuffer = stack
            .pop()
            .ok_or_else(|| RasterError::Validation("raster framebuffer is missing".into()))?;

        let mut pixels = Vec::with_capacity(pixel_count.saturating_mul(4));
        for color in framebuffer {
            pixels.extend_from_slice(&color.to_straight().to_rgba8_srgb());
        }
        Image::new(scene.width, scene.height, pixels)
    }
}

fn current_frame(
    stack: &mut [Vec<PremulLinearColor>],
) -> Result<&mut [PremulLinearColor], RasterError> {
    stack
        .last_mut()
        .map(Vec::as_mut_slice)
        .ok_or_else(|| RasterError::Validation("raster framebuffer is missing".into()))
}

fn composite_clip_layer(
    stack: &mut Vec<Vec<PremulLinearColor>>,
    path: &crate::path::Path,
    fill_rule: FillRule,
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Result<(), RasterError> {
    if stack.len() < 2 {
        return Err(RasterError::Validation(
            "clip layer ended before it began".into(),
        ));
    }
    let Some(layer) = stack.pop() else {
        return Err(RasterError::Validation(
            "clip layer ended before it began".into(),
        ));
    };
    let Some(parent) = stack.last_mut() else {
        return Err(RasterError::Validation(
            "clip layer ended before it began".into(),
        ));
    };
    if parent.len() != layer.len() {
        return Err(RasterError::Validation(
            "clip layer size does not match its parent".into(),
        ));
    }
    let segments = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
    let width_usize = usize::try_from(width)
        .map_err(|_| RasterError::Validation("scene width does not fit usize".into()))?;
    visit_path_coverage(
        &segments,
        fill_rule,
        clip,
        width,
        height,
        |x, y, coverage| {
            let idx = (y as usize) * width_usize + (x as usize);
            let src = layer[idx];
            if src.a > 0.0 {
                parent[idx] = composite_srgb(src.scaled_coverage(coverage), parent[idx]);
            }
            Ok(())
        },
    )
}

fn composite_top_layer(
    stack: &mut Vec<Vec<PremulLinearColor>>,
    opacity: f32,
    filter: crate::scene::LayerFilter,
    width: u32,
    height: u32,
) -> Result<(), RasterError> {
    if stack.len() < 2 {
        return Err(RasterError::Validation(
            "opacity layer ended before it began".into(),
        ));
    }
    let Some(layer) = stack.pop() else {
        return Err(RasterError::Validation(
            "opacity layer ended before it began".into(),
        ));
    };
    let Some(parent) = stack.last_mut() else {
        return Err(RasterError::Validation(
            "opacity layer ended before it began".into(),
        ));
    };
    if parent.len() != layer.len() {
        return Err(RasterError::Validation(
            "opacity layer size does not match its parent".into(),
        ));
    }
    // A blur reads the whole composited layer, so it runs once over the layer
    // buffer before the per-pixel composite (Filter Effects 1 §8.3).
    let mut layer = layer;
    let per_pixel_filter = match filter {
        crate::scene::LayerFilter::Blur { radius } => {
            blur_layer(&mut layer, width, height, radius)?;
            crate::scene::LayerFilter::None
        }
        other => other,
    };
    for (dst, src) in parent.iter_mut().zip(layer) {
        let filtered = apply_layer_filter(src, per_pixel_filter);
        if filtered.a <= 0.0 || opacity <= 0.0 {
            continue;
        }
        *dst = composite_srgb(
            PremulLinearColor {
                r: filtered.r * opacity,
                g: filtered.g * opacity,
                b: filtered.b * opacity,
                a: filtered.a * opacity,
            },
            *dst,
        );
    }
    Ok(())
}

/// A transparent premultiplied linear color.
fn transparent() -> PremulLinearColor {
    PremulLinearColor {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    }
}

/// Applies a separable Gaussian blur to one premultiplied linear-light layer.
///
/// Spec: Filter Effects 1 §8.3 — the `blur()` radius is the Gaussian standard
/// deviation, the filter region outside the layer is transparent, and the
/// result is clipped to the layer's bounds. Three box passes approximate the
/// Gaussian (the standard `boxes-for-gauss` construction); premultiplied linear
/// color makes the convolution commute with alpha, so all four channels blur
/// together.
fn blur_layer(
    layer: &mut [PremulLinearColor],
    width: u32,
    height: u32,
    radius: f32,
) -> Result<(), RasterError> {
    blur_layer_with_edge(layer, width, height, radius, false)
}

fn blur_layer_with_edge(
    layer: &mut [PremulLinearColor],
    width: u32,
    height: u32,
    radius: f32,
    edge_clamp: bool,
) -> Result<(), RasterError> {
    if !radius.is_finite() || radius < 0.0 {
        return Err(RasterError::Validation(format!(
            "blur radius must be finite and non-negative, got {radius}"
        )));
    }
    if radius < 0.5 {
        return Ok(());
    }
    let (Ok(w), Ok(h)) = (usize::try_from(width), usize::try_from(height)) else {
        return Err(RasterError::Validation("layer is too large".into()));
    };
    if w == 0 || h == 0 || layer.len() != w.saturating_mul(h) {
        return Err(RasterError::Validation(
            "blur layer size does not match its bounds".into(),
        ));
    }
    // Standard deviation to an odd box width for a three-pass approximation.
    let ideal = (12.0 * radius * radius / 3.0 + 1.0).sqrt();
    #[allow(clippy::cast_possible_truncation)] // ideal is finite and bounded by layer size
    let mut box_width = (ideal.round() as i64) | 1;
    if box_width < 1 {
        box_width = 1;
    }
    let box_radius = usize::try_from((box_width - 1) / 2).unwrap_or(0);
    if box_radius == 0 {
        return Ok(());
    }
    let mut scratch = vec![transparent(); layer.len()];
    for _ in 0..3 {
        box_pass_horizontal(layer, &mut scratch, w, h, box_radius, edge_clamp);
        box_pass_vertical(&scratch, layer, w, h, box_radius, edge_clamp);
    }
    Ok(())
}

/// One horizontal box pass using a sliding window.
fn box_pass_horizontal(
    source: &[PremulLinearColor],
    destination: &mut [PremulLinearColor],
    width: usize,
    height: usize,
    radius: usize,
    edge_clamp: bool,
) {
    if width == 0 {
        return;
    }
    let window = f32::from(u16::try_from(radius.saturating_mul(2).saturating_add(1)).unwrap_or(1));
    let last = width.saturating_sub(1);
    for y in 0..height {
        let row = y.saturating_mul(width);
        let mut sum = transparent();
        if edge_clamp {
            let left = source[row];
            for _ in 0..radius {
                accumulate(&mut sum, left);
            }
            for sample in 0..=radius {
                accumulate(&mut sum, source[row + sample.min(last)]);
            }
        } else {
            for sample in 0..=radius.min(last) {
                accumulate(&mut sum, source[row.saturating_add(sample)]);
            }
        }
        for x in 0..width {
            destination[row.saturating_add(x)] = PremulLinearColor {
                r: sum.r / window,
                g: sum.g / window,
                b: sum.b / window,
                a: sum.a / window,
            };
            let add_idx = x.saturating_add(radius).saturating_add(1);
            if add_idx < width {
                accumulate(&mut sum, source[row.saturating_add(add_idx)]);
            } else if edge_clamp {
                accumulate(&mut sum, source[row + last]);
            }
            if let Some(removed) = x.checked_sub(radius) {
                subtract(&mut sum, source[row.saturating_add(removed)]);
            } else if edge_clamp {
                subtract(&mut sum, source[row]);
            }
        }
    }
}

/// One vertical box pass using a sliding window.
fn box_pass_vertical(
    source: &[PremulLinearColor],
    destination: &mut [PremulLinearColor],
    width: usize,
    height: usize,
    radius: usize,
    edge_clamp: bool,
) {
    if height == 0 || width == 0 {
        return;
    }
    let window = f32::from(u16::try_from(radius.saturating_mul(2).saturating_add(1)).unwrap_or(1));
    let last = height.saturating_sub(1);
    for x in 0..width {
        let mut sum = transparent();
        if edge_clamp {
            let top = source[x];
            for _ in 0..radius {
                accumulate(&mut sum, top);
            }
            for sample in 0..=radius {
                accumulate(&mut sum, source[sample.min(last) * width + x]);
            }
        } else {
            for sample in 0..=radius.min(last) {
                accumulate(
                    &mut sum,
                    source[sample.saturating_mul(width).saturating_add(x)],
                );
            }
        }
        for y in 0..height {
            destination[y.saturating_mul(width).saturating_add(x)] = PremulLinearColor {
                r: sum.r / window,
                g: sum.g / window,
                b: sum.b / window,
                a: sum.a / window,
            };
            let add_idx = y.saturating_add(radius).saturating_add(1);
            if add_idx < height {
                accumulate(
                    &mut sum,
                    source[add_idx.saturating_mul(width).saturating_add(x)],
                );
            } else if edge_clamp {
                accumulate(&mut sum, source[last * width + x]);
            }
            if let Some(removed) = y.checked_sub(radius) {
                subtract(
                    &mut sum,
                    source[removed.saturating_mul(width).saturating_add(x)],
                );
            } else if edge_clamp {
                subtract(&mut sum, source[x]);
            }
        }
    }
}

fn accumulate(sum: &mut PremulLinearColor, pixel: PremulLinearColor) {
    sum.r += pixel.r;
    sum.g += pixel.g;
    sum.b += pixel.b;
    sum.a += pixel.a;
}

fn subtract(sum: &mut PremulLinearColor, pixel: PremulLinearColor) {
    sum.r -= pixel.r;
    sum.g -= pixel.g;
    sum.b -= pixel.b;
    sum.a -= pixel.a;
}

/// Per-pixel layer filters (`invert()` and `grayscale()`) run on straight
/// gamma-encoded sRGB while preserving alpha. Identity amounts skip the
/// transfer so samples stay bit-exact.
///
/// Spec: CSS Filter Effects Module Level 1 §6 and §9.3.
fn apply_layer_filter(
    src: PremulLinearColor,
    filter: crate::scene::LayerFilter,
) -> PremulLinearColor {
    if src.a <= 0.0 {
        return src;
    }
    let map_rgb = |f: &dyn Fn(f32, f32, f32) -> (f32, f32, f32)| {
        let (sr, sg, sb) = f(src.r / src.a, src.g / src.a, src.b / src.a);
        PremulLinearColor {
            r: sr * src.a,
            g: sg * src.a,
            b: sb * src.a,
            a: src.a,
        }
    };
    match filter {
        crate::scene::LayerFilter::None | crate::scene::LayerFilter::Blur { .. } => src,
        crate::scene::LayerFilter::Invert { amount } => map_rgb(&|r, g, b| {
            (
                crate::color::invert_channel(r, amount),
                crate::color::invert_channel(g, amount),
                crate::color::invert_channel(b, amount),
            )
        }),
        crate::scene::LayerFilter::Grayscale { amount } => {
            map_rgb(&|r, g, b| crate::color::grayscale_rgb(r, g, b, amount))
        }
        crate::scene::LayerFilter::Brightness { amount } => {
            map_rgb(&|r, g, b| crate::color::brightness_rgb(r, g, b, amount))
        }
        crate::scene::LayerFilter::Contrast { amount } => {
            map_rgb(&|r, g, b| crate::color::contrast_rgb(r, g, b, amount))
        }
        crate::scene::LayerFilter::Saturate { amount } => {
            map_rgb(&|r, g, b| crate::color::saturate_rgb(r, g, b, amount))
        }
        crate::scene::LayerFilter::Sepia { amount } => {
            map_rgb(&|r, g, b| crate::color::sepia_rgb(r, g, b, amount))
        }
        crate::scene::LayerFilter::HueRotate { degrees } => {
            map_rgb(&|r, g, b| crate::color::hue_rotate_rgb(r, g, b, degrees))
        }
        crate::scene::LayerFilter::Opacity { amount } => {
            let k = amount.clamp(0.0, 1.0);
            PremulLinearColor {
                r: src.r * k,
                g: src.g * k,
                b: src.b * k,
                a: src.a * k,
            }
        }
    }
}

fn rasterize_rect(
    framebuffer: &mut [PremulLinearColor],
    width: u32,
    height: u32,
    rect: Rect,
    clip: Option<Rect>,
    color_at: impl Fn(f32, f32) -> LinearColor,
) -> Result<(), RasterError> {
    if rect.is_empty() {
        return Ok(());
    }
    let effective = if let Some(clip) = clip {
        let Some(intersection) = rect.intersection(clip) else {
            return Ok(());
        };
        intersection
    } else {
        rect
    };
    let Some((x0, y0, x1, y1)) = effective.pixel_bounds(width, height) else {
        return Ok(());
    };
    for y in y0..y1 {
        for x in x0..x1 {
            let center_x = exact_u32_to_f32(x) + 0.5;
            let center_y = exact_u32_to_f32(y) + 0.5;
            let coverage = rect_coverage(effective, center_x, center_y);
            if coverage == 0.0 {
                continue;
            }
            let color = PremulLinearColor::from_straight(color_at(center_x, center_y))
                .scaled_coverage(coverage);
            blend_pixel(framebuffer, width, x, y, color)?;
        }
    }
    Ok(())
}

fn rasterize_path(
    framebuffer: &mut [PremulLinearColor],
    width: u32,
    height: u32,
    segments: &[LineSegment],
    fill_rule: FillRule,
    color: LinearColor,
    clip: Option<Rect>,
) -> Result<(), RasterError> {
    let premul = PremulLinearColor::from_straight(color);
    visit_path_coverage(
        segments,
        fill_rule,
        clip,
        width,
        height,
        |x, y, coverage| blend_pixel(framebuffer, width, x, y, premul.scaled_coverage(coverage)),
    )
}

fn visit_path_coverage(
    segments: &[LineSegment],
    fill_rule: FillRule,
    clip: Option<Rect>,
    width: u32,
    height: u32,
    mut on_pixel: impl FnMut(u32, u32, f32) -> Result<(), RasterError>,
) -> Result<(), RasterError> {
    if segments.is_empty() {
        return Ok(());
    }
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for segment in segments {
        min_x = min_x.min(segment.from.x).min(segment.to.x);
        min_y = min_y.min(segment.from.y).min(segment.to.y);
        max_x = max_x.max(segment.from.x).max(segment.to.x);
        max_y = max_y.max(segment.from.y).max(segment.to.y);
    }
    let mut bounds = Rect {
        x0: min_x,
        y0: min_y,
        x1: max_x,
        y1: max_y,
    };
    if let Some(clip) = clip {
        let Some(intersection) = bounds.intersection(clip) else {
            return Ok(());
        };
        bounds = intersection;
    }
    let Some((x0, y0, x1, y1)) = bounds.pixel_bounds(width, height) else {
        return Ok(());
    };

    // Per-scanline edge filtering: a segment can only contribute to pixels on
    // the sub-scanlines it crosses, so each sub-scanline evaluates the winding
    // over its active edges instead of every segment in the path. The
    // predicates are the exact half-open rules the per-sample functions use,
    // so coverage is bit-identical to the unfiltered evaluation.
    let samples = usize::try_from(REFERENCE_SAMPLES_PER_AXIS)
        .unwrap_or(1)
        .max(1);
    let mut active: Vec<Vec<&LineSegment>> = vec![Vec::new(); samples];
    let sample_count = REFERENCE_SAMPLES_PER_AXIS.saturating_mul(REFERENCE_SAMPLES_PER_AXIS);
    for y in y0..y1 {
        for (sample_y, bucket) in active.iter_mut().enumerate() {
            let sample_y = u32::try_from(sample_y).unwrap_or(0);
            let py = exact_u32_to_f32(y)
                + ((exact_u32_to_f32(sample_y) + 0.5)
                    / exact_u32_to_f32(REFERENCE_SAMPLES_PER_AXIS));
            bucket.clear();
            for segment in segments {
                let crosses = match fill_rule {
                    FillRule::NonZero => {
                        let (edge_y0, edge_y1) = (segment.from.y, segment.to.y);
                        (edge_y0 <= py && edge_y1 > py) || (edge_y1 <= py && edge_y0 > py)
                    }
                    FillRule::EvenOdd => (segment.from.y <= py) != (segment.to.y <= py),
                };
                if crosses {
                    bucket.push(segment);
                }
            }
        }
        for x in x0..x1 {
            let mut covered = 0_u32;
            for (sample_y, bucket) in active.iter().enumerate() {
                if bucket.is_empty() {
                    continue;
                }
                let sample_y = u32::try_from(sample_y).unwrap_or(0);
                let py = exact_u32_to_f32(y)
                    + ((exact_u32_to_f32(sample_y) + 0.5)
                        / exact_u32_to_f32(REFERENCE_SAMPLES_PER_AXIS));
                for sample_x in 0..REFERENCE_SAMPLES_PER_AXIS {
                    let px = exact_u32_to_f32(x)
                        + ((exact_u32_to_f32(sample_x) + 0.5)
                            / exact_u32_to_f32(REFERENCE_SAMPLES_PER_AXIS));
                    let in_clip = clip.is_none_or(|clip| {
                        px >= clip.x0 && px < clip.x1 && py >= clip.y0 && py < clip.y1
                    });
                    if in_clip && sample_is_filled_refs(px, py, bucket, fill_rule) {
                        covered += 1;
                    }
                }
            }
            let coverage = exact_u32_to_f32(covered) / exact_u32_to_f32(sample_count);
            if coverage == 0.0 {
                continue;
            }
            on_pixel(x, y, coverage)?;
        }
    }
    Ok(())
}

/// Origin and width of the coverage buffer that holds one glyph run.
struct CoverageSpan {
    column: u32,
    row: u32,
    width: u32,
}

/// One glyph mask placed on the device grid, clipped to the framebuffer.
struct PlacedGlyph<'a> {
    mask: &'a crate::glyph::GlyphMask,
    origin_x: f32,
    origin_y: f32,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

/// Composites one placed glyph run over the framebuffer.
///
/// Masks in one run share a uniform color (group opacity is already baked into
/// that color by the painter). Their coverages are source-over combined first,
/// then the color blends once. Blending each glyph on its own would source-over
/// the group opacity at every overlap.
///
/// Each mask is sampled bilinearly at the destination pixel centers, so a
/// fractional pen position keeps its subpixel phase instead of snapping to a whole
/// pixel (see [`crate::glyph`]).
///
/// Spec: Compositing and Blending Level 1 §5.1 (`source-over`); CSS Color 3 §3.2
/// (opacity applies to the element as one group).
fn rasterize_glyph_run(
    framebuffer: &mut [PremulLinearColor],
    width: u32,
    height: u32,
    glyphs: &[GlyphPlacement],
    color: LinearColor,
    clip: Option<Rect>,
) -> Result<(), RasterError> {
    let mut placed = Vec::new();
    for glyph in glyphs {
        if let Some(span) = place_glyph(glyph, clip, width, height)? {
            placed.push(span);
        }
    }
    let Some((x0, y0, x1, y1)) = union_span(&placed) else {
        return Ok(());
    };
    let premultiplied = PremulLinearColor::from_straight(color);
    // A zero-alpha run cannot change a pixel. Non-finite origins were already rejected.
    if premultiplied.a <= 0.0 {
        return Ok(());
    }
    let span_w = x1 - x0;
    let span_h = y1 - y0;
    let len = usize::try_from(span_w)
        .ok()
        .and_then(|w| usize::try_from(span_h).ok()?.checked_mul(w))
        .ok_or_else(|| RasterError::Validation("glyph coverage buffer overflows usize".into()))?;
    let mut coverage = vec![0.0_f32; len];
    let span = CoverageSpan {
        column: x0,
        row: y0,
        width: span_w,
    };
    for glyph in &placed {
        accumulate_glyph_coverage(&mut coverage, &span, glyph, clip)?;
    }
    for y in y0..y1 {
        for x in x0..x1 {
            let sample = coverage_at(&coverage, x - x0, y - y0, span_w)?;
            if sample == 0.0 {
                continue;
            }
            blend_pixel(
                framebuffer,
                width,
                x,
                y,
                premultiplied.scaled_coverage(sample),
            )?;
        }
    }
    Ok(())
}

/// Resolves one glyph onto the pixels it can touch.
///
/// Empty masks are skipped. A non-finite pen is rejected before any pixel is written.
fn place_glyph(
    glyph: &GlyphPlacement,
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Result<Option<PlacedGlyph<'_>>, RasterError> {
    let mask = glyph.mask.as_ref();
    if mask.is_empty() {
        return Ok(None);
    }
    let origin_x = glyph.x + mask_offset(mask.left);
    let origin_y = glyph.y + mask_offset(mask.top);
    if !origin_x.is_finite() || !origin_y.is_finite() {
        return Err(RasterError::Validation(
            "glyph placement resolves to a non-finite origin".into(),
        ));
    }
    let mut bounds = Rect {
        x0: origin_x - 1.0,
        y0: origin_y - 1.0,
        x1: origin_x + exact_u32_to_f32(mask.width) + 1.0,
        y1: origin_y + exact_u32_to_f32(mask.height) + 1.0,
    };
    if let Some(clip) = clip {
        let Some(intersection) = bounds.intersection(clip) else {
            return Ok(None);
        };
        bounds = intersection;
    }
    let Some((x0, y0, x1, y1)) = bounds.pixel_bounds(width, height) else {
        return Ok(None);
    };
    Ok(Some(PlacedGlyph {
        mask,
        origin_x,
        origin_y,
        x0,
        y0,
        x1,
        y1,
    }))
}

/// Pixel span covering every placed glyph. `None` when nothing was placed.
fn union_span(placed: &[PlacedGlyph<'_>]) -> Option<(u32, u32, u32, u32)> {
    let first = placed.first()?;
    let mut x0 = first.x0;
    let mut y0 = first.y0;
    let mut x1 = first.x1;
    let mut y1 = first.y1;
    for glyph in placed.iter().skip(1) {
        x0 = x0.min(glyph.x0);
        y0 = y0.min(glyph.y0);
        x1 = x1.max(glyph.x1);
        y1 = y1.max(glyph.y1);
    }
    Some((x0, y0, x1, y1))
}

/// Source-over one glyph's mask into the run's coverage buffer.
///
/// `acc = acc + c * (1 - acc)`. Identical ink is commutative, so glyph order does
/// not change the combined coverage of one uniform color.
fn accumulate_glyph_coverage(
    coverage: &mut [f32],
    span: &CoverageSpan,
    glyph: &PlacedGlyph<'_>,
    clip: Option<Rect>,
) -> Result<(), RasterError> {
    for y in glyph.y0..glyph.y1 {
        let center_y = exact_u32_to_f32(y) + 0.5;
        if clip.is_some_and(|clip| center_y < clip.y0 || center_y >= clip.y1) {
            continue;
        }
        for x in glyph.x0..glyph.x1 {
            let center_x = exact_u32_to_f32(x) + 0.5;
            if clip.is_some_and(|clip| center_x < clip.x0 || center_x >= clip.x1) {
                continue;
            }
            let sample = glyph
                .mask
                .sample(center_x - glyph.origin_x, center_y - glyph.origin_y);
            if sample == 0.0 {
                continue;
            }
            let slot = coverage_slot(coverage, x - span.column, y - span.row, span.width)?;
            *slot += sample * (1.0 - *slot);
        }
    }
    Ok(())
}

/// Coverage stored for one pixel of the run's union span.
fn coverage_at(
    coverage: &[f32],
    local_x: u32,
    local_y: u32,
    span_w: u32,
) -> Result<f32, RasterError> {
    let index = coverage_index(local_x, local_y, span_w)?;
    coverage.get(index).copied().ok_or_else(|| {
        RasterError::Validation("glyph coverage index outside the run buffer".into())
    })
}

/// Mutable coverage for one pixel of the run's union span.
fn coverage_slot(
    coverage: &mut [f32],
    local_x: u32,
    local_y: u32,
    span_w: u32,
) -> Result<&mut f32, RasterError> {
    let index = coverage_index(local_x, local_y, span_w)?;
    coverage.get_mut(index).ok_or_else(|| {
        RasterError::Validation("glyph coverage index outside the run buffer".into())
    })
}

fn coverage_index(local_x: u32, local_y: u32, span_w: u32) -> Result<usize, RasterError> {
    let x = usize::try_from(local_x)
        .map_err(|_| RasterError::Validation("glyph coverage x does not fit usize".into()))?;
    let y = usize::try_from(local_y)
        .map_err(|_| RasterError::Validation("glyph coverage y does not fit usize".into()))?;
    let width = usize::try_from(span_w)
        .map_err(|_| RasterError::Validation("glyph coverage width does not fit usize".into()))?;
    y.checked_mul(width)
        .and_then(|row| row.checked_add(x))
        .ok_or_else(|| RasterError::Validation("glyph coverage index overflows usize".into()))
}

/// Converts a mask offset to binary32. Mask edges are bounded by the atlas, so the
/// integer is exactly representable.
#[inline]
fn mask_offset(value: i32) -> f32 {
    #[allow(clippy::cast_precision_loss)] // bounded by the glyph atlas edge limit
    let converted = value as f32;
    converted
}

/// Spec: CSS Backgrounds 3 §2.4. Keep the tile origin fixed when clipping.
/// Euclidean remainder also handles pixels to the left or above the origin.
fn image_sample(center: f32, origin: f32, span: f32, pixels: f32, repeat: bool) -> f32 {
    let offset = center - origin;
    let distance = if repeat {
        offset.rem_euclid(span)
    } else {
        offset
    };
    (distance / span * pixels).floor().clamp(0.0, pixels - 1.0)
}

/// Blits an sRGB image over the destination rect with nearest-neighbour
/// sampling, premultiplied source-over compositing, and an effect opacity.
///
/// Spec: CSS Images 3 §5.3 (default object sizing maps the whole image onto
/// the destination); Compositing and Blending Level 1 §5.1 (`source-over`).
#[allow(clippy::too_many_arguments)]
fn rasterize_image(
    framebuffer: &mut [PremulLinearColor],
    width: u32,
    height: u32,
    rect: Rect,
    tile: Option<Rect>,
    image: &Image,
    opacity: f32,
    clip: Option<Rect>,
) -> Result<(), RasterError> {
    if opacity == 0.0 {
        return Ok(());
    }
    let mut bounds = rect;
    if let Some(clip) = clip {
        let Some(intersection) = bounds.intersection(clip) else {
            return Ok(());
        };
        bounds = intersection;
    }
    let Some((x0, y0, x1, y1)) = bounds.pixel_bounds(width, height) else {
        return Ok(());
    };
    let repeat = tile.is_some();
    let clip = if repeat { Some(bounds) } else { clip };
    let destination = tile.unwrap_or(rect);
    let dest_w = destination.width();
    let dest_h = destination.height();
    if !dest_w.is_finite() || !dest_h.is_finite() || dest_w <= 0.0 || dest_h <= 0.0 {
        return Ok(());
    }
    let src_w = exact_u32_to_f32(image.width);
    let src_h = exact_u32_to_f32(image.height);
    for y in y0..y1 {
        let center_y = exact_u32_to_f32(y) + 0.5;
        if clip.is_some_and(|clip| center_y < clip.y0 || center_y >= clip.y1) {
            continue;
        }
        let src_y = image_sample(center_y, destination.y0, dest_h, src_h, repeat);
        for x in x0..x1 {
            let center_x = exact_u32_to_f32(x) + 0.5;
            if clip.is_some_and(|clip| center_x < clip.x0 || center_x >= clip.x1) {
                continue;
            }
            let src_x = image_sample(center_x, destination.x0, dest_w, src_w, repeat);
            // `src_x`/`src_y` are clamped to `[0, dimension - 1]` above, so the
            // casts below are non-negative by construction.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let (sx, sy) = (src_x as u32, src_y as u32);
            let Some(pixel) = image.pixel(sx, sy) else {
                continue;
            };
            let color = crate::color::Color::srgb(
                f32::from(pixel[0]) / 255.0,
                f32::from(pixel[1]) / 255.0,
                f32::from(pixel[2]) / 255.0,
                f32::from(pixel[3]) / 255.0 * opacity,
            )
            .map_err(|_| RasterError::Validation("image pixel is not representable".into()))?;
            blend_pixel(
                framebuffer,
                width,
                x,
                y,
                PremulLinearColor::from_straight(color.to_linear_srgb()),
            )?;
        }
    }
    Ok(())
}

/// Draws one display-list command into the working framebuffer.
///
/// Split from [`CpuRasterizer::rasterize`] so the top-level loop stays a
/// readable dispatch instead of one long function.
fn draw_command(
    framebuffer: &mut [PremulLinearColor],
    width: u32,
    height: u32,
    command: &DisplayCommand,
) -> Result<(), RasterError> {
    match command {
        DisplayCommand::SolidRect { rect, color, clip } => {
            rasterize_rect(framebuffer, width, height, *rect, *clip, |_, _| *color)?;
        }
        DisplayCommand::LinearGradientRect {
            rect,
            gradient,
            clip,
        } => {
            draw_linear_gradient_rect(framebuffer, width, height, *rect, gradient, *clip)?;
        }
        DisplayCommand::FillPath {
            path,
            fill_rule,
            color,
            clip,
        } => {
            let segments = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
            rasterize_path(
                framebuffer,
                width,
                height,
                &segments,
                *fill_rule,
                *color,
                *clip,
            )?;
        }
        DisplayCommand::FillGradient {
            path,
            fill_rule,
            kind,
            stops,
            repeating,
            space,
            clip,
        } => {
            draw_fill_gradient(
                framebuffer,
                width,
                height,
                path,
                *fill_rule,
                *kind,
                stops,
                *repeating,
                *space,
                *clip,
            )?;
        }
        DisplayCommand::BackdropFilter {
            rect,
            mask,
            filters,
            clip,
        } => rasterize_backdrop_filter(
            framebuffer,
            width,
            height,
            *rect,
            mask.as_ref(),
            filters,
            *clip,
        )?,
        DisplayCommand::GlyphRun {
            glyphs,
            color,
            clip,
        } => {
            rasterize_glyph_run(framebuffer, width, height, glyphs, *color, *clip)?;
        }
        DisplayCommand::Image { .. } | DisplayCommand::RepeatedImage { .. } => {
            draw_image_command(framebuffer, width, height, command)?;
        }
        DisplayCommand::BeginLayer
        | DisplayCommand::EndLayer { .. }
        | DisplayCommand::BeginClipLayer
        | DisplayCommand::EndClipLayer { .. } => {
            return Err(RasterError::Validation(
                "opacity and clip layers are applied around drawing commands".into(),
            ));
        }
    }
    Ok(())
}

fn draw_image_command(
    framebuffer: &mut [PremulLinearColor],
    width: u32,
    height: u32,
    command: &DisplayCommand,
) -> Result<(), RasterError> {
    match command {
        DisplayCommand::Image {
            rect,
            image,
            opacity,
            clip,
        } => rasterize_image(
            framebuffer,
            width,
            height,
            *rect,
            None,
            image,
            *opacity,
            *clip,
        ),
        DisplayCommand::RepeatedImage {
            rect,
            tile,
            image,
            opacity,
            clip,
        } => rasterize_image(
            framebuffer,
            width,
            height,
            *rect,
            Some(*tile),
            image,
            *opacity,
            *clip,
        ),
        _ => Ok(()),
    }
}

fn draw_linear_gradient_rect(
    framebuffer: &mut [PremulLinearColor],
    width: u32,
    height: u32,
    rect: Rect,
    gradient: &crate::scene::LinearGradient,
    clip: Option<Rect>,
) -> Result<(), RasterError> {
    gradient.validate()?;
    rasterize_rect(framebuffer, width, height, rect, clip, |x, y| {
        gradient_color(
            gradient.x0,
            gradient.y0,
            gradient.x1,
            gradient.y1,
            gradient.start_color,
            gradient.end_color,
            gradient.start_pos,
            gradient.end_pos,
            gradient.interpolation,
            x,
            y,
        )
    })
}

fn rasterize_backdrop_filter(
    framebuffer: &mut [PremulLinearColor],
    width: u32,
    height: u32,
    rect: Rect,
    mask: Option<&crate::path::Path>,
    filters: &[crate::scene::LayerFilter],
    clip: Option<Rect>,
) -> Result<(), RasterError> {
    if rect.is_empty() || filters.is_empty() {
        return Ok(());
    }
    let effective = if let Some(clip) = clip {
        let Some(intersection) = rect.intersection(clip) else {
            return Ok(());
        };
        intersection
    } else {
        rect
    };
    let Some((dx0, dy0, dx1, dy1)) = effective.pixel_bounds(width, height) else {
        return Ok(());
    };
    let max_blur = filters
        .iter()
        .filter_map(|f| match f {
            crate::scene::LayerFilter::Blur { radius } => Some(*radius),
            _ => None,
        })
        .fold(0.0_f32, f32::max);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let pad = if max_blur >= 0.5 {
        (max_blur * 1.5).ceil().min(96.0) as u32
    } else {
        0
    };
    let sx0 = dx0.saturating_sub(pad);
    let sy0 = dy0.saturating_sub(pad);
    let sx1 = dx1.saturating_add(pad).min(width);
    let sy1 = dy1.saturating_add(pad).min(height);
    let sw = sx1.saturating_sub(sx0);
    let sh = sy1.saturating_sub(sy0);
    if sw == 0 || sh == 0 {
        return Ok(());
    }
    let fb_w = usize::try_from(width)
        .map_err(|_| RasterError::Validation("scene width does not fit usize".into()))?;
    let buf_width = usize::try_from(sw)
        .map_err(|_| RasterError::Validation("backdrop width does not fit usize".into()))?;
    let buf_height = usize::try_from(sh)
        .map_err(|_| RasterError::Validation("backdrop height does not fit usize".into()))?;
    let mut buf = Vec::with_capacity(buf_width.saturating_mul(buf_height));
    for py in sy0..sy1 {
        let row_start = (py as usize) * fb_w + (sx0 as usize);
        let row_end = row_start + buf_width;
        buf.extend_from_slice(&framebuffer[row_start..row_end]);
    }
    for &filter in filters {
        match filter {
            crate::scene::LayerFilter::Blur { radius } => {
                blur_layer_with_edge(&mut buf, sw, sh, radius, true)?;
            }
            other => {
                for px in &mut buf {
                    *px = apply_layer_filter(*px, other);
                }
            }
        }
    }
    let write_back = |fb: &mut [PremulLinearColor], x: u32, y: u32, cov: f32| {
        if cov <= 0.0 {
            return;
        }
        let fb_idx = (y as usize) * fb_w + (x as usize);
        let buf_idx = ((y - sy0) as usize) * buf_width + ((x - sx0) as usize);
        let filtered = buf[buf_idx];
        let orig = fb[fb_idx];
        let inv = 1.0 - cov;
        fb[fb_idx] = PremulLinearColor {
            r: orig.r * inv + filtered.r * cov,
            g: orig.g * inv + filtered.g * cov,
            b: orig.b * inv + filtered.b * cov,
            a: orig.a * inv + filtered.a * cov,
        };
    };
    if let Some(path) = mask {
        let segments = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
        visit_path_coverage(
            &segments,
            FillRule::NonZero,
            Some(effective),
            width,
            height,
            |x, y, cov| {
                write_back(framebuffer, x, y, cov);
                Ok(())
            },
        )?;
    } else {
        for y in dy0..dy1 {
            for x in dx0..dx1 {
                let cx = exact_u32_to_f32(x) + 0.5;
                let cy = exact_u32_to_f32(y) + 0.5;
                let cov = rect_coverage(effective, cx, cy);
                write_back(framebuffer, x, y, cov);
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_fill_gradient(
    framebuffer: &mut [PremulLinearColor],
    width: u32,
    height: u32,
    path: &Path,
    fill_rule: FillRule,
    kind: crate::scene::GradientKind,
    stops: &[crate::scene::GradientStop],
    repeating: bool,
    space: crate::scene::GradientSpace,
    clip: Option<Rect>,
) -> Result<(), RasterError> {
    let segments = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
    visit_path_coverage(
        &segments,
        fill_rule,
        clip,
        width,
        height,
        |x, y, coverage| {
            let cx = exact_u32_to_f32(x) + 0.5;
            let cy = exact_u32_to_f32(y) + 0.5;
            let color = sample_multi_gradient(kind, stops, repeating, space, cx, cy);
            blend_pixel(
                framebuffer,
                width,
                x,
                y,
                PremulLinearColor::from_straight(color).scaled_coverage(coverage),
            )
        },
    )
}

fn sample_multi_gradient(
    kind: crate::scene::GradientKind,
    stops: &[crate::scene::GradientStop],
    repeating: bool,
    space: crate::scene::GradientSpace,
    x: f32,
    y: f32,
) -> LinearColor {
    if stops.is_empty() {
        return LinearColor::TRANSPARENT;
    }
    let mut t = match kind {
        crate::scene::GradientKind::Linear { x0, y0, x1, y1 } => {
            let dx = x1 - x0;
            let dy = y1 - y0;
            let len_sq = dx * dx + dy * dy;
            if len_sq == 0.0 {
                1.0
            } else {
                ((x - x0) * dx + (y - y0) * dy) / len_sq
            }
        }
        crate::scene::GradientKind::Radial { cx, cy, rx, ry } => {
            if rx <= 0.0 || ry <= 0.0 {
                if (x - cx).abs() < 1e-6 && (y - cy).abs() < 1e-6 {
                    0.0
                } else {
                    1.0
                }
            } else {
                let nx = (x - cx) / rx;
                let ny = (y - cy) / ry;
                (nx * nx + ny * ny).sqrt()
            }
        }
        crate::scene::GradientKind::Conic { cx, cy, angle_rad } => {
            let raw = (x - cx).atan2(-(y - cy)) - angle_rad;
            raw.rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU
        }
    };
    let first = stops[0].offset;
    let last = stops[stops.len() - 1].offset;
    if repeating {
        let span = last - first;
        if span > 1e-6 {
            t = first + (t - first).rem_euclid(span);
        } else {
            return stops[stops.len() - 1].color;
        }
    }
    if t <= first {
        return stops[0].color;
    }
    if t >= last {
        return stops[stops.len() - 1].color;
    }
    let end_idx = stops.partition_point(|s| s.offset <= t);
    if end_idx == 0 {
        return stops[0].color;
    }
    if end_idx >= stops.len() {
        return stops[stops.len() - 1].color;
    }
    let s0 = stops[end_idx - 1];
    let s1 = stops[end_idx];
    let local_t = if s1.offset > s0.offset {
        ((t - s0.offset) / (s1.offset - s0.offset)).clamp(0.0, 1.0)
    } else {
        1.0
    };
    interpolate_gradient_colors(s0.color, s1.color, local_t, space)
}

fn interpolate_gradient_colors(
    start: LinearColor,
    end: LinearColor,
    factor: f32,
    space: crate::scene::GradientSpace,
) -> LinearColor {
    let alpha = start.a + (end.a - start.a) * factor;
    if alpha <= 0.0 {
        return LinearColor::TRANSPARENT;
    }
    match space {
        crate::scene::GradientSpace::Srgb | crate::scene::GradientSpace::LinearSrgb => {
            let encoded = space == crate::scene::GradientSpace::Srgb;
            let encode_premul = |c: LinearColor| {
                let (red, green, blue) = if encoded {
                    (srgb_encode(c.r), srgb_encode(c.g), srgb_encode(c.b))
                } else {
                    (c.r, c.g, c.b)
                };
                [red * c.a, green * c.a, blue * c.a]
            };
            let first = encode_premul(start);
            let second = encode_premul(end);
            let channel = |idx: usize| {
                let straight = (first[idx] + (second[idx] - first[idx]) * factor) / alpha;
                if encoded {
                    srgb_decode(straight)
                } else {
                    straight
                }
            };
            LinearColor {
                r: channel(0),
                g: channel(1),
                b: channel(2),
                a: alpha,
            }
        }
        crate::scene::GradientSpace::Oklab => {
            let [l0, a0, b0] = linear_srgb_to_oklab(start.r, start.g, start.b);
            let [l1, a1, b1] = linear_srgb_to_oklab(end.r, end.g, end.b);
            let pl0 = l0 * start.a;
            let pa0 = a0 * start.a;
            let pb0 = b0 * start.a;
            let pl1 = l1 * end.a;
            let pa1 = a1 * end.a;
            let pb1 = b1 * end.a;
            let lightness = (pl0 + (pl1 - pl0) * factor) / alpha;
            let ca = (pa0 + (pa1 - pa0) * factor) / alpha;
            let cb = (pb0 + (pb1 - pb0) * factor) / alpha;
            let (red, green, blue) = oklab_to_linear_srgb(lightness, ca, cb);
            LinearColor {
                r: red.clamp(0.0, 1.0),
                g: green.clamp(0.0, 1.0),
                b: blue.clamp(0.0, 1.0),
                a: alpha,
            }
        }
    }
}

#[allow(clippy::many_single_char_names)]
fn linear_srgb_to_oklab(r: f32, g: f32, b: f32) -> [f32; 3] {
    let l = 0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b;
    let m = 0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b;
    let s = 0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b;
    let l_ = l.cbrt();
    let m_ = m.cbrt();
    let s_ = s.cbrt();
    [
        0.210_454_26 * l_ + 0.793_617_8 * m_ - 0.004_072_047 * s_,
        1.977_998_5 * l_ - 2.428_592_2 * m_ + 0.450_593_7 * s_,
        0.025_904_037 * l_ + 0.782_771_77 * m_ - 0.808_675_77 * s_,
    ]
}

fn oklab_to_linear_srgb(l: f32, a: f32, b: f32) -> (f32, f32, f32) {
    let l_ = l + 0.396_337_78 * a + 0.215_803_76 * b;
    let m_ = l - 0.105_561_346 * a - 0.063_854_17 * b;
    let s_ = l - 0.089_484_18 * a - 1.291_485_5 * b;
    let lv = l_ * l_ * l_;
    let mv = m_ * m_ * m_;
    let sv = s_ * s_ * s_;
    (
        4.076_741_7 * lv - 3.307_711_6 * mv + 0.230_969_94 * sv,
        -1.268_438 * lv + 2.609_757_4 * mv - 0.341_319_38 * sv,
        -0.004_196_086 * lv - 0.703_418_6 * mv + 1.707_614_7 * sv,
    )
}

fn blend_pixel(
    framebuffer: &mut [PremulLinearColor],
    width: u32,
    x: u32,
    y: u32,
    color: PremulLinearColor,
) -> Result<(), RasterError> {
    let width_usize = usize::try_from(width)
        .map_err(|_| RasterError::Validation("scene width does not fit usize".into()))?;
    let x = usize::try_from(x)
        .map_err(|_| RasterError::Validation("pixel x does not fit usize".into()))?;
    let y = usize::try_from(y)
        .map_err(|_| RasterError::Validation("pixel y does not fit usize".into()))?;
    let index = y
        .checked_mul(width_usize)
        .and_then(|row| row.checked_add(x))
        .ok_or_else(|| RasterError::Validation("pixel index overflows usize".into()))?;
    let Some(dst) = framebuffer.get(index).copied() else {
        return Err(RasterError::Validation(
            "pixel index outside framebuffer".into(),
        ));
    };
    let Some(slot) = framebuffer.get_mut(index) else {
        return Err(RasterError::Validation(
            "pixel index outside framebuffer".into(),
        ));
    };
    *slot = composite_srgb(color, dst);
    Ok(())
}

/// Porter-Duff source-over performed in sRGB-encoded space.
///
/// Spec: Compositing and Blending Level 1 §5.1 (`source-over`); the CSS
/// compositing color space defaults to sRGB, so a translucent gray over
/// white is `0.4*102 + 0.6*255 = 194` (WPT `hsla-clamp`), not the
/// linear-light `211` a linear blend would produce. Transparent pixels keep
/// the canonical transparent-black form.
fn composite_srgb(src: PremulLinearColor, dst: PremulLinearColor) -> PremulLinearColor {
    if src.a <= 0.0 {
        return dst;
    }
    // Straighten both sides; a zero alpha carries no color by construction.
    let src_a = src.a.clamp(0.0, 1.0);
    let (sr, sg, sb) = if src_a <= 0.0 {
        (0.0, 0.0, 0.0)
    } else {
        (
            crate::color::srgb_encode(src.r / src_a),
            crate::color::srgb_encode(src.g / src_a),
            crate::color::srgb_encode(src.b / src_a),
        )
    };
    let dst_a = dst.a.clamp(0.0, 1.0);
    let (dr, dg, db) = if dst_a <= 0.0 {
        (0.0, 0.0, 0.0)
    } else {
        (
            crate::color::srgb_encode(dst.r / dst_a),
            crate::color::srgb_encode(dst.g / dst_a),
            crate::color::srgb_encode(dst.b / dst_a),
        )
    };
    let out_a = src_a + dst_a * (1.0 - src_a);
    if out_a <= 0.0 {
        return PremulLinearColor {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
    }
    let mix = |s: f32, d: f32| (s * src_a + d * dst_a * (1.0 - src_a)) / out_a;
    let (or, og, ob) = (mix(sr, dr), mix(sg, dg), mix(sb, db));
    PremulLinearColor {
        r: crate::color::srgb_decode(or) * out_a,
        g: crate::color::srgb_decode(og) * out_a,
        b: crate::color::srgb_decode(ob) * out_a,
        a: out_a,
    }
}

/// Conservative pixel footprint overlap for an axis-aligned rectangle.
///
/// `center_x`/`center_y` are the center coordinates of a unit square pixel.
#[must_use]
pub fn rect_coverage(rect: Rect, center_x: f32, center_y: f32) -> f32 {
    let overlap_x = axis_coverage(rect.x0, rect.x1, center_x);
    let overlap_y = axis_coverage(rect.y0, rect.y1, center_y);
    overlap_x * overlap_y
}

fn axis_coverage(edge0: f32, edge1: f32, center: f32) -> f32 {
    let lo = center - 0.5;
    let hi = center + 0.5;
    (edge1.min(hi) - edge0.max(lo)).clamp(0.0, 1.0)
}

/// Deterministic two-stop linear-gradient interpolation at a pixel center.
///
/// Spec: CSS Images 3 §3.1 (the color at a point on the gradient line),
/// CSS Images 3 §3.2 (stop positions along the line), and CSS Color 4 §12.2
/// (interpolation is premultiplied by alpha, in the named interpolation
/// space). Stop positions are fractions of the whole gradient line and may
/// lie outside `[0, 1]`; equal positions are a hard stop where the end color
/// takes over. A degenerate line (rejected by scene validation on the
/// rasterization path) yields the end color here.
#[allow(clippy::many_single_char_names, clippy::too_many_arguments)]
#[must_use]
pub fn gradient_color(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    start: LinearColor,
    end: LinearColor,
    start_pos: f32,
    end_pos: f32,
    interpolation: ColorSpace,
    x: f32,
    y: f32,
) -> LinearColor {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len_sq = (dx * dx) + (dy * dy);
    if len_sq == 0.0 {
        return end;
    }
    let numerator = ((x - x0) * dx) + ((y - y0) * dy);
    let line_t = (numerator / len_sq).clamp(0.0, 1.0);
    let t = if end_pos > start_pos {
        ((line_t - start_pos) / (end_pos - start_pos)).clamp(0.0, 1.0)
    } else if line_t < start_pos {
        0.0
    } else {
        1.0
    };
    let encoded = interpolation == ColorSpace::Srgb;
    let premultiply = |color: LinearColor| {
        let (r, g, b) = if encoded {
            (
                srgb_encode(color.r),
                srgb_encode(color.g),
                srgb_encode(color.b),
            )
        } else {
            (color.r, color.g, color.b)
        };
        [r * color.a, g * color.a, b * color.a, color.a]
    };
    let from = premultiply(start);
    let to = premultiply(end);
    let a = from[3] + ((to[3] - from[3]) * t);
    if a == 0.0 {
        return LinearColor::TRANSPARENT;
    }
    let channel = |index: usize| {
        let premultiplied = from[index] + ((to[index] - from[index]) * t);
        let straight = premultiplied / a;
        if encoded {
            srgb_decode(straight)
        } else {
            straight
        }
    };
    LinearColor {
        r: channel(0),
        g: channel(1),
        b: channel(2),
        a,
    }
}

/// Returns whether one point is inside the flattened path under `fill_rule`.
///
/// This exact crossing/winding evaluation is mirrored by the Tier B GPU shader.
#[must_use]
pub fn sample_is_filled(x: f32, y: f32, segments: &[LineSegment], fill_rule: FillRule) -> bool {
    match fill_rule {
        FillRule::NonZero => winding_number(x, y, segments.iter()) != 0,
        FillRule::EvenOdd => crossing_parity(x, y, segments.iter()),
    }
}

/// [`sample_is_filled`] over references, so a filtered scanline bucket needs no
/// copy.
fn sample_is_filled_refs(x: f32, y: f32, segments: &[&LineSegment], fill_rule: FillRule) -> bool {
    match fill_rule {
        FillRule::NonZero => winding_number(x, y, segments.iter().copied()) != 0,
        FillRule::EvenOdd => crossing_parity(x, y, segments.iter().copied()),
    }
}

fn winding_number<'a>(x: f32, y: f32, segments: impl Iterator<Item = &'a LineSegment>) -> i32 {
    let mut winding = 0_i32;
    for segment in segments {
        let x0 = segment.from.x;
        let y0 = segment.from.y;
        let x1 = segment.to.x;
        let y1 = segment.to.y;
        let is_left = ((x1 - x0) * (y - y0)) - ((x - x0) * (y1 - y0));
        if y0 <= y {
            if y1 > y && is_left > 0.0 {
                winding += 1;
            }
        } else if y1 <= y && is_left < 0.0 {
            winding -= 1;
        }
    }
    winding
}

fn crossing_parity<'a>(x: f32, y: f32, segments: impl Iterator<Item = &'a LineSegment>) -> bool {
    let mut inside = false;
    for segment in segments {
        let x0 = segment.from.x;
        let y0 = segment.from.y;
        let x1 = segment.to.x;
        let y1 = segment.to.y;
        if (y0 <= y) != (y1 <= y) {
            let x_intersection = x0 + (((y - y0) * (x1 - x0)) / (y1 - y0));
            if x_intersection > x {
                inside = !inside;
            }
        }
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::path::Path;
    use crate::scene::{DisplayCommand, LayerFilter};

    #[test]
    fn blur_layer_spreads_ink_past_the_shape_edge() -> Result<(), RasterError> {
        let scene = DisplayScene::new(
            16,
            16,
            LinearColor::TRANSPARENT,
            vec![
                DisplayCommand::BeginLayer,
                DisplayCommand::SolidRect {
                    rect: Rect::new(6.0, 6.0, 10.0, 10.0)?,
                    color: LinearColor::BLACK,
                    clip: None,
                },
                DisplayCommand::EndLayer {
                    opacity: 1.0,
                    filter: LayerFilter::Blur { radius: 2.0 },
                },
            ],
        )?;
        let output = CpuRasterizer::new().rasterize(&scene)?;
        let alpha = |x: u32, y: u32| -> u8 { output.pixel(x, y).map_or(0, |pixel| pixel[3]) };
        // The shape's interior stays dark, and the blur spreads alpha into the
        // pixels just outside the unblurred edge.
        // A 4x4 square under sigma 2 has a soft, partly transparent core.
        assert!(alpha(8, 8) > 50, "interior {}", alpha(8, 8));
        assert!(alpha(4, 8) > 10, "left spread {}", alpha(4, 8));
        assert!(alpha(12, 8) > 10, "right spread {}", alpha(12, 8));
        assert!(alpha(0, 0) < 10, "far corner stays clear {}", alpha(0, 0));
        Ok(())
    }

    #[test]
    fn blur_layer_rejects_a_negative_radius() -> Result<(), RasterError> {
        let scene = DisplayScene::new(
            4,
            4,
            LinearColor::TRANSPARENT,
            vec![
                DisplayCommand::BeginLayer,
                DisplayCommand::EndLayer {
                    opacity: 1.0,
                    filter: LayerFilter::Blur { radius: -1.0 },
                },
            ],
        )?;
        assert!(CpuRasterizer::new().rasterize(&scene).is_err());
        Ok(())
    }

    #[test]
    fn repeated_image_keeps_partial_tiles_on_all_four_edges() -> Result<(), RasterError> {
        let red = [255, 0, 0, 255];
        let green = [0, 255, 0, 255];
        let blue = [0, 0, 255, 255];
        let white = [255; 4];
        let image = Image::new(2, 2, [red, green, blue, white].concat())?;
        let scene = DisplayScene::new(
            6,
            4,
            LinearColor::TRANSPARENT,
            vec![DisplayCommand::RepeatedImage {
                rect: Rect::new(0.0, 0.0, 6.0, 4.0)?,
                tile: Rect::new(1.0, 1.0, 3.0, 3.0)?,
                image: image.into(),
                opacity: 1.0,
                clip: None,
            }],
        )?;
        let output = CpuRasterizer::new().rasterize(&scene)?;
        let first = [white, blue, white, blue, white, blue];
        let second = [green, red, green, red, green, red];
        assert_eq!(
            output.pixels.as_chunks::<4>().0,
            [first, second, first, second].concat()
        );
        Ok(())
    }

    #[test]
    fn repeated_image_samples_centers_through_clip_and_opacity() -> Result<(), RasterError> {
        let image = Image::new(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 128])?;
        let scene = DisplayScene::new(
            7,
            2,
            LinearColor::TRANSPARENT,
            vec![DisplayCommand::RepeatedImage {
                rect: Rect::new(0.0, 0.75, 7.0, 2.0)?,
                tile: Rect::new(0.5, 0.0, 4.5, 1.0)?,
                image: image.into(),
                opacity: 0.5,
                clip: Some(Rect::new(1.5, 0.0, 5.5, 2.0)?),
            }],
        )?;
        let output = CpuRasterizer::new().rasterize(&scene)?;
        let clear = [0; 4];
        let red = [255, 0, 0, 128];
        let green = [0, 255, 0, 64];
        let second = [clear, red, green, green, red, clear, clear];
        assert_eq!(
            output.pixels.as_chunks::<4>().0,
            [[clear; 7], second].concat()
        );
        Ok(())
    }

    #[test]
    fn repeated_image_rejects_a_zero_period() -> Result<(), RasterError> {
        let scene = DisplayScene::new(
            1,
            1,
            LinearColor::WHITE,
            vec![DisplayCommand::RepeatedImage {
                rect: Rect::new(0.0, 0.0, 1.0, 1.0)?,
                tile: Rect::new(0.0, 0.0, 1.0, 0.0)?,
                image: Image::new(1, 1, vec![255; 4])?.into(),
                opacity: 1.0,
                clip: None,
            }],
        );
        assert!(matches!(scene, Err(RasterError::Validation(_))));
        Ok(())
    }

    #[test]
    fn integer_rect_produces_exact_pixels() -> Result<(), RasterError> {
        let red = LinearColor::new(1.0, 0.0, 0.0, 1.0)?;
        let scene = DisplayScene::new(
            4,
            4,
            LinearColor::TRANSPARENT,
            vec![DisplayCommand::SolidRect {
                rect: Rect::new(1.0, 1.0, 3.0, 3.0)?,
                color: red,
                clip: None,
            }],
        )?;
        let image = CpuRasterizer::new().rasterize(&scene)?;
        assert_eq!(image.pixel(0, 0), Some([0, 0, 0, 0]));
        assert_eq!(image.pixel(1, 1), Some([255, 0, 0, 255]));
        assert_eq!(image.pixel(2, 2), Some([255, 0, 0, 255]));
        assert_eq!(image.pixel(3, 3), Some([0, 0, 0, 0]));
        Ok(())
    }

    #[test]
    fn overlapping_opacity_group_stays_uniform() -> Result<(), RasterError> {
        let blue = LinearColor::new(0.0, 0.0, 1.0, 1.0)?;
        let left = Rect::new(0.0, 0.0, 10.0, 10.0)?;
        let right = Rect::new(5.0, 0.0, 15.0, 10.0)?;
        let grouped = DisplayScene::new(
            20,
            10,
            LinearColor::WHITE,
            vec![
                DisplayCommand::BeginLayer,
                DisplayCommand::SolidRect {
                    rect: left,
                    color: blue,
                    clip: None,
                },
                DisplayCommand::SolidRect {
                    rect: right,
                    color: blue,
                    clip: None,
                },
                DisplayCommand::EndLayer {
                    opacity: 0.5,
                    filter: LayerFilter::None,
                },
            ],
        )?;
        let single = DisplayScene::new(
            20,
            10,
            LinearColor::WHITE,
            vec![DisplayCommand::SolidRect {
                rect: left,
                color: LinearColor::new(0.0, 0.0, 1.0, 0.5)?,
                clip: None,
            }],
        )?;
        let grouped = CpuRasterizer::new().rasterize(&grouped)?;
        let single = CpuRasterizer::new().rasterize(&single)?;
        let sample = single.pixel(2, 2);
        assert_eq!(grouped.pixel(2, 2), sample);
        assert_eq!(grouped.pixel(7, 2), sample);
        assert_eq!(grouped.pixel(12, 2), sample);

        let per_item = DisplayScene::new(
            20,
            10,
            LinearColor::WHITE,
            vec![
                DisplayCommand::SolidRect {
                    rect: left,
                    color: LinearColor::new(0.0, 0.0, 1.0, 0.5)?,
                    clip: None,
                },
                DisplayCommand::SolidRect {
                    rect: right,
                    color: LinearColor::new(0.0, 0.0, 1.0, 0.5)?,
                    clip: None,
                },
            ],
        )?;
        let per_item = CpuRasterizer::new().rasterize(&per_item)?;
        assert_ne!(grouped.pixel(7, 2), per_item.pixel(7, 2));
        Ok(())
    }

    #[test]
    fn invert_of_opaque_yellow_is_blue() -> Result<(), RasterError> {
        let scene = DisplayScene::new(
            4,
            4,
            LinearColor::TRANSPARENT,
            vec![
                DisplayCommand::BeginLayer,
                DisplayCommand::SolidRect {
                    rect: Rect::new(0.0, 0.0, 4.0, 4.0)?,
                    color: LinearColor::new(1.0, 1.0, 0.0, 1.0)?,
                    clip: None,
                },
                DisplayCommand::EndLayer {
                    opacity: 1.0,
                    filter: LayerFilter::Invert { amount: 1.0 },
                },
            ],
        )?;
        let image = CpuRasterizer::new().rasterize(&scene)?;
        assert_eq!(image.pixel(1, 1), Some([0, 0, 255, 255]));
        Ok(())
    }

    #[test]
    fn a_layer_must_be_closed() {
        let opened = DisplayScene::new(1, 1, LinearColor::WHITE, vec![DisplayCommand::BeginLayer]);
        assert!(opened.is_err());
    }

    #[test]
    fn triangle_path_is_antialiased_deterministically() -> Result<(), RasterError> {
        let mut builder = Path::builder();
        builder.move_to(1.0, 1.0)?;
        builder.line_to(7.0, 1.0)?;
        builder.line_to(4.0, 7.0)?;
        builder.close();
        let scene = DisplayScene::new(
            8,
            8,
            LinearColor::WHITE,
            vec![DisplayCommand::FillPath {
                path: builder.finish(),
                fill_rule: FillRule::NonZero,
                color: LinearColor::BLACK,
                clip: None,
            }],
        )?;
        let first = CpuRasterizer::new().rasterize(&scene)?;
        let second = CpuRasterizer::new().rasterize(&scene)?;
        assert_eq!(first, second);
        assert!(first.pixels.iter().any(|v| *v != 0 && *v != 255));
        Ok(())
    }

    #[test]
    fn glyph_run_composites_its_mask_at_the_pen_origin() -> Result<(), RasterError> {
        let mask = std::sync::Arc::new(crate::glyph::GlyphMask {
            left: 1,
            top: 1,
            width: 2,
            height: 2,
            coverage: vec![255; 4],
        });
        let scene = DisplayScene::new(
            8,
            8,
            LinearColor::WHITE,
            vec![DisplayCommand::GlyphRun {
                glyphs: vec![GlyphPlacement {
                    mask,
                    x: 2.0,
                    y: 2.0,
                }],
                color: LinearColor::BLACK,
                clip: None,
            }],
        )?;
        let image = CpuRasterizer::new().rasterize(&scene)?;
        // Origin (2,2) plus the mask's (1,1) offset puts ink on (3,3)..(4,4).
        assert_eq!(image.pixel(3, 3), Some([0, 0, 0, 255]));
        assert_eq!(image.pixel(4, 4), Some([0, 0, 0, 255]));
        assert_eq!(image.pixel(2, 2), Some([255, 255, 255, 255]));
        assert_eq!(image.pixel(5, 3), Some([255, 255, 255, 255]));
        Ok(())
    }

    /// Overlapping masks of one translucent run blend the group opacity once.
    ///
    /// Spec: CSS Color 3 §3.2. Two fully covered pixels of black at alpha 0.5
    /// over white must match a single glyph. Source-over of the color twice
    /// would darken the overlap (0.5 over 0.5 is 0.75).
    #[test]
    fn overlapping_translucent_glyphs_blend_as_one_group() -> Result<(), RasterError> {
        let color = LinearColor::new(0.0, 0.0, 0.0, 0.5)?;
        let wide = std::sync::Arc::new(crate::glyph::GlyphMask {
            left: 0,
            top: 0,
            width: 2,
            height: 1,
            coverage: vec![255, 255],
        });
        let overlap = std::sync::Arc::new(crate::glyph::GlyphMask {
            left: 0,
            top: 0,
            width: 1,
            height: 1,
            coverage: vec![255],
        });
        let once = DisplayScene::new(
            3,
            1,
            LinearColor::WHITE,
            vec![DisplayCommand::GlyphRun {
                glyphs: vec![GlyphPlacement {
                    mask: wide.clone(),
                    x: 0.0,
                    y: 0.0,
                }],
                color,
                clip: None,
            }],
        )?;
        let twice = DisplayScene::new(
            3,
            1,
            LinearColor::WHITE,
            vec![DisplayCommand::GlyphRun {
                glyphs: vec![
                    GlyphPlacement {
                        mask: wide,
                        x: 0.0,
                        y: 0.0,
                    },
                    GlyphPlacement {
                        mask: overlap,
                        x: 0.0,
                        y: 0.0,
                    },
                ],
                color,
                clip: None,
            }],
        )?;
        let single = CpuRasterizer::new().rasterize(&once)?;
        let grouped = CpuRasterizer::new().rasterize(&twice)?;
        let ink = single.pixel(0, 0);
        assert_eq!(grouped.pixel(0, 0), ink);
        assert_eq!(grouped.pixel(1, 0), single.pixel(1, 0));
        assert_eq!(grouped.pixel(2, 0), Some([255, 255, 255, 255]));
        assert_ne!(ink, Some([0, 0, 0, 255]));
        assert_ne!(ink, Some([255, 255, 255, 255]));
        Ok(())
    }

    #[test]
    fn gradient_encoded_srgb_midpoint_matches_legacy_interpolation() -> Result<(), RasterError> {
        // CSS Color 4: legacy colors interpolate in gamma-encoded sRGB, so the
        // red-to-green midpoint is (128, 128, 0), not the linear-light value.
        let red = LinearColor::new(1.0, 0.0, 0.0, 1.0)?;
        let green = LinearColor::new(0.0, 1.0, 0.0, 1.0)?;
        let mid = gradient_color(
            0.0,
            0.0,
            100.0,
            0.0,
            red,
            green,
            0.0,
            1.0,
            ColorSpace::Srgb,
            50.0,
            0.0,
        );
        let [r, g, b, a] = mid.to_rgba8_srgb();
        assert!((127..=128).contains(&r), "red channel {r}");
        assert!((127..=128).contains(&g), "green channel {g}");
        assert_eq!([b, a], [0, 255]);
        Ok(())
    }

    #[test]
    fn gradient_linear_midpoint_matches_srgb_linear_interpolation() -> Result<(), RasterError> {
        let red = LinearColor::new(1.0, 0.0, 0.0, 1.0)?;
        let green = LinearColor::new(0.0, 1.0, 0.0, 1.0)?;
        let mid = gradient_color(
            0.0,
            0.0,
            100.0,
            0.0,
            red,
            green,
            0.0,
            1.0,
            ColorSpace::LinearSrgb,
            50.0,
            0.0,
        );
        let [r, g, b, a] = mid.to_rgba8_srgb();
        assert!((186..=189).contains(&r), "red channel {r}");
        assert!((186..=189).contains(&g), "green channel {g}");
        assert_eq!([b, a], [0, 255]);
        Ok(())
    }

    #[test]
    fn gradient_interpolates_premultiplied_alpha() -> Result<(), RasterError> {
        // Transparent red contributes no red at the midpoint (CSS Color 4
        // premultiplied interpolation); a straight-alpha lerp would.
        let clear_red = LinearColor::new(1.0, 0.0, 0.0, 0.0)?;
        let blue = LinearColor::new(0.0, 0.0, 1.0, 1.0)?;
        let mid = gradient_color(
            0.0,
            0.0,
            100.0,
            0.0,
            clear_red,
            blue,
            0.0,
            1.0,
            ColorSpace::LinearSrgb,
            50.0,
            0.0,
        );
        assert_eq!(mid.r, 0.0);
        assert_eq!(mid.g, 0.0);
        assert_eq!(mid.b, 1.0);
        assert_eq!(mid.a, 0.5);
        Ok(())
    }

    #[test]
    fn gradient_stop_positions_offset_clamp_and_hard_stop() {
        let black = LinearColor::BLACK;
        let white = LinearColor::WHITE;
        let at = |x: f32, start_pos: f32, end_pos: f32| {
            gradient_color(
                0.0,
                0.0,
                100.0,
                0.0,
                black,
                white,
                start_pos,
                end_pos,
                ColorSpace::LinearSrgb,
                x,
                0.0,
            )
        };
        // Offset stops: solid before 25%, solid after 75%, midpoint at 50%.
        assert_eq!(at(0.0, 0.25, 0.75), black);
        assert_eq!(at(100.0, 0.25, 0.75), white);
        let mid = at(50.0, 0.25, 0.75);
        assert!((mid.r - 0.5).abs() < 1e-6, "{}", mid.r);
        // Hard stop: black before the shared position, white at and after it.
        assert_eq!(at(25.0, 0.5, 0.5), black);
        assert_eq!(at(50.0, 0.5, 0.5), white);
        assert_eq!(at(75.0, 0.5, 0.5), white);
    }

    #[test]
    fn glyph_run_with_no_glyphs_paints_nothing() -> Result<(), RasterError> {
        let scene = DisplayScene::new(
            4,
            4,
            LinearColor::WHITE,
            vec![DisplayCommand::GlyphRun {
                glyphs: Vec::new(),
                color: LinearColor::BLACK,
                clip: None,
            }],
        )?;
        let image = CpuRasterizer::new().rasterize(&scene)?;
        assert!(
            image
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| *pixel == [255, 255, 255, 255])
        );
        Ok(())
    }

    #[test]
    fn fill_gradient_supports_multi_stop_radial_conic_repeating_and_oklab()
    -> Result<(), RasterError> {
        let mut rect_builder = Path::builder();
        rect_builder.move_to(0.0, 0.0)?;
        rect_builder.line_to(40.0, 0.0)?;
        rect_builder.line_to(40.0, 10.0)?;
        rect_builder.line_to(0.0, 10.0)?;
        rect_builder.close();
        let rect_path = rect_builder.finish();

        let mut square_builder = Path::builder();
        square_builder.move_to(0.0, 0.0)?;
        square_builder.line_to(20.0, 0.0)?;
        square_builder.line_to(20.0, 20.0)?;
        square_builder.line_to(0.0, 20.0)?;
        square_builder.close();
        let square_path = square_builder.finish();

        let stops = vec![
            crate::scene::GradientStop {
                offset: 0.0,
                color: LinearColor::new(1.0, 0.0, 0.0, 1.0)?,
            },
            crate::scene::GradientStop {
                offset: 0.5,
                color: LinearColor::new(0.0, 1.0, 0.0, 1.0)?,
            },
            crate::scene::GradientStop {
                offset: 1.0,
                color: LinearColor::new(0.0, 0.0, 1.0, 1.0)?,
            },
        ];
        let scene = DisplayScene::new(
            40,
            10,
            LinearColor::TRANSPARENT,
            vec![DisplayCommand::FillGradient {
                path: rect_path,
                fill_rule: FillRule::NonZero,
                kind: crate::scene::GradientKind::Linear {
                    x0: 0.0,
                    y0: 0.0,
                    x1: 40.0,
                    y1: 0.0,
                },
                stops: stops.clone(),
                repeating: false,
                space: crate::scene::GradientSpace::Srgb,
                clip: None,
            }],
        )?;
        let linear_img = CpuRasterizer::new().rasterize(&scene)?;
        let px_at = |img: &Image, x: u32, y: u32| -> [u8; 4] { img.pixel(x, y).unwrap_or([0; 4]) };
        assert!(px_at(&linear_img, 1, 5)[0] > 230);
        assert!(px_at(&linear_img, 20, 5)[1] > 230);
        assert!(px_at(&linear_img, 38, 5)[2] > 230);

        let radial_scene = DisplayScene::new(
            20,
            20,
            LinearColor::TRANSPARENT,
            vec![DisplayCommand::FillGradient {
                path: square_path.clone(),
                fill_rule: FillRule::NonZero,
                kind: crate::scene::GradientKind::Radial {
                    cx: 10.0,
                    cy: 10.0,
                    rx: 10.0,
                    ry: 10.0,
                },
                stops: stops.clone(),
                repeating: true,
                space: crate::scene::GradientSpace::Oklab,
                clip: None,
            }],
        )?;
        let radial_img = CpuRasterizer::new().rasterize(&radial_scene)?;
        assert!(px_at(&radial_img, 10, 10)[0] > 220);

        let conic_scene = DisplayScene::new(
            20,
            20,
            LinearColor::TRANSPARENT,
            vec![DisplayCommand::FillGradient {
                path: square_path,
                fill_rule: FillRule::NonZero,
                kind: crate::scene::GradientKind::Conic {
                    cx: 10.0,
                    cy: 10.0,
                    angle_rad: 0.0,
                },
                stops,
                repeating: false,
                space: crate::scene::GradientSpace::LinearSrgb,
                clip: None,
            }],
        )?;
        let conic_img = CpuRasterizer::new().rasterize(&conic_scene)?;
        assert_eq!(conic_img.pixels.len(), 20 * 20 * 4);
        Ok(())
    }

    #[test]
    fn backdrop_filter_and_clip_layer_mask_rasterize_cleanly() -> Result<(), RasterError> {
        let mut clip_builder = Path::builder();
        clip_builder.move_to(10.0, 0.0)?;
        clip_builder.line_to(20.0, 10.0)?;
        clip_builder.line_to(10.0, 20.0)?;
        clip_builder.line_to(0.0, 10.0)?;
        clip_builder.close();
        let clip_path = clip_builder.finish();

        let red = LinearColor::new(1.0, 0.0, 0.0, 1.0)?;
        let blue = LinearColor::new(0.0, 0.0, 1.0, 1.0)?;
        let scene = DisplayScene::new(
            20,
            20,
            LinearColor::WHITE,
            vec![
                DisplayCommand::SolidRect {
                    rect: Rect::new(8.0, 0.0, 12.0, 20.0)?,
                    color: red,
                    clip: None,
                },
                DisplayCommand::BackdropFilter {
                    rect: Rect::new(4.0, 4.0, 16.0, 16.0)?,
                    mask: None,
                    filters: vec![crate::scene::LayerFilter::Blur { radius: 2.0 }],
                    clip: None,
                },
                DisplayCommand::BeginClipLayer,
                DisplayCommand::SolidRect {
                    rect: Rect::new(0.0, 0.0, 20.0, 20.0)?,
                    color: blue,
                    clip: None,
                },
                DisplayCommand::EndClipLayer {
                    path: clip_path,
                    fill_rule: FillRule::NonZero,
                    clip: None,
                },
            ],
        )?;
        let img = CpuRasterizer::new().rasterize(&scene)?;
        assert_eq!(img.pixel(0, 0), Some([255, 255, 255, 255]));
        assert_eq!(img.pixel(10, 10), Some([0, 0, 255, 255]));
        Ok(())
    }
}
