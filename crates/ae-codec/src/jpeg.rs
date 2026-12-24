//! JPEG to straight RGBA8 through the pure-Rust `jpeg-decoder` crate.
//!
//! Covers baseline and progressive Huffman-coded 8-bit frames with one
//! (grayscale), three (YCbCr or RGB), or four (CMYK converted to RGB) components.
//! Exif orientation 1-8 is applied so displayed pixels match the camera
//! orientation; JPEG stores pixels unrotated with the tag in APP1.
//!
//! Spec: ITU-T T.81 (JPEG); Exif 2.32 §4.6.4 (orientation tag `0x0112`);
//! ICC.1:2022 Annex B.4 (APP2 `ICC_PROFILE` chunking).

use jpeg_decoder::{Decoder, Error as JpegError, PixelFormat};

use crate::error::CodecError;
use crate::icc::MAX_PROFILE_BYTES;
use crate::png::{Image, MAX_IMAGE_BYTES};

/// Start-of-image marker followed by the first marker prefix of a JPEG stream.
pub(crate) const JPEG_PREFIX: [u8; 3] = [0xFF, 0xD8, 0xFF];

const ICC_HEADER: &[u8] = b"ICC_PROFILE\0";

/// Decodes one JPEG file into straight RGBA8.
pub(crate) fn decode_jpeg(input: &[u8]) -> Result<Image, CodecError> {
    if !input.starts_with(&JPEG_PREFIX) {
        return Err(CodecError::UnknownFormat);
    }
    let mut decoder = Decoder::new(input);
    decoder.set_max_decoding_buffer_size(MAX_IMAGE_BYTES);
    decoder.read_info().map_err(|error| map_error(&error))?;
    let info = decoder.info().ok_or(CodecError::Malformed("jpeg header"))?;
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    let rgba_len = Image::checked_rgba_len(width, height)?;
    let channels = match info.pixel_format {
        PixelFormat::L8 => 1,
        PixelFormat::RGB24 => 3,
        PixelFormat::L16 => return Err(CodecError::Unsupported("16-bit JPEG")),
        PixelFormat::CMYK32 => 4,
    };
    let samples = decoder.decode().map_err(|error| map_error(&error))?;
    let pixels = rgba_len / 4;
    if samples.len() != pixels * channels {
        return Err(CodecError::Malformed("jpeg pixel data"));
    }
    let exif = decoder.exif_data().map(<[u8]>::to_vec);
    let rgba = to_rgba(&samples, channels, rgba_len)?;
    let orientation = exif.as_deref().and_then(orientation_from_tiff).unwrap_or(1);
    orient(width, height, rgba, orientation)
}

fn map_error(error: &JpegError) -> CodecError {
    match error {
        JpegError::Format(_) => CodecError::Malformed("jpeg"),
        JpegError::Unsupported(_) => CodecError::Unsupported("JPEG coding feature"),
        JpegError::Io(_) => CodecError::Truncated,
        JpegError::Internal(_) => CodecError::Malformed("jpeg decoder"),
    }
}

/// Expands 8-bit gray, RGB, or CMYK samples to straight RGBA.
///
/// CMYK conversion follows ICC.1:2022 Annex A / Adobe WYSIWYG: the decoder
/// yields ink amounts in `0..=255`, and `RGB = 255 - min(255, C + K)` via the
/// multiplicative `(1 - C) * (1 - K)` form used by `jpeg-decoder` examples.
fn to_rgba(samples: &[u8], channels: usize, rgba_len: usize) -> Result<Vec<u8>, CodecError> {
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(rgba_len)
        .map_err(|_| CodecError::OversizedImage)?;
    match channels {
        1 => {
            for &gray in samples {
                rgba.extend_from_slice(&[gray, gray, gray, 255]);
            }
        }
        3 => {
            for rgb in samples.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
        4 => {
            for cmyk in samples.as_chunks::<4>().0 {
                let c = u32::from(cmyk[0]);
                let m = u32::from(cmyk[1]);
                let y = u32::from(cmyk[2]);
                let k = u32::from(cmyk[3]);
                let red = ((255 - c) * (255 - k) + 127) / 255;
                let green = ((255 - m) * (255 - k) + 127) / 255;
                let blue = ((255 - y) * (255 - k) + 127) / 255;
                let red = u8::try_from(red).map_err(|_| CodecError::Malformed("jpeg cmyk"))?;
                let green = u8::try_from(green).map_err(|_| CodecError::Malformed("jpeg cmyk"))?;
                let blue = u8::try_from(blue).map_err(|_| CodecError::Malformed("jpeg cmyk"))?;
                rgba.extend_from_slice(&[red, green, blue, 255]);
            }
        }
        _ => return Err(CodecError::Unsupported("JPEG pixel format")),
    }
    if rgba.len() != rgba_len {
        return Err(CodecError::Malformed("jpeg pixel data"));
    }
    Ok(rgba)
}

/// The Exif orientation of a JPEG stream, from its headers alone.
pub(crate) fn exif_orientation(input: &[u8]) -> Option<u8> {
    let mut decoder = Decoder::new(input);
    decoder.read_info().ok()?;
    orientation_from_tiff(decoder.exif_data()?)
}

/// Reads Exif orientation (`0x0112`) from a big- or little-endian TIFF header.
///
/// Returns `None` when the tag is absent, has another type, or holds a value
/// outside 1-8, in which case the image is left unrotated.
pub(crate) fn orientation_from_tiff(tiff: &[u8]) -> Option<u8> {
    let little_endian = match tiff.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let read_u16 = |offset: usize| -> Option<u16> {
        let bytes: [u8; 2] = tiff.get(offset..offset.checked_add(2)?)?.try_into().ok()?;
        Some(if little_endian {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    };
    let read_u32 = |offset: usize| -> Option<u32> {
        let bytes: [u8; 4] = tiff.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
        Some(if little_endian {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    };
    if read_u16(2)? != 42 {
        return None;
    }
    let directory = usize::try_from(read_u32(4)?).ok()?;
    let entries = read_u16(directory)?;
    for index in 0..entries {
        let entry = directory.checked_add(2 + usize::from(index) * 12)?;
        if read_u16(entry)? == 0x0112 {
            if read_u16(entry.checked_add(2)?)? != 3 || read_u32(entry.checked_add(4)?)? != 1 {
                return None;
            }
            let value = read_u16(entry.checked_add(8)?)?;
            return u8::try_from(value).ok().filter(|tag| (1..=8).contains(tag));
        }
    }
    None
}

/// Rearranges decoded pixels according to Exif orientation 1-8.
pub(crate) fn orient(
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    orientation: u8,
) -> Result<Image, CodecError> {
    if orientation <= 1 {
        return Image::from_rgba(width, height, rgba);
    }
    let (output_width, output_height) = if orientation >= 5 {
        (height, width)
    } else {
        (width, height)
    };
    let mut oriented = Vec::new();
    oriented
        .try_reserve_exact(rgba.len())
        .map_err(|_| CodecError::OversizedImage)?;
    oriented.resize(rgba.len(), 0);
    for y in 0..height {
        for x in 0..width {
            let (to_x, to_y) = match orientation {
                2 => (width - 1 - x, y),
                3 => (width - 1 - x, height - 1 - y),
                4 => (x, height - 1 - y),
                5 => (y, x),
                6 => (height - 1 - y, x),
                7 => (height - 1 - y, width - 1 - x),
                8 => (y, width - 1 - x),
                _ => return Err(CodecError::Unsupported("EXIF orientation")),
            };
            let from = usize::try_from((y * width + x) * 4)
                .map_err(|_| CodecError::Malformed("orientation"))?;
            let to = usize::try_from((to_y * output_width + to_x) * 4)
                .map_err(|_| CodecError::Malformed("orientation"))?;
            let pixel = rgba
                .get(from..from + 4)
                .ok_or(CodecError::Malformed("orientation"))?;
            let slot = oriented
                .get_mut(to..to + 4)
                .ok_or(CodecError::Malformed("orientation"))?;
            slot.copy_from_slice(pixel);
        }
    }
    Image::from_rgba(output_width, output_height, oriented)
}

/// Reassembles the APP2 `ICC_PROFILE` chunks that precede the first scan.
///
/// Chunks are ordered by their sequence byte, so an out-of-order file still
/// produces the original profile. Segments after the first start-of-scan
/// marker are ignored; encoders place ICC segments in the header.
pub(crate) fn extract_icc_profile(input: &[u8]) -> Result<Option<Vec<u8>>, CodecError> {
    if !input.starts_with(&JPEG_PREFIX) {
        return Err(CodecError::UnknownFormat);
    }
    let mut position = 2_usize;
    let mut declared = 0_usize;
    let mut chunks: Vec<Option<&[u8]>> = Vec::new();
    loop {
        if position >= input.len() {
            return Err(CodecError::Truncated);
        }
        if input.get(position) != Some(&0xFF) {
            return Err(CodecError::Malformed("jpeg marker"));
        }
        while input.get(position) == Some(&0xFF) {
            position += 1;
        }
        let marker = *input.get(position).ok_or(CodecError::Truncated)?;
        position += 1;
        match marker {
            0x01 | 0xD0..=0xD7 | 0xD8 => {}
            0xD9 | 0xDA => break,
            0x00 => return Err(CodecError::Malformed("jpeg marker")),
            _ => {
                let length = read_be_u16(input, position)?;
                if length < 2 {
                    return Err(CodecError::Malformed("jpeg segment"));
                }
                let start = position.checked_add(2).ok_or(CodecError::Truncated)?;
                let end = position
                    .checked_add(usize::from(length))
                    .ok_or(CodecError::Truncated)?;
                let payload = input.get(start..end).ok_or(CodecError::Truncated)?;
                if marker == 0xE2 {
                    collect_icc(payload, &mut declared, &mut chunks)?;
                }
                position = end;
            }
        }
    }
    if declared == 0 {
        return Ok(None);
    }
    if chunks.iter().any(Option::is_none) {
        return Err(CodecError::Malformed("ICC_PROFILE"));
    }
    let total = chunks
        .iter()
        .flatten()
        .try_fold(0_usize, |total, chunk| total.checked_add(chunk.len()))
        .ok_or(CodecError::OversizedChunk)?;
    if total > MAX_PROFILE_BYTES {
        return Err(CodecError::OversizedChunk);
    }
    let mut profile = Vec::new();
    profile
        .try_reserve_exact(total)
        .map_err(|_| CodecError::OversizedChunk)?;
    for chunk in chunks.iter().flatten() {
        profile.extend_from_slice(chunk);
    }
    Ok(Some(profile))
}

/// Records one APP2 payload if it carries an `ICC_PROFILE` chunk.
fn collect_icc<'a>(
    payload: &'a [u8],
    declared: &mut usize,
    chunks: &mut Vec<Option<&'a [u8]>>,
) -> Result<(), CodecError> {
    let Some(rest) = payload.strip_prefix(ICC_HEADER) else {
        return Ok(());
    };
    let (sequence, rest) = rest
        .split_first()
        .ok_or(CodecError::Malformed("ICC_PROFILE"))?;
    let (count, data) = rest
        .split_first()
        .ok_or(CodecError::Malformed("ICC_PROFILE"))?;
    let sequence = usize::from(*sequence);
    let count = usize::from(*count);
    if sequence == 0 || count == 0 || sequence > count {
        return Err(CodecError::Malformed("ICC_PROFILE"));
    }
    if *declared == 0 {
        *declared = count;
        chunks.resize(count, None);
    } else if *declared != count {
        return Err(CodecError::Malformed("ICC_PROFILE"));
    }
    let slot = chunks
        .get_mut(sequence - 1)
        .ok_or(CodecError::Malformed("ICC_PROFILE"))?;
    if slot.is_some() {
        return Err(CodecError::Malformed("ICC_PROFILE"));
    }
    *slot = Some(data);
    Ok(())
}

fn read_be_u16(input: &[u8], position: usize) -> Result<u16, CodecError> {
    let end = position.checked_add(2).ok_or(CodecError::Truncated)?;
    let bytes: [u8; 2] = input
        .get(position..end)
        .ok_or(CodecError::Truncated)?
        .try_into()
        .map_err(|_| CodecError::Truncated)?;
    Ok(u16::from_be_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(red: u8, green: u8, blue: u8) -> [u8; 4] {
        [red, green, blue, 255]
    }

    #[test]
    fn orientation_transforms_rotate_and_mirror_the_source() -> Result<(), CodecError> {
        let a = pixel(1, 2, 3);
        let b = pixel(4, 5, 6);
        let c = pixel(7, 8, 9);
        let d = pixel(10, 11, 12);
        let source = [a, b, c, d].concat();
        let expected: [([[u8; 4]; 4], u32, u32); 8] = [
            ([a, b, c, d], 2, 2),
            ([b, a, d, c], 2, 2),
            ([d, c, b, a], 2, 2),
            ([c, d, a, b], 2, 2),
            ([a, c, b, d], 2, 2),
            ([c, a, d, b], 2, 2),
            ([d, b, c, a], 2, 2),
            ([b, d, a, c], 2, 2),
        ];
        for (index, (pixels, width, height)) in expected.iter().enumerate() {
            let orientation = u8::try_from(index + 1).map_err(|_| CodecError::Invalid("test"))?;
            let image = orient(2, 2, source.clone(), orientation)?;
            assert_eq!((image.width(), image.height()), (*width, *height));
            let flattened: Vec<u8> = pixels.iter().flatten().copied().collect();
            assert_eq!(image.rgba(), flattened);
        }
        Ok(())
    }

    #[test]
    fn the_stored_arrangement_reverses_every_orientation() -> Result<(), CodecError> {
        let source: Vec<u8> = (0..24).collect();
        for orientation in 1..=8 {
            let shown = orient(2, 3, source.clone(), orientation)?;
            let stored = crate::stored_arrangement(
                shown.width(),
                shown.height(),
                shown.rgba().to_vec(),
                orientation,
            )?;
            assert_eq!((stored.width(), stored.height()), (2, 3), "{orientation}");
            assert_eq!(stored.rgba(), source.as_slice(), "{orientation}");
        }
        Ok(())
    }

    #[test]
    fn orientation_tag_is_read_in_both_byte_orders() {
        let big = [
            b'M', b'M', 0, 42, 0, 0, 0, 8, 0, 1, 0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0,
        ];
        let mut little = [
            b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0,
        ];
        assert_eq!(orientation_from_tiff(&big), Some(6));
        assert_eq!(orientation_from_tiff(&little), Some(6));
        little[8] = 0;
        assert_eq!(orientation_from_tiff(&little), None);
        assert_eq!(orientation_from_tiff(b"nope"), None);
    }

    #[test]
    fn icc_app2_chunks_are_reassembled_by_sequence() -> Result<(), CodecError> {
        let mut jpeg = vec![0xFF, 0xD8];
        jpeg.extend(app2(b"ICC_PROFILE\0\x02\x02second"));
        jpeg.extend(app2(b"ICC_PROFILE\0\x01\x02first"));
        jpeg.extend([0xFF, 0xDA, 0x00, 0x02]);
        assert_eq!(extract_icc_profile(&jpeg)?, Some(b"firstsecond".to_vec()));
        Ok(())
    }

    #[test]
    fn icc_rejects_duplicate_and_missing_chunks() {
        let mut duplicate = vec![0xFF, 0xD8];
        duplicate.extend(app2(b"ICC_PROFILE\0\x01\x02same"));
        duplicate.extend(app2(b"ICC_PROFILE\0\x01\x02same"));
        duplicate.extend([0xFF, 0xD9]);
        assert_eq!(
            extract_icc_profile(&duplicate),
            Err(CodecError::Malformed("ICC_PROFILE"))
        );

        let mut missing = vec![0xFF, 0xD8];
        missing.extend(app2(b"ICC_PROFILE\0\x02\x02only"));
        missing.extend([0xFF, 0xD9]);
        assert_eq!(
            extract_icc_profile(&missing),
            Err(CodecError::Malformed("ICC_PROFILE"))
        );
    }

    fn app2(payload: &[u8]) -> Vec<u8> {
        let length = u16::try_from(payload.len() + 2).unwrap_or(u16::MAX);
        let mut segment = vec![0xFF, 0xE2];
        segment.extend_from_slice(&length.to_be_bytes());
        segment.extend_from_slice(payload);
        segment
    }

    /// Builds SOI plus a baseline SOF header with `components` components.
    fn frame_header(components: u8, width: u16, height: u16) -> Vec<u8> {
        let length = 8 + 3 * u16::from(components);
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xC0];
        jpeg.extend_from_slice(&length.to_be_bytes());
        jpeg.push(8);
        jpeg.extend_from_slice(&height.to_be_bytes());
        jpeg.extend_from_slice(&width.to_be_bytes());
        jpeg.push(components);
        for identifier in 1..=components {
            jpeg.extend_from_slice(&[identifier, 0x11, 0x00]);
        }
        jpeg
    }

    #[test]
    fn rejects_oversized_frames_before_decoding() {
        let jpeg = frame_header(3, u16::MAX, u16::MAX);
        assert_eq!(decode_jpeg(&jpeg), Err(CodecError::OversizedImage));
    }

    #[test]
    fn converts_cmyk_samples_to_rgb() -> Result<(), CodecError> {
        let rgba = to_rgba(&[0, 255, 255, 0], 4, 4)?;
        assert_eq!(rgba, [255, 0, 0, 255]);
        let rgba = to_rgba(&[0, 0, 0, 255], 4, 4)?;
        assert_eq!(rgba, [0, 0, 0, 255]);
        assert!(decode_jpeg(&frame_header(4, 8, 8)).is_err());
        Ok(())
    }
}
