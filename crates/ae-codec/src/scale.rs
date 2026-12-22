//! Area-averaging downscaler for decoding images to display size.
//!
//! Downscales strictly when the source exceeds the target box; never upscales.
//! Averages color channels in premultiplied-alpha space so transparent fringes
//! do not bleed dark halos into neighboring opaque pixels.

use crate::error::CodecError;
use crate::png::Image;

/// Computes aspect-preserving target dimensions fitting inside `max_width x max_height`,
/// never exceeding `(width, height)`.
#[must_use]
pub fn fit_within(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    if width == 0 || height == 0 || max_width == 0 || max_height == 0 {
        return (width, height);
    }
    if width <= max_width && height <= max_height {
        return (width, height);
    }
    let scale_w = f64::from(max_width) / f64::from(width);
    let scale_h = f64::from(max_height) / f64::from(height);
    let scale = scale_w.min(scale_h);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let out_w = (f64::from(width) * scale).round().max(1.0) as u32;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let out_h = (f64::from(height) * scale).round().max(1.0) as u32;
    (out_w.min(width), out_h.min(height))
}

/// Downscales `image` to fit within `max_width x max_height` using premultiplied
/// area averaging. Returns a clone when the image already fits.
///
/// # Errors
/// Returns [`CodecError::OversizedImage`] if output allocation fails.
pub fn downscale_image(
    image: &Image,
    max_width: u32,
    max_height: u32,
) -> Result<Image, CodecError> {
    let (target_w, target_h) = fit_within(image.width(), image.height(), max_width, max_height);
    if target_w == image.width() && target_h == image.height() {
        return Ok(image.clone());
    }
    downscale_exact(image, target_w, target_h)
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn downscale_exact(image: &Image, target_w: u32, target_h: u32) -> Result<Image, CodecError> {
    let src_w = usize::try_from(image.width()).map_err(|_| CodecError::OversizedImage)?;
    let src_h = usize::try_from(image.height()).map_err(|_| CodecError::OversizedImage)?;
    let dst_w = usize::try_from(target_w).map_err(|_| CodecError::OversizedImage)?;
    let dst_h = usize::try_from(target_h).map_err(|_| CodecError::OversizedImage)?;
    let rgba_len = Image::checked_rgba_len(target_w, target_h)?;
    let mut out = Vec::new();
    out.try_reserve_exact(rgba_len)
        .map_err(|_| CodecError::OversizedImage)?;
    let src = image.rgba();

    let x_scale = src_w as f64 / dst_w as f64;
    let y_scale = src_h as f64 / dst_h as f64;

    for dy in 0..dst_h {
        let y0 = dy as f64 * y_scale;
        let y1 = ((dy + 1) as f64 * y_scale).min(src_h as f64);
        let row_start = y0.floor() as usize;
        let row_end = (y1.ceil() as usize).min(src_h);
        for dx in 0..dst_w {
            let x0 = dx as f64 * x_scale;
            let x1 = ((dx + 1) as f64 * x_scale).min(src_w as f64);
            let col_start = x0.floor() as usize;
            let col_end = (x1.ceil() as usize).min(src_w);

            let mut weight_sum = 0.0_f64;
            let mut r_sum = 0.0_f64;
            let mut g_sum = 0.0_f64;
            let mut b_sum = 0.0_f64;
            let mut a_sum = 0.0_f64;

            for sy in row_start..row_end {
                let wy = (y1.min((sy + 1) as f64) - y0.max(sy as f64)).max(0.0);
                for sx in col_start..col_end {
                    let wx = (x1.min((sx + 1) as f64) - x0.max(sx as f64)).max(0.0);
                    let w = wx * wy;
                    if w <= 0.0 {
                        continue;
                    }
                    let off = (sy * src_w + sx) * 4;
                    let Some(px) = src.get(off..off + 4) else {
                        continue;
                    };
                    let a = f64::from(px[3]) / 255.0;
                    r_sum += f64::from(px[0]) * a * w;
                    g_sum += f64::from(px[1]) * a * w;
                    b_sum += f64::from(px[2]) * a * w;
                    a_sum += a * w;
                    weight_sum += w;
                }
            }

            if weight_sum <= 0.0 || a_sum <= 0.0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let out_a = (a_sum / weight_sum).clamp(0.0, 1.0);
            let r = (r_sum / a_sum).round().clamp(0.0, 255.0) as u8;
            let g = (g_sum / a_sum).round().clamp(0.0, 255.0) as u8;
            let b = (b_sum / a_sum).round().clamp(0.0, 255.0) as u8;
            let a = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
            out.extend_from_slice(&[r, g, b, a]);
        }
    }
    Image::from_rgba(target_w, target_h, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_aspect_ratio_without_upscaling() {
        assert_eq!(fit_within(100, 50, 200, 200), (100, 50));
        assert_eq!(fit_within(1000, 500, 200, 200), (200, 100));
        assert_eq!(fit_within(500, 1000, 200, 200), (100, 200));
        assert_eq!(fit_within(10, 10, 0, 100), (10, 10));
    }

    #[test]
    fn downscale_averages_premultiplied_without_dark_halo() -> Result<(), CodecError> {
        // Left pixel opaque red, right pixel transparent black.
        let rgba = vec![255, 0, 0, 255, 0, 0, 0, 0];
        let src = Image::from_rgba(2, 1, rgba)?;
        let dst = downscale_image(&src, 1, 1)?;
        assert_eq!((dst.width(), dst.height()), (1, 1));
        assert_eq!(dst.rgba(), &[255, 0, 0, 128]);
        Ok(())
    }
}
