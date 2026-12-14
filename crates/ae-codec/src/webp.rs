//! WebP still images to straight RGBA8 through the pure-Rust `image-webp` crate.
//!
//! Covers lossy VP8 and lossless VP8L bitstreams, simple and extended still
//! images with or without alpha, and returns the first frame of an animation.
//! Extended color profiles and Exif orientation are not applied by this module.
//!
//! Spec: WebP Container Specification (RIFF chunk layout, VP8X flags, ANIM and
//! ANMF frames); RFC 6386 (VP8); WebP Lossless Bitstream Specification.

use std::io::Cursor;

use image_webp::{DecodingError, WebPDecoder};

use crate::error::CodecError;
use crate::png::{Image, MAX_IMAGE_BYTES};

/// Decodes a static WebP or the first frame of an animated WebP into RGBA8.
pub(crate) fn decode_webp(input: &[u8]) -> Result<Image, CodecError> {
    let mut decoder = WebPDecoder::new(Cursor::new(input)).map_err(|error| map_error(&error))?;
    let (width, height) = decoder.dimensions();
    let rgba_len = Image::checked_rgba_len(width, height)?;
    decoder.set_memory_limit(MAX_IMAGE_BYTES);
    let has_alpha = decoder.has_alpha();
    let buffer_size = if has_alpha {
        rgba_len
    } else {
        rgba_len / 4 * 3
    };
    if decoder.output_buffer_size() != Some(buffer_size) {
        return Err(CodecError::Malformed("webp pixel layout"));
    }
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(buffer_size)
        .map_err(|_| CodecError::OversizedImage)?;
    buffer.resize(buffer_size, 0);
    decoder
        .read_image(&mut buffer)
        .map_err(|error| map_error(&error))?;
    if has_alpha {
        return Image::from_rgba(width, height, buffer);
    }
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(rgba_len)
        .map_err(|_| CodecError::OversizedImage)?;
    for rgb in buffer.as_chunks::<3>().0 {
        rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
    }
    Image::from_rgba(width, height, rgba)
}

fn map_error(error: &DecodingError) -> CodecError {
    match error {
        DecodingError::IoError(_) => CodecError::Truncated,
        DecodingError::MemoryLimitExceeded | DecodingError::ImageTooLarge => {
            CodecError::OversizedImage
        }
        DecodingError::UnsupportedFeature(_) => CodecError::Unsupported("WebP coding feature"),
        _ => CodecError::Malformed("webp"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_oversized_canvas_before_allocating() {
        let mut webp = b"RIFF".to_vec();
        webp.extend_from_slice(&22_u32.to_le_bytes());
        webp.extend_from_slice(b"WEBP");
        webp.extend_from_slice(b"VP8 ");
        webp.extend_from_slice(&10_u32.to_le_bytes());
        // Keyframe tag, VP8 start code, then 16383x16383 dimensions.
        webp.extend_from_slice(&[0x00, 0x00, 0x00, 0x9D, 0x01, 0x2A, 0xFF, 0x3F, 0xFF, 0x3F]);
        assert_eq!(decode_webp(&webp), Err(CodecError::OversizedImage));
    }
}
