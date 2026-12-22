//! Multi-frame animation container types and straight-RGBA canvas compositing.
//!
//! Spec: `GIF89a` §22–§23; APNG Specification (PNG Third Edition §5.6 / §11.3.7);
//! WebP Container Specification (`ANIM` / `ANMF`).

use crate::error::CodecError;
use crate::gif_image::decode_gif_animation;
use crate::image::{Container, sniff};
use crate::png::{Image, decode_png};
use crate::webp::decode_webp_animation;

/// Maximum total decoded pixel bytes retained across one animation's frames.
///
/// Caps memory on adversarial multi-frame GIF/APNG/WebP inputs while still
/// fitting realistic multi-second animations (e.g., 128 frames at 512x512).
pub const MAX_ANIMATION_BYTES: usize = 128 * 1024 * 1024;

/// Maximum number of frames decoded from one animated image.
pub const MAX_ANIMATION_FRAMES: usize = 4096;

/// Repeat count declared by an animated image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopCount {
    /// Loop forever (`NETSCAPE2.0` count 0, APNG `num_plays == 0`, WebP `ANIM` loop 0).
    Infinite,
    /// Play the animation the given number of times (at least 1).
    Finite(u32),
}

/// One composited animation frame in straight RGBA8 with its display duration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnimationFrame {
    /// Full logical-canvas image after applying disposal and blending.
    pub image: Image,
    /// Frame display duration in milliseconds.
    pub duration_ms: u32,
}

/// Decoded still or animated image with composited full-canvas frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnimatedImage {
    /// Logical canvas width in pixels.
    pub width: u32,
    /// Logical canvas height in pixels.
    pub height: u32,
    /// Repeat count for playback.
    pub loop_count: LoopCount,
    /// Composited frames in display order (always non-empty on `Ok`).
    pub frames: Vec<AnimationFrame>,
}

impl AnimatedImage {
    /// Wraps a single still image as a one-frame non-looping animation.
    #[must_use]
    pub fn still(image: Image) -> Self {
        let width = image.width();
        let height = image.height();
        Self {
            width,
            height,
            loop_count: LoopCount::Finite(1),
            frames: vec![AnimationFrame {
                image,
                duration_ms: 0,
            }],
        }
    }

    /// Total duration of one full play through all frames, in milliseconds.
    #[must_use]
    pub fn total_duration_ms(&self) -> u64 {
        self.frames.iter().fold(0_u64, |sum, frame| {
            sum.saturating_add(u64::from(frame.duration_ms))
        })
    }
}

/// Decodes all frames of an animated GIF, WebP, or APNG (or wraps a still image
/// of any supported container as a single-frame [`AnimatedImage`]).
///
/// # Errors
/// Returns [`CodecError::OversizedImage`] when the total decoded frame bytes
/// exceed [`MAX_ANIMATION_BYTES`] or frame count exceeds [`MAX_ANIMATION_FRAMES`],
/// [`CodecError::UnknownFormat`] when the container signature is unrecognized,
/// and format-specific errors otherwise.
pub fn decode_animation(bytes: &[u8]) -> Result<AnimatedImage, CodecError> {
    match sniff(bytes) {
        Some(Container::Gif) => decode_gif_animation(bytes),
        Some(Container::Webp) => decode_webp_animation(bytes),
        Some(Container::Png) => match crate::apng::decode_apng(bytes)? {
            Some(animation) => Ok(animation),
            None => Ok(AnimatedImage::still(decode_png(bytes)?)),
        },
        Some(Container::Avif) => crate::avif::decode_avif_animation(bytes),
        Some(Container::Jxl) => crate::jxl::decode_jxl_animation(bytes),
        _ => Ok(AnimatedImage::still(crate::image::decode_image(bytes)?)),
    }
}

/// Checks that storing `frame_count` frames of `rgba_len` bytes stays within
/// [`MAX_ANIMATION_FRAMES`] and [`MAX_ANIMATION_BYTES`].
pub(crate) fn check_animation_budget(
    accumulated_bytes: usize,
    frame_count: usize,
    rgba_len: usize,
) -> Result<usize, CodecError> {
    if frame_count >= MAX_ANIMATION_FRAMES {
        return Err(CodecError::OversizedImage);
    }
    let next = accumulated_bytes
        .checked_add(rgba_len)
        .ok_or(CodecError::OversizedImage)?;
    if next > MAX_ANIMATION_BYTES {
        return Err(CodecError::OversizedImage);
    }
    Ok(next)
}

/// Clears a rectangle in a straight-RGBA8 canvas to transparent black `[0, 0, 0, 0]`.
pub(crate) fn clear_rect(
    canvas: &mut [u8],
    canvas_width: usize,
    canvas_height: usize,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
) {
    let x_end = x.saturating_add(width).min(canvas_width);
    let y_end = y.saturating_add(height).min(canvas_height);
    for row in y..y_end {
        let start = row
            .saturating_mul(canvas_width)
            .saturating_add(x)
            .saturating_mul(4);
        let end = row
            .saturating_mul(canvas_width)
            .saturating_add(x_end)
            .saturating_mul(4);
        if let Some(slice) = canvas.get_mut(start..end) {
            slice.fill(0);
        }
    }
}

/// Composites straight-RGBA8 `src` pixel over straight-RGBA8 `dst` pixel using Porter-Duff `src-over`.
pub(crate) fn blend_src_over(src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    let sa = u32::from(src[3]);
    if sa == 255 {
        return src;
    }
    if sa == 0 {
        return dst;
    }
    let da = u32::from(dst[3]);
    if da == 0 {
        return src;
    }
    // Straight-alpha Porter-Duff over in integer math scaled by 255.
    let inv_sa = 255 - sa;
    let out_a_255 = sa * 255 + da * inv_sa;
    if out_a_255 == 0 {
        return [0, 0, 0, 0];
    }
    let blend_channel = |s: u8, d: u8| -> u8 {
        let num = u32::from(s) * sa * 255 + u32::from(d) * da * inv_sa;
        let rounded = (num + out_a_255 / 2) / out_a_255;
        u8::try_from(rounded.min(255)).unwrap_or(255)
    };
    let out_a = u8::try_from(((out_a_255 + 127) / 255).min(255)).unwrap_or(255);
    [
        blend_channel(src[0], dst[0]),
        blend_channel(src[1], dst[1]),
        blend_channel(src[2], dst[2]),
        out_a,
    ]
}

/// Copies or alpha-blends a straight-RGBA8 frame rectangle onto `canvas`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn blit_rgba_rect(
    canvas: &mut [u8],
    canvas_width: usize,
    canvas_height: usize,
    frame: &[u8],
    frame_width: usize,
    frame_height: usize,
    left: usize,
    top: usize,
    blend_over: bool,
) -> Result<(), CodecError> {
    for row in 0..frame_height {
        let cy = top.saturating_add(row);
        if cy >= canvas_height {
            break;
        }
        let copy_width = frame_width.min(canvas_width.saturating_sub(left));
        for col in 0..copy_width {
            let src_off = row
                .checked_mul(frame_width)
                .and_then(|o| o.checked_add(col))
                .and_then(|o| o.checked_mul(4))
                .ok_or(CodecError::Malformed("animation frame offset"))?;
            let dst_off = cy
                .checked_mul(canvas_width)
                .and_then(|o| o.checked_add(left + col))
                .and_then(|o| o.checked_mul(4))
                .ok_or(CodecError::Malformed("animation canvas offset"))?;
            let src_slice = frame
                .get(src_off..src_off + 4)
                .ok_or(CodecError::Malformed("animation frame buffer"))?;
            let dst_slice = canvas
                .get_mut(dst_off..dst_off + 4)
                .ok_or(CodecError::Malformed("animation canvas buffer"))?;
            let src = [src_slice[0], src_slice[1], src_slice[2], src_slice[3]];
            if blend_over {
                let dst = [dst_slice[0], dst_slice[1], dst_slice[2], dst_slice[3]];
                dst_slice.copy_from_slice(&blend_src_over(src, dst));
            } else {
                dst_slice.copy_from_slice(&src);
            }
        }
    }
    Ok(())
}
