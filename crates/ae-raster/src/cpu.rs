//! Exact deterministic CPU reference rasterizer.
//!
//! This implementation uses ordered IEEE-754 binary32 arithmetic and never calls
//! `mul_add`/FMA. It is the canonical golden oracle for all GPU backends.
//!
//! Spec: Aux Engine SPEC §13 (Exact Deterministic CPU Rasterizer);
//! SVG 2 §9.4.3 (fill rules); Compositing and Blending 1 §5.1 (`source-over`).

use crate::RasterError;
use crate::color::{LinearColor, PremulLinearColor};
use crate::geometry::{Rect, exact_u32_to_f32};
use crate::path::{FillRule, LineSegment};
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
        let mut framebuffer = vec![PremulLinearColor::from_straight(scene.background); pixel_count];

        for command in &scene.commands {
            match command {
                DisplayCommand::SolidRect { rect, color, clip } => {
                    rasterize_rect(
                        &mut framebuffer,
                        scene.width,
                        scene.height,
                        *rect,
                        *clip,
                        |_, _| *color,
                    )?;
                }
                DisplayCommand::LinearGradientRect {
                    rect,
                    gradient,
                    clip,
                } => {
                    gradient.validate()?;
                    rasterize_rect(
                        &mut framebuffer,
                        scene.width,
                        scene.height,
                        *rect,
                        *clip,
                        |x, y| {
                            gradient_color(
                                gradient.x0,
                                gradient.y0,
                                gradient.x1,
                                gradient.y1,
                                gradient.start_color,
                                gradient.end_color,
                                x,
                                y,
                            )
                        },
                    )?;
                }
                DisplayCommand::FillPath {
                    path,
                    fill_rule,
                    color,
                    clip,
                } => {
                    let segments = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
                    rasterize_path(
                        &mut framebuffer,
                        scene.width,
                        scene.height,
                        &segments,
                        *fill_rule,
                        *color,
                        *clip,
                    )?;
                }
                DisplayCommand::GlyphRun {
                    glyphs,
                    color,
                    clip,
                } => {
                    rasterize_glyph_run(
                        &mut framebuffer,
                        scene.width,
                        scene.height,
                        glyphs,
                        *color,
                        *clip,
                    )?;
                }
            }
        }

        let mut pixels = Vec::with_capacity(pixel_count.saturating_mul(4));
        for color in framebuffer {
            pixels.extend_from_slice(&color.to_straight().to_rgba8_srgb());
        }
        Image::new(scene.width, scene.height, pixels)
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

    for y in y0..y1 {
        for x in x0..x1 {
            let mut covered = 0_u32;
            for sample_y in 0..REFERENCE_SAMPLES_PER_AXIS {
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
                    if in_clip && sample_is_filled(px, py, segments, fill_rule) {
                        covered += 1;
                    }
                }
            }
            let sample_count = REFERENCE_SAMPLES_PER_AXIS * REFERENCE_SAMPLES_PER_AXIS;
            let coverage = exact_u32_to_f32(covered) / exact_u32_to_f32(sample_count);
            if coverage == 0.0 {
                continue;
            }
            if coverage == 0.0 {
                continue;
            }
            blend_pixel(
                framebuffer,
                width,
                x,
                y,
                PremulLinearColor::from_straight(color).scaled_coverage(coverage),
            )?;
        }
    }
    Ok(())
}

/// Composites one placed glyph run over the framebuffer.
///
/// Each mask is sampled bilinearly at the destination pixel centers, so a
/// fractional pen position keeps its subpixel phase instead of snapping to a whole
/// pixel (see [`crate::glyph`]).
fn rasterize_glyph_run(
    framebuffer: &mut [PremulLinearColor],
    width: u32,
    height: u32,
    glyphs: &[GlyphPlacement],
    color: LinearColor,
    clip: Option<Rect>,
) -> Result<(), RasterError> {
    let premultiplied = PremulLinearColor::from_straight(color);
    for glyph in glyphs {
        let mask = &glyph.mask;
        if mask.is_empty() {
            continue;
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
                continue;
            };
            bounds = intersection;
        }
        let Some((x0, y0, x1, y1)) = bounds.pixel_bounds(width, height) else {
            continue;
        };
        for y in y0..y1 {
            let center_y = exact_u32_to_f32(y) + 0.5;
            if clip.is_some_and(|clip| center_y < clip.y0 || center_y >= clip.y1) {
                continue;
            }
            for x in x0..x1 {
                let center_x = exact_u32_to_f32(x) + 0.5;
                if clip.is_some_and(|clip| center_x < clip.x0 || center_x >= clip.x1) {
                    continue;
                }
                let coverage = mask.sample(center_x - origin_x, center_y - origin_y);
                if coverage == 0.0 {
                    continue;
                }
                blend_pixel(
                    framebuffer,
                    width,
                    x,
                    y,
                    premultiplied.scaled_coverage(coverage),
                )?;
            }
        }
    }
    Ok(())
}

/// Converts a mask offset to binary32. Mask edges are bounded by the atlas, so the
/// integer is exactly representable.
#[inline]
fn mask_offset(value: i32) -> f32 {
    #[allow(clippy::cast_precision_loss)] // bounded by the glyph atlas edge limit
    let converted = value as f32;
    converted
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
    *slot = color.source_over(dst);
    Ok(())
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
/// Spec: CSS Images 4 §3.5.2 (color stops on the gradient line).
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn gradient_color(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    start: LinearColor,
    end: LinearColor,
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
    let t = (numerator / len_sq).clamp(0.0, 1.0);
    LinearColor {
        r: start.r + ((end.r - start.r) * t),
        g: start.g + ((end.g - start.g) * t),
        b: start.b + ((end.b - start.b) * t),
        a: start.a + ((end.a - start.a) * t),
    }
}

/// Returns whether one point is inside the flattened path under `fill_rule`.
///
/// This exact crossing/winding evaluation is mirrored by the Tier B GPU shader.
#[must_use]
pub fn sample_is_filled(x: f32, y: f32, segments: &[LineSegment], fill_rule: FillRule) -> bool {
    match fill_rule {
        FillRule::NonZero => winding_number(x, y, segments) != 0,
        FillRule::EvenOdd => crossing_parity(x, y, segments),
    }
}

fn winding_number(x: f32, y: f32, segments: &[LineSegment]) -> i32 {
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

fn crossing_parity(x: f32, y: f32, segments: &[LineSegment]) -> bool {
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
    use crate::scene::DisplayCommand;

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
}
