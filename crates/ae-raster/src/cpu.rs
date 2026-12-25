//! Exact deterministic CPU reference rasterizer.
//!
//! This implementation uses ordered IEEE-754 binary32 arithmetic and never calls
//! `mul_add`/FMA. It is the canonical golden oracle for all GPU backends.
//!
//! Spec: Aux Engine SPEC §13 (Exact Deterministic CPU Rasterizer);
//! SVG 2 §9.4.3 (fill rules); Compositing and Blending 1 §5.1 (`source-over`).

mod analytic;
mod filter;
mod format;
mod glyph;
mod image;
mod layer;
mod path;
pub(crate) mod projected;
mod simd;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_fast;
#[cfg(test)]
mod tests_lines;
mod tile;

use crate::RasterError;
use crate::color::{ColorSpace, LinearColor, PremulLinearColor, srgb_decode, srgb_encode};
use crate::decoration::{LineGeometry, LinePaint};
use crate::geometry::{Rect, exact_u32_to_f32};
use crate::path::{FillRule, Path};
use crate::scene::{DisplayCommand, DisplayScene, Image};
use filter::{rasterize_backdrop_filter, rasterize_backdrop_in_stack};
pub use format::{CompactSurface, PixelFormat, Rgba8Premul, RgbaF16, f16_to_f32, f32_to_f16};
use glyph::rasterize_glyph_run;
pub use image::composite_srgb_sprite_over_bg;
use image::rasterize_image;
use layer::LayerSurface;
use layer::PixelBounds;
use layer::composite_alpha_mask;
use layer::composite_clip_layer;
use layer::composite_top_layer;
use layer::compute_layer_bounds;
use layer::current_frame;
use layer::transparent;
use path::draw_solid_rect;
use path::rasterize_path;
use path::rasterize_rect;
pub use path::rect_coverage;
pub use path::sample_is_filled;
use path::visit_path_coverage;
pub use simd::SimdBackend;
pub use tile::{DEFAULT_TILE_SIZE, FastCpuRasterizer, FastRasterOptions};

/// Anti-aliasing sample count per axis used by the canonical rasterizer.
pub const REFERENCE_SAMPLES_PER_AXIS: u32 = 8;
/// Flattening tolerance shared by CPU and hybrid GPU rasterization.
pub const REFERENCE_FLATTEN_TOLERANCE: f32 = 0.0625;

/// Deterministic CPU reference rasterizer.
#[derive(Debug, Default, Clone, Copy)]
pub struct CpuRasterizer;

/// Pre-rasterized sRGB sprite or clean background surface used by compositor
/// animation fast paths to blend cached layers over static backgrounds in
/// `O(dirty_pixels)` without re-rasterizing geometry, shadows, or glyphs.
///
/// Spec: Compositing and Blending Level 1 §5.1 (`source-over` in sRGB);
/// CSS Transforms 1 §5; CSS Color 4 §4.4.
#[derive(Debug, Clone)]
pub struct SrgbSpriteSurface {
    /// Surface width in device pixels.
    pub width: u32,
    /// Surface height in device pixels.
    pub height: u32,
    /// Straight-alpha gamma-encoded sRGB pixels `[r, g, b, a]` in `[0, 1]`
    /// encoded with the rasterizer's exact sRGB transfer curve.
    pub srgb: Vec<[f32; 4]>,
    /// Exact 8-bit sRGB RGBA quantization of the same surface for bit-exact
    /// fast copies of transparent background regions and opaque integer pixels.
    pub rgba: Vec<u8>,
}

impl SrgbSpriteSurface {
    /// Converts exact premultiplied linear pixels into straight-alpha sRGB floats
    /// and their 8-bit quantization.
    fn from_premul(width: u32, height: u32, pixels: &[PremulLinearColor]) -> Self {
        let rgba = quantize_pixels_rgba8(pixels);
        let enc_lut = crate::color::srgb_encode_sqrt_lut();
        let srgb = pixels
            .iter()
            .map(|color| {
                if color.a <= 0.0 {
                    return [0.0; 4];
                }
                let a = color.a.clamp(0.0, 1.0);
                let inv_a = 1.0 / a;
                [
                    crate::color::srgb_encode_with_lut(color.r * inv_a, enc_lut),
                    crate::color::srgb_encode_with_lut(color.g * inv_a, enc_lut),
                    crate::color::srgb_encode_with_lut(color.b * inv_a, enc_lut),
                    a,
                ]
            })
            .collect();
        Self {
            width,
            height,
            srgb,
            rgba,
        }
    }

    /// Approximate heap bytes retained by this surface.
    #[must_use]
    pub fn approx_bytes(&self) -> usize {
        self.srgb
            .len()
            .saturating_mul(std::mem::size_of::<[f32; 4]>())
            .saturating_add(self.rgba.len())
    }

    /// Extracts a cropped sub-rectangle `(x..x+width, y..y+height)`.
    ///
    /// # Errors
    /// Returns [`RasterError::Validation`] if the crop exceeds the surface bounds.
    pub fn crop(&self, x: u32, y: u32, width: u32, height: u32) -> Result<Self, RasterError> {
        let end_x = x
            .checked_add(width)
            .ok_or_else(|| RasterError::Validation("sprite crop x overflows u32".into()))?;
        let end_y = y
            .checked_add(height)
            .ok_or_else(|| RasterError::Validation("sprite crop y overflows u32".into()))?;
        if end_x > self.width || end_y > self.height {
            return Err(RasterError::Validation(
                "sprite crop exceeds surface dimensions".into(),
            ));
        }
        let out_w = width as usize;
        let out_h = height as usize;
        let src_w = self.width as usize;
        let crop_x = x as usize;
        let crop_y = y as usize;
        let mut srgb = vec![[0.0_f32; 4]; out_w.saturating_mul(out_h)];
        let mut rgba = vec![0_u8; out_w.saturating_mul(out_h).saturating_mul(4)];
        for row in 0..out_h {
            let src_px_off = (crop_y + row) * src_w + crop_x;
            let dst_px_off = row * out_w;
            srgb[dst_px_off..dst_px_off + out_w]
                .copy_from_slice(&self.srgb[src_px_off..src_px_off + out_w]);
            let src_b = src_px_off * 4;
            let dst_b = dst_px_off * 4;
            rgba[dst_b..dst_b + out_w * 4].copy_from_slice(&self.rgba[src_b..src_b + out_w * 4]);
        }
        Ok(Self {
            width,
            height,
            srgb,
            rgba,
        })
    }
}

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
        let framebuffer = rasterize_to_surface(scene)?;
        let pixels = quantize_pixels_rgba8(&framebuffer.pixels);
        Image::new(scene.width, scene.height, pixels)
    }

    /// Rasterizes a display scene into an [`SrgbSpriteSurface`] retaining both
    /// unquantized straight-alpha sRGB floats (for exact source-over blending)
    /// and quantized RGBA8 bytes.
    ///
    /// # Errors
    /// Returns validation errors for malformed scene geometry or memory-size overflow.
    pub fn rasterize_sprite_surface(
        &self,
        scene: &DisplayScene,
    ) -> Result<SrgbSpriteSurface, RasterError> {
        let framebuffer = rasterize_to_surface(scene)?;
        Ok(SrgbSpriteSurface::from_premul(
            scene.width,
            scene.height,
            &framebuffer.pixels,
        ))
    }
}

fn rasterize_to_surface(scene: &DisplayScene) -> Result<LayerSurface, RasterError> {
    scene.validate()?;
    let width = usize::try_from(scene.width)
        .map_err(|_| RasterError::Validation("scene width does not fit usize".into()))?;
    let height = usize::try_from(scene.height)
        .map_err(|_| RasterError::Validation("scene height does not fit usize".into()))?;
    let _pixel_count = width
        .checked_mul(height)
        .ok_or_else(|| RasterError::Validation("scene pixel count overflows usize".into()))?;
    let layer_bounds = compute_layer_bounds(&scene.commands, scene.width, scene.height)?;
    let root_bounds = PixelBounds::new(0, 0, scene.width, scene.height);
    let mut stack = vec![LayerSurface::new(
        root_bounds,
        PremulLinearColor::from_straight(scene.background),
    )?];

    let mut blender = SrgbBlender::new();
    for (idx, command) in scene.commands.iter().enumerate() {
        match command {
            DisplayCommand::BeginLayer
            | DisplayCommand::BeginClipLayer
            | DisplayCommand::BeginAlphaMask => {
                stack.push(LayerSurface::new(
                    layer_bounds[idx],
                    PremulLinearColor::from_straight(LinearColor::TRANSPARENT),
                )?);
            }
            DisplayCommand::EndLayer { opacity, filter } => {
                composite_top_layer(
                    &mut stack,
                    *opacity,
                    *filter,
                    crate::BlendMode::Normal,
                    &mut blender,
                )?;
            }
            DisplayCommand::EndBlendLayer {
                opacity,
                filter,
                blend_mode,
            } => {
                composite_top_layer(&mut stack, *opacity, *filter, *blend_mode, &mut blender)?;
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
            DisplayCommand::EndAlphaMask => {
                composite_alpha_mask(&mut stack)?;
            }
            DisplayCommand::BackdropFilter {
                rect,
                mask,
                filters,
                clip,
            } => {
                rasterize_backdrop_in_stack(
                    &mut stack,
                    scene.width,
                    scene.height,
                    *rect,
                    mask.as_ref(),
                    filters,
                    *clip,
                )?;
            }
            drawn => {
                let frame = current_frame(&mut stack)?;
                draw_command(frame, scene.width, scene.height, drawn, &mut blender)?;
            }
        }
    }
    if stack.len() != 1 {
        return Err(RasterError::Validation(
            "opacity layer was not closed".into(),
        ));
    }
    stack
        .pop()
        .ok_or_else(|| RasterError::Validation("raster framebuffer is missing".into()))
}

fn quantize_pixels_rgba8(source: &[PremulLinearColor]) -> Vec<u8> {
    let tables = crate::color::srgb_quantize_tables();
    let mut pixels = vec![0_u8; source.len().saturating_mul(4)];
    let mut q_cache: [([u32; 4], [u8; 4], bool); 256] = [([0; 4], [0; 4], false); 256];
    let mut last_bits: Option<[u32; 4]> = None;
    let mut last_rgba = [0_u8; 4];
    for (&color, dst) in source.iter().zip(pixels.as_chunks_mut::<4>().0) {
        let bits = [
            color.r.to_bits(),
            color.g.to_bits(),
            color.b.to_bits(),
            color.a.to_bits(),
        ];
        let rgba = if last_bits == Some(bits) {
            last_rgba
        } else {
            let slot = hash_color_bits(bits);
            let entry = &mut q_cache[slot];
            let encoded = if entry.2 && entry.0 == bits {
                entry.1
            } else {
                let e = color.to_rgba8_srgb_with_tables(tables);
                *entry = (bits, e, true);
                e
            };
            last_bits = Some(bits);
            last_rgba = encoded;
            encoded
        };
        *dst = rgba;
    }
    pixels
}
/// Composites each paint over the geometry of one set of decoration lines.
fn draw_lines(
    framebuffer: &mut LayerSurface,
    (width, height): (u32, u32),
    geometry: &LineGeometry,
    paints: &[LinePaint],
    clip: Option<Rect>,
    blender: &mut SrgbBlender,
) -> Result<(), RasterError> {
    match geometry {
        LineGeometry::Rects(rects) => {
            for paint in paints {
                for _ in 0..paint.count {
                    for &rect in rects {
                        draw_solid_rect(
                            framebuffer,
                            width,
                            height,
                            rect,
                            paint.color,
                            clip,
                            blender,
                        );
                    }
                }
            }
        }
        LineGeometry::Paths(paths) => {
            let flat = paths
                .iter()
                .map(|path| path.flatten(REFERENCE_FLATTEN_TOLERANCE))
                .collect::<Result<Vec<_>, _>>()?;
            for paint in paints {
                for _ in 0..paint.count {
                    for segments in &flat {
                        rasterize_path(
                            framebuffer,
                            width,
                            height,
                            segments,
                            FillRule::NonZero,
                            paint.color,
                            clip,
                            blender,
                        )?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Draws one display-list command into the working framebuffer.
///
/// Split from [`CpuRasterizer::rasterize`] so the top-level loop stays a
/// readable dispatch instead of one long function.
#[allow(clippy::too_many_lines)]
fn draw_command(
    framebuffer: &mut LayerSurface,
    width: u32,
    height: u32,
    command: &DisplayCommand,
    blender: &mut SrgbBlender,
) -> Result<(), RasterError> {
    match command {
        DisplayCommand::SolidRect { rect, color, clip } => {
            draw_solid_rect(framebuffer, width, height, *rect, *color, *clip, blender);
        }
        DisplayCommand::TextLines { lines, span, clip } => {
            let Some(region) = framebuffer.bounds() else {
                return Ok(());
            };
            lines.draw(span, *clip, region.to_rect(), |geometry, paints| {
                draw_lines(
                    framebuffer,
                    (width, height),
                    geometry,
                    paints,
                    *clip,
                    blender,
                )
            })?;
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
                blender,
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
            &[],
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
            rasterize_glyph_run(framebuffer, width, height, glyphs, *color, *clip, blender)?;
        }
        DisplayCommand::ProjectedImage { .. } => {
            if let Some(projected) = projected::Projected::of(command) {
                projected.draw(framebuffer, width, height, blender, None)?;
            }
        }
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
            blender,
        )?,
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
            blender,
        )?,
        DisplayCommand::BeginLayer
        | DisplayCommand::EndLayer { .. }
        | DisplayCommand::EndBlendLayer { .. }
        | DisplayCommand::BeginClipLayer
        | DisplayCommand::EndClipLayer { .. }
        | DisplayCommand::BeginAlphaMask
        | DisplayCommand::EndAlphaMask => {
            return Err(RasterError::Validation(
                "opacity and clip layers are applied around drawing commands".into(),
            ));
        }
    }
    Ok(())
}

fn draw_linear_gradient_rect(
    framebuffer: &mut LayerSurface,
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
    });
    Ok(())
}
#[allow(clippy::too_many_arguments)]
fn draw_fill_gradient(
    framebuffer: &mut LayerSurface,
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
    let region = framebuffer.bounds();
    if region.is_none() {
        return Ok(());
    }
    let segments = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
    visit_path_coverage(
        &segments,
        fill_rule,
        clip,
        width,
        height,
        region,
        |x, y, coverage| {
            let cx = exact_u32_to_f32(x) + 0.5;
            let cy = exact_u32_to_f32(y) + 0.5;
            let color = sample_multi_gradient(kind, stops, repeating, space, cx, cy);
            framebuffer.blend_pixel(
                x,
                y,
                PremulLinearColor::from_straight(color).scaled_coverage(coverage),
            );
            Ok(())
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
        crate::scene::GradientKind::TwoCircle {
            transform,
            start,
            end,
        } => {
            let Some(t) = two_circle_offset(transform, start, end, x, y) else {
                return LinearColor::TRANSPARENT;
            };
            t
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

/// The offset on a two-circle gradient at device pixel `(x, y)`: the largest
/// `t` whose circle passes through the point and has a non-negative radius, or
/// `None` where no circle does.
fn two_circle_offset(
    transform: crate::geometry::AffineTransform,
    start: [f32; 3],
    end: [f32; 3],
    x: f32,
    y: f32,
) -> Option<f32> {
    let point = transform
        .inverse()?
        .transform_point(crate::geometry::Point { x, y });
    let step = [end[0] - start[0], end[1] - start[1], end[2] - start[2]];
    let from = [point.x - start[0], point.y - start[1]];
    // quadratic * t^2 - 2 * linear * t + constant = 0
    let quadratic = step[0] * step[0] + step[1] * step[1] - step[2] * step[2];
    let linear = from[0] * step[0] + from[1] * step[1] + start[2] * step[2];
    let constant = from[0] * from[0] + from[1] * from[1] - start[2] * start[2];
    let visible = |t: f32| start[2] + t * step[2] >= 0.0;
    if quadratic.abs() < 1.0e-6 {
        if linear.abs() < 1.0e-6 {
            return None;
        }
        return Some(constant / (2.0 * linear)).filter(|&t| visible(t));
    }
    let discriminant = linear * linear - quadratic * constant;
    if discriminant < 0.0 {
        return None;
    }
    let root = discriminant.sqrt();
    let first = (linear + root) / quadratic;
    let second = (linear - root) / quadratic;
    [first.max(second), first.min(second)]
        .into_iter()
        .find(|&t| visible(t))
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

/// Porter-Duff source-over performed in sRGB-encoded space.
///
/// Spec: Compositing and Blending Level 1 §5.1 (`source-over`); the CSS
/// compositing color space defaults to sRGB, so a translucent gray over
/// white is `0.4*102 + 0.6*255 = 194` (WPT `hsla-clamp`), not the
/// linear-light `211` a linear blend would produce. Transparent pixels keep
/// the canonical transparent-black form.
#[inline]
fn hash_color_bits(bits: [u32; 4]) -> usize {
    let h = bits[0] ^ bits[1].rotate_left(7) ^ bits[2].rotate_left(13) ^ bits[3].rotate_left(21);
    (h.wrapping_mul(0x9E37_79B9) >> 24) as usize
}

#[derive(Clone, Copy)]
struct BlendCacheEntry {
    src_bits: [u32; 4],
    dst_bits: [u32; 4],
    out: PremulLinearColor,
    valid: bool,
}

/// Hoisted-LUT, 256-entry direct-mapped sRGB source-over blender bit-identical
/// to [`composite_srgb`]. Eliminates per-pixel `OnceLock` checks and redundant
/// sRGB transfer evaluations across shadows, solid fills, and glyph runs.
struct SrgbBlender {
    enc_lut: &'static [f32; crate::color::SRGB_LUT_LEN],
    dec_lut: &'static [f32; crate::color::SRGB_LUT_LEN],
    last_pair: Option<([u32; 4], [u32; 4])>,
    last_out: PremulLinearColor,
    pair_cache: [BlendCacheEntry; 256],
    last_dst: Option<[u32; 4]>,
    last_dst_enc: (f32, f32, f32),
    last_dst_a: f32,
}

impl SrgbBlender {
    #[inline]
    fn new() -> Self {
        Self {
            enc_lut: crate::color::srgb_encode_sqrt_lut(),
            dec_lut: crate::color::srgb_decode_lut(),
            last_pair: None,
            last_out: transparent(),
            pair_cache: [BlendCacheEntry {
                src_bits: [0; 4],
                dst_bits: [0; 4],
                out: transparent(),
                valid: false,
            }; 256],
            last_dst: None,
            last_dst_enc: (0.0, 0.0, 0.0),
            last_dst_a: 0.0,
        }
    }

    #[inline]
    fn color_bits(c: PremulLinearColor) -> [u32; 4] {
        [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()]
    }

    #[inline]
    fn blend(&mut self, src: PremulLinearColor, dst: PremulLinearColor) -> PremulLinearColor {
        if src.a <= 0.0 {
            return dst;
        }
        if src.a >= 1.0 {
            return PremulLinearColor {
                r: src.r.clamp(0.0, 1.0),
                g: src.g.clamp(0.0, 1.0),
                b: src.b.clamp(0.0, 1.0),
                a: 1.0,
            };
        }
        if dst.a <= 0.0 {
            let src_a = src.a.clamp(0.0, 1.0);
            return PremulLinearColor {
                r: src.r.clamp(0.0, src_a),
                g: src.g.clamp(0.0, src_a),
                b: src.b.clamp(0.0, src_a),
                a: src_a,
            };
        }
        let src_bits = Self::color_bits(src);
        let dst_bits = Self::color_bits(dst);
        if self.last_pair == Some((src_bits, dst_bits)) {
            return self.last_out;
        }
        let slot = hash_color_bits([
            src_bits[0] ^ dst_bits[0],
            src_bits[1] ^ dst_bits[1],
            src_bits[2] ^ dst_bits[2],
            src_bits[3] ^ dst_bits[3],
        ]);
        let cached = self.pair_cache[slot];
        if cached.valid && cached.src_bits == src_bits && cached.dst_bits == dst_bits {
            self.last_pair = Some((src_bits, dst_bits));
            self.last_out = cached.out;
            return cached.out;
        }
        let src_a = src.a.clamp(0.0, 1.0);
        let inv_src_a = 1.0 / src_a;
        let sr = crate::color::srgb_encode_with_lut(src.r * inv_src_a, self.enc_lut);
        let sg = crate::color::srgb_encode_with_lut(src.g * inv_src_a, self.enc_lut);
        let sb = crate::color::srgb_encode_with_lut(src.b * inv_src_a, self.enc_lut);
        let (dr, dg, db, dst_a) = if self.last_dst == Some(dst_bits) {
            (
                self.last_dst_enc.0,
                self.last_dst_enc.1,
                self.last_dst_enc.2,
                self.last_dst_a,
            )
        } else {
            let da = dst.a.clamp(0.0, 1.0);
            let inv_da = 1.0 / da;
            let enc = (
                crate::color::srgb_encode_with_lut(dst.r * inv_da, self.enc_lut),
                crate::color::srgb_encode_with_lut(dst.g * inv_da, self.enc_lut),
                crate::color::srgb_encode_with_lut(dst.b * inv_da, self.enc_lut),
            );
            self.last_dst = Some(dst_bits);
            self.last_dst_enc = enc;
            self.last_dst_a = da;
            (enc.0, enc.1, enc.2, da)
        };
        let dst_weight = dst_a * (1.0 - src_a);
        let out_a = src_a + dst_weight;
        let out = if out_a <= 0.0 {
            transparent()
        } else {
            let inv_out_a = 1.0 / out_a;
            let or = (sr * src_a + dr * dst_weight) * inv_out_a;
            let og = (sg * src_a + dg * dst_weight) * inv_out_a;
            let ob = (sb * src_a + db * dst_weight) * inv_out_a;
            PremulLinearColor {
                r: crate::color::srgb_decode_with_lut(or, self.dec_lut) * out_a,
                g: crate::color::srgb_decode_with_lut(og, self.dec_lut) * out_a,
                b: crate::color::srgb_decode_with_lut(ob, self.dec_lut) * out_a,
                a: out_a,
            }
        };
        self.pair_cache[slot] = BlendCacheEntry {
            src_bits,
            dst_bits,
            out,
            valid: true,
        };
        self.last_pair = Some((src_bits, dst_bits));
        self.last_out = out;
        out
    }
}

#[inline]
fn composite_srgb(src: PremulLinearColor, dst: PremulLinearColor) -> PremulLinearColor {
    if src.a <= 0.0 {
        return dst;
    }
    if src.a >= 1.0 {
        return PremulLinearColor {
            r: src.r.clamp(0.0, 1.0),
            g: src.g.clamp(0.0, 1.0),
            b: src.b.clamp(0.0, 1.0),
            a: 1.0,
        };
    }
    if dst.a <= 0.0 {
        let src_a = src.a.clamp(0.0, 1.0);
        return PremulLinearColor {
            r: src.r.clamp(0.0, src_a),
            g: src.g.clamp(0.0, src_a),
            b: src.b.clamp(0.0, src_a),
            a: src_a,
        };
    }
    // Straighten both sides; a zero alpha carries no color by construction.
    let src_a = src.a.clamp(0.0, 1.0);
    let inv_src_a = 1.0 / src_a;
    let (sr, sg, sb) = (
        crate::color::srgb_encode(src.r * inv_src_a),
        crate::color::srgb_encode(src.g * inv_src_a),
        crate::color::srgb_encode(src.b * inv_src_a),
    );
    let dst_a = dst.a.clamp(0.0, 1.0);
    let inv_dst_a = 1.0 / dst_a;
    let (dr, dg, db) = (
        crate::color::srgb_encode(dst.r * inv_dst_a),
        crate::color::srgb_encode(dst.g * inv_dst_a),
        crate::color::srgb_encode(dst.b * inv_dst_a),
    );
    let inv_src = 1.0 - src_a;
    let dst_weight = dst_a * inv_src;
    let out_a = src_a + dst_weight;
    if out_a <= 0.0 {
        return PremulLinearColor {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
    }
    let inv_out_a = 1.0 / out_a;
    let or = (sr * src_a + dr * dst_weight) * inv_out_a;
    let og = (sg * src_a + dg * dst_weight) * inv_out_a;
    let ob = (sb * src_a + db * dst_weight) * inv_out_a;
    PremulLinearColor {
        r: crate::color::srgb_decode(or) * out_a,
        g: crate::color::srgb_decode(og) * out_a,
        b: crate::color::srgb_decode(ob) * out_a,
        a: out_a,
    }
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
