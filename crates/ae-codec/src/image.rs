//! Container sniffing and dispatch for image documents.
//!
//! Spec: PNG (Second Edition) §5.2 (signature); ITU-T T.81 Annex B (JPEG
//! marker stream); `GIF89a` §17 (header); WebP Container Specification §2
//! (RIFF layout).

use crate::error::CodecError;
use crate::gif_image::decode_gif;
use crate::jpeg::{JPEG_PREFIX, decode_jpeg};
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
    None
}

/// Decodes one image of any supported container into straight RGBA8.
///
/// Dispatches on the container magic. PNG keeps the clean-room decoder; JPEG
/// accepts baseline and progressive 8-bit grayscale, YCbCr, and RGB frames and
/// applies Exif orientation 1-8; GIF returns the first frame drawn on its
/// logical screen; WebP accepts lossy, lossless, and extended still images and
/// the first frame of animations.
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
        None => Err(CodecError::UnknownFormat),
    }
}
