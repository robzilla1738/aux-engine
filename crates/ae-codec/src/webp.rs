//! WebP still images to straight RGBA8 through the pure-Rust `image-webp` crate.
//!
//! Covers lossy VP8 and lossless VP8L bitstreams, simple and extended still
//! images with or without alpha, and returns the first frame of an animation.
//! `ICCP` and `EXIF` RIFF chunks are parsed for profile extraction and Exif
//! orientation 1-8; color profiles are not applied to pixels here.
//!
//! Spec: WebP Container Specification (RIFF chunk layout, VP8X flags, ICCP
//! profile, EXIF metadata, ANIM and ANMF frames); RFC 6386 (VP8); WebP
//! Lossless Bitstream Specification.

use std::io::Cursor;

use image_webp::{DecodingError, LoopCount as WebpLoopCount, WebPDecoder};

use crate::animation::{AnimatedImage, AnimationFrame, LoopCount, check_animation_budget};

use crate::error::CodecError;
use crate::icc::MAX_PROFILE_BYTES;
use crate::png::{Image, MAX_IMAGE_BYTES};

const RIFF: &[u8; 4] = b"RIFF";
const WEBP: &[u8; 4] = b"WEBP";
const EXIF_PREFIX: &[u8] = b"Exif\0\0";

type WebpChunk<'a> = ([u8; 4], &'a [u8]);

fn riff_chunks(input: &[u8]) -> Result<Vec<WebpChunk<'_>>, CodecError> {
    if input.len() < 12 {
        return Err(CodecError::Truncated);
    }
    let header = input.get(..12).ok_or(CodecError::Truncated)?;
    if &header[..4] != RIFF || &header[8..12] != WEBP {
        return Err(CodecError::UnknownFormat);
    }
    let size = u32::from_le_bytes(header[4..8].try_into().map_err(|_| CodecError::Truncated)?);
    let declared_end = usize::try_from(size)
        .map_err(|_| CodecError::Truncated)?
        .checked_add(8)
        .ok_or(CodecError::Truncated)?;
    if declared_end > input.len() {
        return Err(CodecError::Truncated);
    }
    let mut chunks = Vec::new();
    let mut pos = 12_usize;
    while pos < declared_end {
        let chunk_end = pos.checked_add(8).ok_or(CodecError::Truncated)?;
        if chunk_end > declared_end {
            return Err(CodecError::Truncated);
        }
        let tag: [u8; 4] = input
            .get(pos..pos + 4)
            .ok_or(CodecError::Truncated)?
            .try_into()
            .map_err(|_| CodecError::Truncated)?;
        let size = u32::from_le_bytes(
            input
                .get(pos + 4..chunk_end)
                .ok_or(CodecError::Truncated)?
                .try_into()
                .map_err(|_| CodecError::Truncated)?,
        );
        let size = usize::try_from(size).map_err(|_| CodecError::Truncated)?;
        let data_start = chunk_end;
        let data_end = data_start.checked_add(size).ok_or(CodecError::Truncated)?;
        if data_end > declared_end {
            return Err(CodecError::Truncated);
        }
        let data = input
            .get(data_start..data_end)
            .ok_or(CodecError::Truncated)?;
        chunks.push((tag, data));
        pos = data_end;
        if size % 2 == 1 {
            pos = pos.checked_add(1).ok_or(CodecError::Truncated)?;
        }
    }
    if pos > declared_end {
        return Err(CodecError::Truncated);
    }
    Ok(chunks)
}

/// Extracts the `ICCP` chunk payload, if present.
///
/// # Errors
/// Returns [`CodecError::UnknownFormat`] when the input has no RIFF WEBP
/// header, [`CodecError::Truncated`] for a malformed chunk table, and
/// [`CodecError::OversizedChunk`] when the profile is over [`MAX_PROFILE_BYTES`].
pub(crate) fn extract_icc_profile(input: &[u8]) -> Result<Option<Vec<u8>>, CodecError> {
    if !input.starts_with(RIFF) {
        return Err(CodecError::UnknownFormat);
    }
    let chunks = riff_chunks(input)?;
    for (tag, data) in chunks {
        if &tag == b"ICCP" {
            if data.len() > MAX_PROFILE_BYTES {
                return Err(CodecError::OversizedChunk);
            }
            return Ok(Some(data.to_vec()));
        }
    }
    Ok(None)
}

fn exif_orientation(chunks: &[([u8; 4], &[u8])]) -> Option<u8> {
    let (_, data) = chunks.iter().find(|(tag, _)| tag == b"EXIF")?;
    let tiff = data.strip_prefix(EXIF_PREFIX).unwrap_or(data);
    crate::jpeg::orientation_from_tiff(tiff)
}

/// The Exif orientation decoding `input` applies.
pub(crate) fn applied_orientation(input: &[u8]) -> Option<u8> {
    exif_orientation(&riff_chunks(input).ok()?)
}

/// Decodes a static WebP or the first frame of an animated WebP into RGBA8.
pub(crate) fn decode_webp(input: &[u8]) -> Result<Image, CodecError> {
    let chunks = riff_chunks(input)?;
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
    let rgba = if has_alpha {
        buffer
    } else {
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(rgba_len)
            .map_err(|_| CodecError::OversizedImage)?;
        for rgb in buffer.as_chunks::<3>().0 {
            rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
        rgba
    };
    let orientation = exif_orientation(&chunks).unwrap_or(1);
    if orientation > 1 {
        crate::jpeg::orient(width, height, rgba, orientation)
    } else {
        Image::from_rgba(width, height, rgba)
    }
}

/// Decodes all frames of an animated WebP (or wraps a still WebP as one frame).
pub(crate) fn decode_webp_animation(input: &[u8]) -> Result<AnimatedImage, CodecError> {
    let chunks = riff_chunks(input)?;
    let mut decoder = WebPDecoder::new(Cursor::new(input)).map_err(|error| map_error(&error))?;
    if !decoder.is_animated() {
        return Ok(AnimatedImage::still(decode_webp(input)?));
    }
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
    let orientation = exif_orientation(&chunks).unwrap_or(1);
    let loop_count = match decoder.loop_count() {
        WebpLoopCount::Forever => LoopCount::Infinite,
        WebpLoopCount::Times(count) => LoopCount::Finite(u32::from(count.get())),
    };
    let num_frames = usize::try_from(decoder.num_frames()).unwrap_or(usize::MAX);
    let mut frames = Vec::with_capacity(num_frames.min(64));
    let mut accumulated_bytes = 0_usize;
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(buffer_size)
        .map_err(|_| CodecError::OversizedImage)?;
    buffer.resize(buffer_size, 0);
    loop {
        let duration_ms = match decoder.read_frame(&mut buffer) {
            Ok(ms) => ms,
            Err(DecodingError::NoMoreFrames) => break,
            Err(error) => return Err(map_error(&error)),
        };
        accumulated_bytes = check_animation_budget(accumulated_bytes, frames.len(), rgba_len)?;
        let rgba = if has_alpha {
            buffer.clone()
        } else {
            let mut rgba = Vec::new();
            rgba.try_reserve_exact(rgba_len)
                .map_err(|_| CodecError::OversizedImage)?;
            for rgb in buffer.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            rgba
        };
        let image = if orientation > 1 {
            crate::jpeg::orient(width, height, rgba, orientation)?
        } else {
            Image::from_rgba(width, height, rgba)?
        };
        frames.push(AnimationFrame { image, duration_ms });
    }
    if frames.is_empty() {
        return Err(CodecError::Malformed("webp animation"));
    }
    let out_w = frames[0].image.width();
    let out_h = frames[0].image.height();
    Ok(AnimatedImage {
        width: out_w,
        height: out_h,
        loop_count,
        frames,
    })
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

    #[test]
    fn parses_iccp_chunk_and_bounds() -> Result<(), CodecError> {
        let mut file = b"RIFF".to_vec();
        file.extend_from_slice(&0_u32.to_le_bytes());
        file.extend_from_slice(b"WEBP");
        file.extend_from_slice(b"ICCP");
        file.extend_from_slice(&4_u32.to_le_bytes());
        file.extend_from_slice(b"prof");
        // Update RIFF size to file length minus 8.
        let size = u32::try_from(file.len() - 8).map_err(|_| CodecError::Invalid("test"))?;
        file[4..8].copy_from_slice(&size.to_le_bytes());
        assert_eq!(extract_icc_profile(&file)?, Some(b"prof".to_vec()));
        assert_eq!(
            extract_icc_profile(b"<html>"),
            Err(CodecError::UnknownFormat)
        );
        Ok(())
    }
}
