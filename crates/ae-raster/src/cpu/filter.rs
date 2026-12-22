use super::REFERENCE_FLATTEN_TOLERANCE;
use super::layer::LayerSurface;
use super::layer::PixelBounds;
use super::layer::backdrop_bounds;
use super::layer::transparent;
use super::path::rect_coverage;
use super::path::visit_path_coverage;
use crate::RasterError;
use crate::color::PremulLinearColor;
use crate::geometry::Rect;
use crate::geometry::exact_u32_to_f32;
use crate::path::FillRule;
/// Applies a separable Gaussian blur to one premultiplied linear-light layer.
///
/// Spec: Filter Effects 1 §8.3 — the `blur()` radius is the Gaussian standard
/// deviation, the filter region outside the layer is transparent, and the
/// result is clipped to the layer's bounds. Three box passes approximate the
/// Gaussian (the standard `boxes-for-gauss` construction); premultiplied linear
/// color makes the convolution commute with alpha, so all four channels blur
/// together.
pub(super) fn blur_layer(
    layer: &mut [PremulLinearColor],
    width: u32,
    height: u32,
    radius: f32,
) -> Result<(), RasterError> {
    blur_layer_with_edge(layer, width, height, radius, false)
}

pub(super) fn blur_box_radius(radius: f32) -> Result<usize, RasterError> {
    if !radius.is_finite() || radius < 0.0 {
        return Err(RasterError::Validation(format!(
            "blur radius must be finite and non-negative, got {radius}"
        )));
    }
    if radius < 0.5 {
        return Ok(0);
    }
    // Standard deviation to an odd box width for a three-pass approximation.
    let ideal = (12.0 * radius * radius / 3.0 + 1.0).sqrt();
    #[allow(clippy::cast_possible_truncation)] // ideal is finite and bounded by layer size
    let mut box_width = (ideal.round() as i64) | 1;
    if box_width < 1 {
        box_width = 1;
    }
    Ok(usize::try_from((box_width - 1) / 2).unwrap_or(0))
}

fn blur_layer_with_edge(
    layer: &mut [PremulLinearColor],
    width: u32,
    height: u32,
    radius: f32,
    edge_clamp: bool,
) -> Result<(), RasterError> {
    let box_radius = blur_box_radius(radius)?;
    if box_radius == 0 {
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
    let inv_window = 1.0 / window;
    let repeat = exact_u32_to_f32(u32::try_from(radius).unwrap_or(0));
    let last = width.saturating_sub(1);
    for y in 0..height {
        let row = y.saturating_mul(width);
        let src_row = &source[row..row + width];
        let dst_row = &mut destination[row..row + width];
        let mut sum = transparent();
        if edge_clamp {
            let left = src_row[0];
            sum = PremulLinearColor {
                r: left.r * repeat,
                g: left.g * repeat,
                b: left.b * repeat,
                a: left.a * repeat,
            };
            for sample in 0..=radius {
                accumulate(&mut sum, src_row[sample.min(last)]);
            }
        } else {
            for &px in &src_row[..=radius.min(last)] {
                accumulate(&mut sum, px);
            }
        }
        let left = src_row[0];
        let right = src_row[last];
        for (x, dst) in dst_row.iter_mut().enumerate() {
            *dst = PremulLinearColor {
                r: sum.r * inv_window,
                g: sum.g * inv_window,
                b: sum.b * inv_window,
                a: sum.a * inv_window,
            };
            let add_idx = x.saturating_add(radius).saturating_add(1);
            if add_idx < width {
                accumulate(&mut sum, src_row[add_idx]);
            } else if edge_clamp {
                accumulate(&mut sum, right);
            }
            if let Some(removed) = x.checked_sub(radius) {
                subtract(&mut sum, src_row[removed]);
            } else if edge_clamp {
                subtract(&mut sum, left);
            }
        }
    }
}

/// One vertical box pass using a row-major sliding window over column sums.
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
    let inv_window = 1.0 / window;
    let repeat = exact_u32_to_f32(u32::try_from(radius).unwrap_or(0));
    let last = height.saturating_sub(1);
    let top_row = &source[0..width];
    let bot_row = &source[last * width..(last + 1) * width];
    let mut col_sums = vec![transparent(); width];
    if edge_clamp {
        for (sum, &top) in col_sums.iter_mut().zip(top_row) {
            *sum = PremulLinearColor {
                r: top.r * repeat,
                g: top.g * repeat,
                b: top.b * repeat,
                a: top.a * repeat,
            };
        }
        for sample in 0..=radius {
            let row = sample.min(last) * width;
            let src_row = &source[row..row + width];
            for (sum, &px) in col_sums.iter_mut().zip(src_row) {
                accumulate(sum, px);
            }
        }
    } else {
        for sample in 0..=radius.min(last) {
            let row = sample * width;
            let src_row = &source[row..row + width];
            for (sum, &px) in col_sums.iter_mut().zip(src_row) {
                accumulate(sum, px);
            }
        }
    }
    for y in 0..height {
        let dst_row = &mut destination[y * width..(y + 1) * width];
        for (dst, &sum) in dst_row.iter_mut().zip(&col_sums) {
            *dst = PremulLinearColor {
                r: sum.r * inv_window,
                g: sum.g * inv_window,
                b: sum.b * inv_window,
                a: sum.a * inv_window,
            };
        }
        let add_idx = y.saturating_add(radius).saturating_add(1);
        if add_idx < height {
            let add_row = &source[add_idx * width..(add_idx + 1) * width];
            for (sum, &px) in col_sums.iter_mut().zip(add_row) {
                accumulate(sum, px);
            }
        } else if edge_clamp {
            for (sum, &px) in col_sums.iter_mut().zip(bot_row) {
                accumulate(sum, px);
            }
        }
        if let Some(removed) = y.checked_sub(radius) {
            let rem_row = &source[removed * width..(removed + 1) * width];
            for (sum, &px) in col_sums.iter_mut().zip(rem_row) {
                subtract(sum, px);
            }
        } else if edge_clamp {
            for (sum, &px) in col_sums.iter_mut().zip(top_row) {
                subtract(sum, px);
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

pub(super) fn subtract(sum: &mut PremulLinearColor, pixel: PremulLinearColor) {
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
pub(super) fn apply_layer_filter(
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
        crate::scene::LayerFilter::None
        | crate::scene::LayerFilter::Blur { .. }
        | crate::scene::LayerFilter::DropShadow { .. } => src,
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

/// Applies CSS Filter Effects 1 §9 `drop-shadow(dx dy blur color)` to `layer`.
///
/// Extracts the layer's alpha silhouette, tints it with `color`, offsets it by
/// `(dx, dy)` (rounded to device pixels), blurs by standard deviation `blur`,
/// and composites the original `layer` over the resulting shadow.
pub(super) fn apply_drop_shadow(
    layer: &mut LayerSurface,
    dx: f32,
    dy: f32,
    blur: f32,
    color: crate::color::LinearColor,
) -> Result<(), RasterError> {
    if !dx.is_finite() || !dy.is_finite() || !blur.is_finite() || blur < 0.0 {
        return Err(RasterError::Validation(
            "drop-shadow() offsets must be finite and blur must be non-negative".into(),
        ));
    }
    let w = layer.width as usize;
    let h = layer.height as usize;
    if w == 0 || h == 0 || color.a <= 0.0 {
        return Ok(());
    }
    let shadow_color = PremulLinearColor::from_straight(color);
    let mut shadow = vec![transparent(); w.saturating_mul(h)];
    #[allow(clippy::cast_possible_truncation)]
    let shift_x = dx.round() as i64;
    #[allow(clippy::cast_possible_truncation)]
    let shift_y = dy.round() as i64;
    for y in 0..h {
        let dst_y = i64::try_from(y).unwrap_or(0).saturating_add(shift_y);
        if dst_y < 0 || dst_y >= i64::try_from(h).unwrap_or(0) {
            continue;
        }
        let Ok(out_row) = usize::try_from(dst_y) else {
            continue;
        };
        for x in 0..w {
            let src = layer.pixels[y * w + x];
            if src.a <= 0.0 {
                continue;
            }
            let dst_x = i64::try_from(x).unwrap_or(0).saturating_add(shift_x);
            if dst_x < 0 || dst_x >= i64::try_from(w).unwrap_or(0) {
                continue;
            }
            let Ok(out_col) = usize::try_from(dst_x) else {
                continue;
            };
            let a = src.a.clamp(0.0, 1.0);
            shadow[out_row * w + out_col] = PremulLinearColor {
                r: shadow_color.r * a,
                g: shadow_color.g * a,
                b: shadow_color.b * a,
                a: shadow_color.a * a,
            };
        }
    }
    blur_layer(&mut shadow, layer.width, layer.height, blur)?;
    for (dst, &under) in layer.pixels.iter_mut().zip(&shadow) {
        *dst = super::composite_srgb(*dst, under);
    }
    Ok(())
}
fn copy_backdrop_region(
    framebuffer: &LayerSurface,
    under: &[LayerSurface],
    src: PixelBounds,
) -> Result<(Vec<PremulLinearColor>, usize), RasterError> {
    let sw = src.x1 - src.x0;
    let sh = src.y1 - src.y0;
    let buf_width = usize::try_from(sw)
        .map_err(|_| RasterError::Validation("backdrop width does not fit usize".into()))?;
    let buf_height = usize::try_from(sh)
        .map_err(|_| RasterError::Validation("backdrop height does not fit usize".into()))?;
    let mut buf = Vec::with_capacity(buf_width.saturating_mul(buf_height));
    if under.is_empty()
        && src.x0 >= framebuffer.ox
        && src.x1 <= framebuffer.ox + framebuffer.width
        && src.y0 >= framebuffer.oy
        && src.y1 <= framebuffer.oy + framebuffer.height
    {
        let fb_w = framebuffer.width as usize;
        let local_x0 = (src.x0 - framebuffer.ox) as usize;
        for py in src.y0..src.y1 {
            let row_start = ((py - framebuffer.oy) as usize) * fb_w + local_x0;
            buf.extend_from_slice(&framebuffer.pixels[row_start..row_start + buf_width]);
        }
    } else {
        buf.resize(buf_width.saturating_mul(buf_height), transparent());
        for layer in under.iter().chain(std::iter::once(framebuffer)) {
            for py in src.y0..src.y1 {
                let row = ((py - src.y0) as usize) * buf_width;
                for px in src.x0..src.x1 {
                    let Some(sample) = layer.pixel(px, py) else {
                        continue;
                    };
                    if sample.a > 0.0 {
                        let dst = &mut buf[row + ((px - src.x0) as usize)];
                        *dst = super::composite_srgb(sample, *dst);
                    }
                }
            }
        }
    }
    Ok((buf, buf_width))
}

/// Applies a backdrop filter to the innermost open surface of a layer stack,
/// reading the backdrop through every surface below it.
#[allow(clippy::too_many_arguments)]
pub(super) fn rasterize_backdrop_in_stack(
    stack: &mut [LayerSurface],
    width: u32,
    height: u32,
    rect: Rect,
    mask: Option<&crate::path::Path>,
    filters: &[crate::scene::LayerFilter],
    clip: Option<Rect>,
) -> Result<(), RasterError> {
    let (frame, under) = stack
        .split_last_mut()
        .ok_or_else(|| RasterError::Validation("raster framebuffer is missing".into()))?;
    rasterize_backdrop_filter(frame, under, width, height, rect, mask, filters, clip)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn rasterize_backdrop_filter(
    framebuffer: &mut LayerSurface,
    under: &[LayerSurface],
    width: u32,
    height: u32,
    rect: Rect,
    mask: Option<&crate::path::Path>,
    filters: &[crate::scene::LayerFilter],
    clip: Option<Rect>,
) -> Result<(), RasterError> {
    let Some((dst, src)) = backdrop_bounds(rect, filters, clip, width, height) else {
        return Ok(());
    };
    let Some(dst_clamped) = framebuffer.bounds().and_then(|fb| fb.intersection(dst)) else {
        return Ok(());
    };
    let effective = if let Some(clip) = clip {
        let Some(intersection) = rect.intersection(clip) else {
            return Ok(());
        };
        intersection
    } else {
        rect
    };
    let (sx0, sy0, sw, sh) = (src.x0, src.y0, src.x1 - src.x0, src.y1 - src.y0);
    let (mut buf, buf_width) = copy_backdrop_region(framebuffer, under, src)?;
    for &filter in filters {
        match filter {
            crate::scene::LayerFilter::Blur { radius } => {
                blur_layer_with_edge(&mut buf, sw, sh, radius, true)?;
            }
            crate::scene::LayerFilter::DropShadow {
                dx,
                dy,
                blur,
                color,
            } => {
                let mut temp = LayerSurface {
                    ox: sx0,
                    oy: sy0,
                    width: sw,
                    height: sh,
                    pixels: buf,
                };
                apply_drop_shadow(&mut temp, dx, dy, blur, color)?;
                buf = temp.pixels;
            }
            other => {
                for px in &mut buf {
                    *px = apply_layer_filter(*px, other);
                }
            }
        }
    }
    let write_back = |fb: &mut LayerSurface, x: u32, y: u32, cov: f32| {
        if cov <= 0.0 {
            return;
        }
        let Some(orig) = fb.pixel(x, y) else {
            return;
        };
        let buf_idx = ((y - sy0) as usize) * buf_width + ((x - sx0) as usize);
        let filtered = buf[buf_idx];
        let inv = 1.0 - cov;
        fb.set_pixel(
            x,
            y,
            PremulLinearColor {
                r: orig.r * inv + filtered.r * cov,
                g: orig.g * inv + filtered.g * cov,
                b: orig.b * inv + filtered.b * cov,
                a: orig.a * inv + filtered.a * cov,
            },
        );
    };
    if let Some(path) = mask {
        let segments = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
        visit_path_coverage(
            &segments,
            FillRule::NonZero,
            Some(effective),
            width,
            height,
            Some(dst_clamped),
            |x, y, cov| {
                write_back(framebuffer, x, y, cov);
                Ok(())
            },
        )?;
    } else {
        for y in dst_clamped.y0..dst_clamped.y1 {
            for x in dst_clamped.x0..dst_clamped.x1 {
                let cx = exact_u32_to_f32(x) + 0.5;
                let cy = exact_u32_to_f32(y) + 0.5;
                let cov = rect_coverage(effective, cx, cy);
                write_back(framebuffer, x, y, cov);
            }
        }
    }
    Ok(())
}
