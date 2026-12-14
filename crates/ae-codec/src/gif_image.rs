//! GIF first frame to straight RGBA8 through the pure-Rust `gif` crate.
//!
//! The logical-screen canvas starts fully transparent. The first frame is
//! placed at its descriptor offset and clipped to the canvas; its transparent
//! palette index becomes alpha 0. Later animation frames are never decoded.
//!
//! Spec: `GIF89a` §17-§23 (logical screen, image descriptor, color table, and
//! the graphic control extension transparency flag).

use std::num::NonZeroU64;

use gif::{ColorOutput, DecodeOptions, MemoryLimit};

use crate::error::CodecError;
use crate::png::{Image, MAX_IMAGE_BYTES};

/// Decodes the first frame of a GIF file into straight RGBA8.
pub(crate) fn decode_gif(input: &[u8]) -> Result<Image, CodecError> {
    let mut options = DecodeOptions::new();
    options.set_color_output(ColorOutput::Indexed);
    let limit =
        NonZeroU64::new(MAX_IMAGE_BYTES as u64).ok_or(CodecError::Invalid("memory limit"))?;
    options.set_memory_limit(MemoryLimit::Bytes(limit));
    let mut decoder = options
        .read_info(input)
        .map_err(|error| map_error(&error))?;
    let width = u32::from(decoder.width());
    let height = u32::from(decoder.height());
    let rgba_len = Image::checked_rgba_len(width, height)?;
    let (frame_width, left, top, transparent, indices) = {
        let frame = decoder
            .read_next_frame()
            .map_err(|error| map_error(&error))?
            .ok_or(CodecError::Malformed("gif frame"))?;
        if frame.width == 0 || frame.height == 0 {
            return Err(CodecError::Malformed("gif frame"));
        }
        let expected = usize::from(frame.width) * usize::from(frame.height);
        if frame.buffer.len() != expected {
            return Err(CodecError::Malformed("gif frame buffer"));
        }
        (
            frame.width,
            frame.left,
            frame.top,
            frame.transparent,
            frame.buffer.to_vec(),
        )
    };
    let palette = decoder
        .palette()
        .map_err(|error| map_error(&error))?
        .to_vec();
    let colors = palette.as_chunks::<3>().0;
    let canvas_width = usize::try_from(width).map_err(|_| CodecError::OversizedImage)?;
    let canvas_height = usize::try_from(height).map_err(|_| CodecError::OversizedImage)?;
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(rgba_len)
        .map_err(|_| CodecError::OversizedImage)?;
    rgba.resize(rgba_len, 0);
    let stride = usize::from(frame_width);
    for (row_index, row) in indices.chunks_exact(stride).enumerate() {
        let canvas_y = usize::from(top) + row_index;
        if canvas_y >= canvas_height {
            break;
        }
        for (column, &index) in row.iter().enumerate() {
            if transparent == Some(index) {
                continue;
            }
            let canvas_x = usize::from(left) + column;
            if canvas_x >= canvas_width {
                break;
            }
            // GIF leaves out-of-range palette indices undefined; browsers show
            // them as opaque black, so the canvas already holds the color.
            let color = colors.get(usize::from(index)).copied().unwrap_or([0, 0, 0]);
            let offset = (canvas_y * canvas_width + canvas_x) * 4;
            let slot = rgba
                .get_mut(offset..offset + 4)
                .ok_or(CodecError::Malformed("gif canvas"))?;
            slot.copy_from_slice(&[color[0], color[1], color[2], 255]);
        }
    }
    Image::from_rgba(width, height, rgba)
}

fn map_error(error: &gif::DecodingError) -> CodecError {
    match error {
        gif::DecodingError::UnexpectedEof | gif::DecodingError::EndCodeNotFound => {
            CodecError::Truncated
        }
        gif::DecodingError::OutOfMemory | gif::DecodingError::MemoryLimit => {
            CodecError::OversizedImage
        }
        _ => CodecError::Malformed("gif"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_oversized_canvas_before_allocating() {
        let mut gif = b"GIF89a".to_vec();
        // 65535x65535 logical screen without a global color table.
        gif.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0]);
        // 1x1 image descriptor: the decoder reports the header before pixels.
        gif.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0]);
        assert_eq!(decode_gif(&gif), Err(CodecError::OversizedImage));
    }

    #[test]
    fn places_only_the_first_frame_on_a_transparent_canvas()
    -> Result<(), Box<dyn std::error::Error>> {
        let palette = [0, 0, 0, 255, 0, 0, 0, 0, 255];
        let mut bytes = Vec::new();
        {
            let mut encoder = gif::Encoder::new(&mut bytes, 4, 4, &palette)?;
            encoder.write_frame(&gif::Frame {
                width: 2,
                height: 2,
                left: 1,
                top: 1,
                transparent: Some(0),
                buffer: vec![0, 1, 2, 2].into(),
                ..gif::Frame::default()
            })?;
            encoder.write_frame(&gif::Frame {
                width: 4,
                height: 4,
                buffer: vec![1; 16].into(),
                ..gif::Frame::default()
            })?;
        }
        let image = decode_gif(&bytes)?;
        assert_eq!((image.width(), image.height()), (4, 4));
        let mut expected = vec![0_u8; 4 * 4 * 4];
        for (x, y, color) in [
            (2_usize, 1_usize, [255, 0, 0, 255]),
            (1, 2, [0, 0, 255, 255]),
            (2, 2, [0, 0, 255, 255]),
        ] {
            let offset = (y * 4 + x) * 4;
            expected[offset..offset + 4].copy_from_slice(&color);
        }
        assert_eq!(image.rgba(), expected);
        Ok(())
    }
}
