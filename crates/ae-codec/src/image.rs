//! Container sniffing and dispatch for image documents.
//!
//! Spec: PNG (Second Edition) §5.2 (signature); ITU-T T.81 Annex B (JPEG
//! marker stream); `GIF89a` §17 (header); WebP Container Specification §2
//! (RIFF layout).

use crate::avif::{decode_avif, is_avif};
use crate::bmp::{BMP_PREFIX, decode_bmp};
use crate::error::CodecError;
use crate::gif_image::decode_gif;
use crate::ico::decode_ico;
use crate::jpeg::{JPEG_PREFIX, decode_jpeg};
use crate::jxl::{decode_jxl, is_jxl};
use crate::png::{Image, SIGNATURE as PNG_SIGNATURE, decode_png};
use crate::webp::decode_webp;

const GIF87A: [u8; 6] = *b"GIF87a";
const GIF89A: [u8; 6] = *b"GIF89a";
const RIFF: [u8; 4] = *b"RIFF";
const WEBP: [u8; 4] = *b"WEBP";

/// Image container identified from the leading bytes of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Container {
    Png,
    Jpeg,
    Gif,
    Webp,
    Bmp,
    Ico,
    Avif,
    Jxl,
}

/// Whether `bytes` start like an image [`decode_image`] reads.
#[must_use]
pub fn is_image_signature(bytes: &[u8]) -> bool {
    sniff(bytes).is_some()
}

/// Identifies a supported container without decoding it.
pub(crate) fn sniff(bytes: &[u8]) -> Option<Container> {
    if bytes.starts_with(&PNG_SIGNATURE) {
        return Some(Container::Png);
    }
    if bytes.starts_with(&JPEG_PREFIX) {
        return Some(Container::Jpeg);
    }
    if bytes.starts_with(&GIF87A) || bytes.starts_with(&GIF89A) {
        return Some(Container::Gif);
    }
    if bytes.starts_with(&RIFF) && bytes.get(8..12).is_some_and(|tag| tag.starts_with(&WEBP)) {
        return Some(Container::Webp);
    }
    if bytes.starts_with(&BMP_PREFIX) {
        return Some(Container::Bmp);
    }
    let ico_magic = bytes
        .get(..4)
        .is_some_and(|magic| magic == [0, 0, 1, 0] || magic == [0, 0, 2, 0]);
    if bytes.len() >= 6 && ico_magic && bytes.get(4..6) != Some([0, 0].as_slice()) {
        return Some(Container::Ico);
    }
    if is_avif(bytes) {
        return Some(Container::Avif);
    }
    if is_jxl(bytes) {
        return Some(Container::Jxl);
    }
    None
}

/// The Exif orientation [`decode_image`] applies to `bytes`; 1 when it applies
/// none.
#[must_use]
pub fn applied_orientation(bytes: &[u8]) -> u8 {
    match sniff(bytes) {
        Some(Container::Jpeg) => crate::jpeg::exif_orientation(bytes),
        Some(Container::Webp) => crate::webp::applied_orientation(bytes),
        _ => None,
    }
    .unwrap_or(1)
}

/// Returns pixels decoded with `orientation` applied to the arrangement the
/// file stores them in.
///
/// Spec: Exif 2.32 §4.6.4 — each orientation is its own inverse except the two
/// quarter turns, which undo each other.
///
/// # Errors
/// Returns [`CodecError`] when `rgba` does not hold `width` by `height` pixels
/// or `orientation` is above 8.
pub fn stored_arrangement(
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    orientation: u8,
) -> Result<Image, CodecError> {
    let inverse = match orientation {
        6 => 8,
        8 => 6,
        other => other,
    };
    crate::jpeg::orient(width, height, rgba, inverse)
}

/// Decodes one image of any supported container into straight RGBA8.
///
/// Dispatches on the container magic. PNG keeps the clean-room decoder
/// (8/16-bit and Adam7 interlaced); JPEG accepts baseline and progressive
/// 8-bit grayscale, YCbCr, RGB, and CMYK frames and applies Exif orientation
/// 1-8; GIF returns the first frame drawn on its logical screen; WebP accepts
/// lossy, lossless, and extended still images and the first frame of
/// animations, applying Exif orientation; BMP and ICO decode `BI_RGB` and
/// `BI_BITFIELDS` DIB payloads.
///
/// # Errors
/// Returns [`CodecError::UnknownFormat`] when no container signature matches,
/// [`CodecError::OversizedImage`] when the decoded RGBA frame would exceed
/// [`crate::MAX_IMAGE_BYTES`], and a format-specific [`CodecError`] otherwise.
pub fn decode_image(bytes: &[u8]) -> Result<Image, CodecError> {
    match sniff(bytes) {
        Some(Container::Png) => decode_png(bytes),
        Some(Container::Jpeg) => decode_jpeg(bytes),
        Some(Container::Gif) => decode_gif(bytes),
        Some(Container::Webp) => decode_webp(bytes),
        Some(Container::Bmp) => decode_bmp(bytes),
        Some(Container::Ico) => decode_ico(bytes),
        Some(Container::Avif) => decode_avif(bytes),
        Some(Container::Jxl) => decode_jxl(bytes),
        None => Err(CodecError::UnknownFormat),
    }
}
