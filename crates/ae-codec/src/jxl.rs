//! JPEG XL still and animated decoding through pure-Rust `jxl` (`libjxl/jxl-rs`).
//!
//! Selected over `jxl-oxide` 0.12.6 after benchmarking WPT `/jpegxl/resources`
//! (both decoded 47/52 valid files; `jxl-rs` 0.8.0 finished in 1235.68 ms vs
//! 3059.35 ms for `jxl-oxide`, 2.48x faster).
//!
//! Spec: ISO/IEC 18181-1 (JPEG XL core coding system); ISO/IEC 18181-2 (file format).

use jxl::api::{
    Event, JxlColorType, JxlDataFormat, JxlDecoder, JxlDecoderOptions, JxlOutputBuffer,
    JxlPixelFormat,
};

use crate::animation::{AnimatedImage, AnimationFrame, LoopCount, check_animation_budget};
use crate::error::CodecError;
use crate::png::{Image, MAX_IMAGE_BYTES};

const JXL_CODESTREAM_MAGIC: [u8; 2] = [0xFF, 0x0A];
const JXL_CONTAINER_MAGIC: [u8; 12] = [
    0x00, 0x00, 0x00, 0x0C, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A,
];

/// Whether `bytes` begins with a JPEG XL bare codestream or container signature.
pub(crate) fn is_jxl(bytes: &[u8]) -> bool {
    bytes.starts_with(&JXL_CODESTREAM_MAGIC) || bytes.starts_with(&JXL_CONTAINER_MAGIC)
}

fn jxl_options() -> JxlDecoderOptions {
    let mut opts = JxlDecoderOptions::default();
    opts.adjust_orientation = true;
    opts.coalescing = true;
    opts.skip_preview = true;
    opts.sample_limit = Some(MAX_IMAGE_BYTES);
    opts
}

/// Decodes the first visible frame of a JPEG XL image into straight RGBA8.
pub(crate) fn decode_jxl(bytes: &[u8]) -> Result<Image, CodecError> {
    let anim = decode_jxl_frames(bytes, true)?;
    anim.frames
        .into_iter()
        .next()
        .map(|frame| frame.image)
        .ok_or(CodecError::Malformed("jxl frame"))
}

/// Decodes all coalesced frames of an animated JPEG XL image (or wraps a still image).
pub(crate) fn decode_jxl_animation(bytes: &[u8]) -> Result<AnimatedImage, CodecError> {
    decode_jxl_frames(bytes, false)
}

fn configure_basic_info(
    decoder: &mut JxlDecoder,
    scratch: &mut Vec<u8>,
) -> Result<((u32, u32, usize), LoopCount), CodecError> {
    let info = decoder
        .basic_info()
        .ok_or(CodecError::Malformed("jxl basic info"))?;
    let width = u32::try_from(info.size.0).map_err(|_| CodecError::OversizedImage)?;
    let height = u32::try_from(info.size.1).map_err(|_| CodecError::OversizedImage)?;
    let rgba_len = Image::checked_rgba_len(width, height)?;
    // Passing one `None` per extra channel prevents `jxl-rs` 0.8.0 from
    // asserting in `frame/render.rs` when extra channels are present.
    let extra_channel_format = vec![None; info.extra_channels.len()];
    let loop_count = info
        .animation
        .as_ref()
        .map_or(LoopCount::Finite(1), |anim| {
            if anim.num_loops == 0 {
                LoopCount::Infinite
            } else {
                LoopCount::Finite(anim.num_loops)
            }
        });
    decoder
        .set_pixel_format(JxlPixelFormat {
            color_type: JxlColorType::Rgba,
            color_data_format: Some(JxlDataFormat::U8 { bit_depth: 8 }),
            extra_channel_format,
        })
        .map_err(|err| map_error(&err))?;
    scratch
        .try_reserve_exact(rgba_len)
        .map_err(|_| CodecError::OversizedImage)?;
    scratch.resize(rgba_len, 0);
    Ok(((width, height, rgba_len), loop_count))
}

fn decode_jxl_frames(bytes: &[u8], first_only: bool) -> Result<AnimatedImage, CodecError> {
    let mut decoder = JxlDecoder::new(jxl_options());
    let mut input: &[u8] = bytes;
    let mut dims: Option<(u32, u32, usize)> = None;
    let mut loop_count = LoopCount::Finite(1);
    let mut frames = Vec::new();
    let mut accumulated_bytes = 0_usize;
    let mut scratch = Vec::new();
    let mut last_duration_ms = 0_u32;

    loop {
        if dims.is_none() {
            match decoder
                .process(&mut input, None, None)
                .map_err(|err| map_error(&err))?
            {
                Event::BasicInfo => {
                    let (configured_dims, configured_loops) =
                        configure_basic_info(&mut decoder, &mut scratch)?;
                    dims = Some(configured_dims);
                    loop_count = configured_loops;
                }
                Event::NeedMoreInput { .. } => return Err(CodecError::Truncated),
                Event::FrameHeader | Event::FrameComplete { .. } | Event::Complete => {}
            }
            continue;
        }

        let Some((width, height, rgba_len)) = dims else {
            return Err(CodecError::Malformed("jxl state"));
        };
        let bytes_per_row = usize::try_from(width)
            .ok()
            .and_then(|w| w.checked_mul(4))
            .ok_or(CodecError::OversizedImage)?;
        let rows = usize::try_from(height).map_err(|_| CodecError::OversizedImage)?;
        let event = {
            let mut buffers = [JxlOutputBuffer::new(&mut scratch, rows, bytes_per_row)];
            decoder
                .process(&mut input, Some(&mut buffers), None)
                .map_err(|err| map_error(&err))?
        };
        match event {
            Event::FrameHeader => {
                if let Some(header) = decoder.frame_header() {
                    last_duration_ms = frame_duration_ms(header.duration.unwrap_or(0.0));
                }
            }
            Event::FrameComplete { has_more_frames } => {
                accumulated_bytes =
                    check_animation_budget(accumulated_bytes, frames.len(), rgba_len)?;
                frames.push(AnimationFrame {
                    image: Image::from_rgba(width, height, scratch.clone())?,
                    duration_ms: last_duration_ms,
                });
                last_duration_ms = 0;
                if first_only || !has_more_frames {
                    return Ok(AnimatedImage {
                        width,
                        height,
                        loop_count,
                        frames,
                    });
                }
                scratch.fill(0);
            }
            Event::Complete => {
                if frames.is_empty() {
                    return Err(CodecError::Malformed("jxl frame"));
                }
                return Ok(AnimatedImage {
                    width,
                    height,
                    loop_count,
                    frames,
                });
            }
            Event::NeedMoreInput { .. } => return Err(CodecError::Truncated),
            Event::BasicInfo => {}
        }
    }
}

fn frame_duration_ms(duration_seconds: f64) -> u32 {
    if !duration_seconds.is_finite() || duration_seconds <= 0.0 {
        return 0;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ms = (duration_seconds * 1000.0)
        .round()
        .clamp(0.0, f64::from(u32::MAX)) as u32;
    ms
}

fn map_error(error: &jxl::error::Error) -> CodecError {
    let text = error.to_string();
    if text.contains("limit") || text.contains("too large") {
        CodecError::OversizedImage
    } else if text.contains("Unexpected end") || text.contains("truncated") {
        CodecError::Truncated
    } else {
        CodecError::Malformed("jxl")
    }
}
