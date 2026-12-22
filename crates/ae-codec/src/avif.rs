//! AVIF/AVIS still, sequence, and gain-map decoding through pure-Rust `heifer`.
//!
//! Spec: AV1 Image File Format (AVIF) v1.1.0; ISO/IEC 23008-12 (HEIF);
//! ISO/TS 21496-1 (gain maps).

use crate::animation::{AnimatedImage, AnimationFrame, LoopCount, check_animation_budget};
use crate::error::CodecError;
use crate::gainmap::{DecodedGainMap, GainMapMetadata};
use crate::png::{Image, MAX_IMAGE_BYTES};

/// Whether `bytes` begins with an ISO BMFF `ftyp` box declaring an AVIF/AVIS brand.
pub(crate) fn is_avif(bytes: &[u8]) -> bool {
    if bytes.len() < 16 {
        return false;
    }
    if bytes.get(4..8) != Some(b"ftyp".as_slice()) {
        return false;
    }
    let box_size =
        usize::try_from(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])).unwrap_or(0);
    let end = if box_size == 0 {
        bytes.len()
    } else if box_size < 16 {
        return false;
    } else {
        box_size.min(bytes.len())
    };
    let is_avif_brand = |brand: &[u8]| matches!(brand, b"avif" | b"avis");
    if bytes.get(8..12).is_some_and(is_avif_brand) {
        return true;
    }
    // Check compatible brands (bytes 16..end in 4-byte steps) when major is `mif1`/`msf1`.
    let major = bytes.get(8..12).unwrap_or_default();
    if matches!(major, b"mif1" | b"msf1" | b"miaf") {
        let mut pos = 16_usize;
        while pos.saturating_add(4) <= end {
            if bytes.get(pos..pos + 4).is_some_and(is_avif_brand) {
                return true;
            }
            pos += 4;
        }
    }
    false
}

fn avif_options() -> heifer::Options {
    let mut opts = heifer::Options::default();
    // Keep decoding single-threaded inside ae-codec so caller pools control concurrency.
    opts.max_threads = 1;
    opts.max_pixels = (MAX_IMAGE_BYTES / 4) as u64;
    opts
}

/// Decodes the primary still image of an AVIF container into sRGB straight RGBA8.
pub(crate) fn decode_avif(bytes: &[u8]) -> Result<Image, CodecError> {
    let img = heifer::decode_srgb_rgba8(bytes, &avif_options()).map_err(|err| map_error(&err))?;
    Image::checked_rgba_len(img.width, img.height)?;
    Image::from_rgba(img.width, img.height, img.data)
}

/// Decodes an AVIS image sequence (or wraps a still AVIF as a single frame).
pub(crate) fn decode_avif_animation(bytes: &[u8]) -> Result<AnimatedImage, CodecError> {
    let info = heifer::read_info(bytes).map_err(|err| map_error(&err))?;
    if !info.has_sequence {
        return Ok(AnimatedImage::still(decode_avif(bytes)?));
    }
    let Some(seq_info) = heifer::read_sequence(bytes).map_err(|err| map_error(&err))? else {
        return Ok(AnimatedImage::still(decode_avif(bytes)?));
    };
    let iter = heifer::decode_sequence_with_options(bytes, &avif_options())
        .map_err(|err| map_error(&err))?;
    let mut frames = Vec::with_capacity(seq_info.frames.len().min(64));
    let mut accumulated = 0_usize;
    for (idx, frame_res) in iter.enumerate() {
        let frame = frame_res.map_err(|err| map_error(&err))?;
        let rgba_len = Image::checked_rgba_len(frame.width, frame.height)?;
        accumulated = check_animation_budget(accumulated, frames.len(), rgba_len)?;
        let rgba = frame.to_rgba8();
        let image = Image::from_rgba(frame.width, frame.height, rgba)?;
        let duration_ms = seq_info
            .frames
            .get(idx)
            .map_or(0, |meta| duration_ms_from_secs(meta.duration));
        frames.push(AnimationFrame { image, duration_ms });
    }
    if frames.is_empty() {
        return Err(CodecError::Malformed("avif sequence"));
    }
    let loop_count = if seq_info.repeats_forever {
        LoopCount::Infinite
    } else {
        LoopCount::Finite(1)
    };
    let width = frames[0].image.width();
    let height = frames[0].image.height();
    Ok(AnimatedImage {
        width,
        height,
        loop_count,
        frames,
    })
}

/// Extracts an HDR gain map from an AVIF container when present.
pub(crate) fn extract_avif_gain_map(bytes: &[u8]) -> Result<Option<DecodedGainMap>, CodecError> {
    let Some(gm) = heifer::read_gain_map_with_options(bytes, &avif_options())
        .map_err(|err| map_error(&err))?
    else {
        return Ok(None);
    };
    let rgba_len = Image::checked_rgba_len(gm.width, gm.height)?;
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(rgba_len)
        .map_err(|_| CodecError::OversizedImage)?;
    for &gain in &gm.data {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let byte = (gain.clamp(0.0, 1.0) * 255.0).round() as u8;
        rgba.extend_from_slice(&[byte, byte, byte, 255]);
    }
    let map = Image::from_rgba(gm.width, gm.height, rgba)?;
    let max_log2 = gm.headroom.max(1.0).log2();
    let metadata = GainMapMetadata {
        gain_map_min: [0.0; 3],
        gain_map_max: [max_log2; 3],
        gamma: [1.0; 3],
        offset_sdr: [0.0; 3],
        offset_hdr: [0.0; 3],
        hdr_capacity_min: 0.0,
        hdr_capacity_max: max_log2.max(1e-6),
        base_rendition_is_hdr: false,
    };
    Ok(Some(DecodedGainMap { metadata, map }))
}

fn duration_ms_from_secs(seconds: f64) -> u32 {
    if !seconds.is_finite() || seconds <= 0.0 {
        return 0;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ms = (seconds * 1000.0).round().clamp(0.0, f64::from(u32::MAX)) as u32;
    ms
}

fn map_error(error: &heifer::Error) -> CodecError {
    match error {
        heifer::Error::Unsupported(_) => CodecError::Unsupported("AVIF coding feature"),
        heifer::Error::Container(_) => CodecError::Malformed("avif container"),
        _ => {
            let text = error.to_string();
            if text.contains("limit") || text.contains("too large") || text.contains("memory") {
                CodecError::OversizedImage
            } else if text.contains("truncated") || text.contains("unexpected EOF") {
                CodecError::Truncated
            } else {
                CodecError::Malformed("avif")
            }
        }
    }
}
