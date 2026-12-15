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
    decode_gif_inner(input, true)
}

fn decode_gif_inner(input: &[u8], allow_default_palette_retry: bool) -> Result<Image, CodecError> {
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
    let missing_global_palette = decoder.global_palette().is_none();
    let (frame_width, left, top, transparent, local_palette, indices) = {
        let frame = match decoder.read_next_frame() {
            Ok(Some(frame)) => frame,
            Ok(None) => return Err(CodecError::Malformed("gif frame")),
            Err(gif::DecodingError::Format(_))
                if allow_default_palette_retry
                    && missing_global_palette
                    && has_no_global_color_table(input) =>
            {
                // Spec: GIF89a §18/§20/§23. Both global and local color tables
                // are optional; browsers decode palette-less frames (such as
                // 1x1 transparent GIF89a placeholders) using a default black
                // palette while still honoring the graphic-control transparency
                // index. The `gif` crate rejects frames without any color
                // table, so supply a minimal 2-entry black global color table
                // (6 bytes after the 13-byte header; GIF has no absolute byte
                // offsets) and retry once.
                let mut patched = Vec::new();
                patched
                    .try_reserve_exact(input.len().saturating_add(6))
                    .map_err(|_| CodecError::OversizedImage)?;
                patched.extend_from_slice(&input[..13]);
                patched[10] = (patched[10] & !0x07) | 0x80;
                patched.extend_from_slice(&[0; 6]);
                patched.extend_from_slice(&input[13..]);
                return decode_gif_inner(&patched, false);
            }
            Err(error) => return Err(map_error(&error)),
        };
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
            frame.palette.clone(),
            frame.buffer.to_vec(),
        )
    };
    // Spec: GIF89a §18/§20-§21. Prefer the frame's local color table when
    // present, then fall back to the global color table.
    let palette = match local_palette {
        Some(local) => local,
        None => decoder.palette().unwrap_or(&[]).to_vec(),
    };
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

fn has_no_global_color_table(input: &[u8]) -> bool {
    input.len() >= 13
        && (input.starts_with(b"GIF87a") || input.starts_with(b"GIF89a"))
        && (input[10] & 0x80) == 0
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

    #[test]
    fn decodes_paletteless_transparent_gif89a_placeholder() -> Result<(), Box<dyn std::error::Error>>
    {
        // Spec: GIF89a §18/§23 — a 1x1 transparent GIF89a with neither a
        // global nor a local color table is valid and decodes to [0, 0, 0, 0].
        let bytes: [u8; 37] = [
            71, 73, 70, 56, 57, 97, 1, 0, 1, 0, 112, 0, 0, 33, 249, 4, 1, 0, 0, 0, 0, 44, 0, 0, 0,
            0, 1, 0, 1, 0, 0, 2, 2, 68, 1, 0, 59,
        ];
        let image = decode_gif(&bytes)?;
        assert_eq!((image.width(), image.height()), (1, 1));
        assert_eq!(image.rgba(), &[0, 0, 0, 0]);
        Ok(())
    }

    #[test]
    fn decodes_frame_with_local_color_table_and_no_global_palette()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut bytes = Vec::new();
        {
            let mut encoder = gif::Encoder::new(&mut bytes, 2, 1, &[])?;
            encoder.write_frame(&gif::Frame {
                width: 2,
                height: 1,
                palette: Some(vec![10, 20, 30, 40, 50, 60]),
                buffer: vec![0, 1].into(),
                ..gif::Frame::default()
            })?;
        }
        let image = decode_gif(&bytes)?;
        assert_eq!((image.width(), image.height()), (2, 1));
        assert_eq!(image.rgba(), &[10, 20, 30, 255, 40, 50, 60, 255]);
        Ok(())
    }
}
