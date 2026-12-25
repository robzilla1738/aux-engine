#![forbid(unsafe_code)]

//! Image decoders (PNG/APNG, JPEG, GIF, WebP, BMP, ICO, AVIF, JPEG XL),
//! multi-frame animation compositing, gain maps, display-size downscaling,
//! and bounded zlib/Brotli decompressors.
//!
//! Spec: PNG Specification (Second & Third Edition / APNG); RFC 1950; RFC 1951;
//! ITU-T T.81; `GIF89a`; WebP Container Specification; Microsoft BMP and ICO;
//! AV1 Image File Format (AVIF) v1.1.0; ISO/IEC 18181 (JPEG XL);
//! ISO/TS 21496-1 (gain maps).
//! Tier 0: `#![forbid(unsafe_code)]`. All format crates are pure Rust with zero
//! C/nasm build scripts.

mod animation;
mod apng;
mod avif;
mod bmp;
mod brotli;
mod error;
mod gainmap;
mod gif_image;
mod icc;
mod ico;
mod image;
mod inflate;
mod jpeg;
mod jxl;
mod png;
mod scale;
mod webp;

pub use animation::{
    AnimatedImage, AnimationFrame, LoopCount, MAX_ANIMATION_BYTES, MAX_ANIMATION_FRAMES,
    decode_animation,
};
pub use brotli::decompress_brotli;
pub use error::CodecError;
pub use gainmap::{DecodedGainMap, GainMapMetadata, apply_gain_map, extract_gain_map};
pub use icc::{IccMatrixProfile, MAX_PROFILE_BYTES, extract_icc_profile, parse_icc_profile};
pub use image::{applied_orientation, decode_image, is_image_signature, stored_arrangement};
pub use inflate::{inflate_gzip, inflate_http_deflate, inflate_raw, inflate_zlib};
pub use png::{Image, MAX_CHUNK_BYTES, MAX_IMAGE_BYTES, decode_png};
pub use scale::{downscale_image, fit_within};

/// Raster image MIME types that [`decode_image`] actively decodes.
pub const SUPPORTED_IMAGE_MIMES: &[&str] = &[
    "image/avif",
    "image/bmp",
    "image/gif",
    "image/jpeg",
    "image/jpg",
    "image/jxl",
    "image/png",
    "image/apng",
    "image/webp",
    "image/x-icon",
    "image/vnd.microsoft.icon",
];

/// Default HTTP `Accept` header for document-like retrievals, advertising only
/// image formats that `ae-codec` actively decodes.
///
/// Spec: RFC 9110 §12.5.1 (`Accept`).
pub const DOCUMENT_ACCEPT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,image/jxl,image/avif,image/webp,image/apng,*/*;q=0.8";

/// Whether `raw_mime` (ignoring optional MIME parameters) names a raster image
/// format decoded by this crate.
#[must_use]
pub fn is_supported_image_mime(raw_mime: &str) -> bool {
    let essence = raw_mime.split(';').next().unwrap_or("").trim();
    SUPPORTED_IMAGE_MIMES
        .iter()
        .any(|supported| essence.eq_ignore_ascii_case(supported))
}

/// Decodes one image and downscales it to fit within `max_width x max_height`,
/// returning `(natural_size, decoded_image)` without upscaling.
///
/// # Errors
/// Propagates errors from [`decode_image`] and [`downscale_image`].
pub fn decode_image_for_size(
    bytes: &[u8],
    max_width: u32,
    max_height: u32,
) -> Result<((u32, u32), Image), CodecError> {
    let decoded = decode_image(bytes)?;
    let natural = (decoded.width(), decoded.height());
    let scaled = downscale_image(&decoded, max_width, max_height)?;
    Ok((natural, scaled))
}
