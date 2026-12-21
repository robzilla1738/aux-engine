//! Decodes committed real files for every supported container.
//!
//! Fixtures were generated on macOS and kept below 4 KiB: `sips` produced the
//! baseline JPEG and the transparent GIF, `cwebp` produced the lossy and
//! lossless WebP files, and Pillow produced the progressive, grayscale, and
//! Exif-oriented JPEGs that `sips` cannot emit. `tiny.png` was written by hand
//! with the Python standard library.

use ae_codec::{CodecError, Image, decode_image, extract_icc_profile};

const BASELINE_JPEG: &[u8] = include_bytes!("fixtures/baseline.jpg");
const PROGRESSIVE_JPEG: &[u8] = include_bytes!("fixtures/progressive.jpg");
const GRAY_JPEG: &[u8] = include_bytes!("fixtures/gray.jpg");
const ORIENTED_JPEG: &[u8] = include_bytes!("fixtures/oriented.jpg");
const TRANSPARENT_GIF: &[u8] = include_bytes!("fixtures/transparent.gif");
const LOSSLESS_WEBP: &[u8] = include_bytes!("fixtures/lossless.webp");
const LOSSY_WEBP: &[u8] = include_bytes!("fixtures/lossy.webp");
const TINY_PNG: &[u8] = include_bytes!("fixtures/tiny.png");
const CMYK_JPEG: &[u8] = include_bytes!("fixtures/cmyk.jpg");
const ORIENTED_WEBP: &[u8] = include_bytes!("fixtures/oriented.webp");
const TAGGED_WEBP: &[u8] = include_bytes!("fixtures/tagged.webp");
const SOLID_BMP: &[u8] = include_bytes!("fixtures/solid.bmp");
const SOLID_ICO: &[u8] = include_bytes!("fixtures/solid.ico");

/// Straight RGBA8 pixel at `(x, y)`.
fn pixel(image: &Image, x: u32, y: u32) -> Result<[u8; 4], CodecError> {
    let index = usize::try_from(y)
        .ok()
        .and_then(|row| row.checked_mul(usize::try_from(image.width()).ok()?))
        .and_then(|offset| offset.checked_add(usize::try_from(x).ok()?))
        .and_then(|offset| offset.checked_mul(4))
        .ok_or(CodecError::Invalid("pixel"))?;
    let bytes = image
        .rgba()
        .get(index..index + 4)
        .ok_or(CodecError::Invalid("pixel"))?;
    Ok([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn assert_close(actual: [u8; 4], expected: [u8; 4], tolerance: u8) {
    for channel in 0..4 {
        let difference = actual[channel].abs_diff(expected[channel]);
        assert!(
            difference <= tolerance,
            "channel {channel}: {actual:?} differs from {expected:?} by {difference} (limit ±{tolerance})"
        );
    }
}

#[test]
fn decodes_baseline_jpeg() -> Result<(), CodecError> {
    let image = decode_image(BASELINE_JPEG)?;
    assert_eq!((image.width(), image.height()), (8, 8));
    for (x, y) in [(0, 0), (3, 0), (4, 0), (7, 0), (0, 1), (4, 1), (7, 7)] {
        assert_close(pixel(&image, x, y)?, [200, 100, 50, 255], 3);
    }
    Ok(())
}

#[test]
fn decodes_progressive_jpeg() -> Result<(), CodecError> {
    let image = decode_image(PROGRESSIVE_JPEG)?;
    assert_eq!((image.width(), image.height()), (8, 8));
    for (x, y) in [(0, 0), (3, 0), (4, 0), (7, 0), (0, 1), (4, 1), (7, 7)] {
        assert_close(pixel(&image, x, y)?, [200, 100, 50, 255], 3);
    }
    Ok(())
}

#[test]
fn decodes_grayscale_jpeg() -> Result<(), CodecError> {
    let image = decode_image(GRAY_JPEG)?;
    assert_eq!((image.width(), image.height()), (8, 8));
    for (x, y) in [(0, 0), (7, 0), (0, 7), (7, 7)] {
        assert_close(pixel(&image, x, y)?, [128, 128, 128, 255], 3);
    }
    Ok(())
}

#[test]
fn applies_exif_orientation_six() -> Result<(), CodecError> {
    let image = decode_image(ORIENTED_JPEG)?;
    assert_eq!((image.width(), image.height()), (4, 8));
    for (x, y) in [(0, 0), (3, 0), (0, 7), (3, 7)] {
        assert_close(pixel(&image, x, y)?, [200, 100, 50, 255], 3);
    }
    Ok(())
}

#[test]
fn decodes_first_gif_frame_with_transparent_index() -> Result<(), CodecError> {
    let image = decode_image(TRANSPARENT_GIF)?;
    assert_eq!((image.width(), image.height()), (8, 8));
    assert_eq!(pixel(&image, 0, 0)?, [255, 0, 0, 255]);
    assert_eq!(pixel(&image, 3, 0)?, [255, 0, 0, 255]);
    assert_eq!(pixel(&image, 4, 0)?, [0, 0, 0, 0]);
    assert_eq!(pixel(&image, 7, 0)?, [0, 0, 0, 0]);
    assert_eq!(pixel(&image, 0, 1)?, [0, 128, 0, 255]);
    assert_eq!(pixel(&image, 4, 1)?, [0, 0, 255, 255]);
    assert_eq!(pixel(&image, 7, 7)?, [0, 0, 255, 255]);
    Ok(())
}

#[test]
fn decodes_lossless_and_lossy_webp() -> Result<(), CodecError> {
    let lossless = decode_image(LOSSLESS_WEBP)?;
    assert_eq!((lossless.width(), lossless.height()), (8, 8));
    assert_eq!(pixel(&lossless, 0, 0)?, [200, 100, 50, 255]);
    assert_eq!(pixel(&lossless, 7, 7)?, [200, 100, 50, 255]);

    let lossy = decode_image(LOSSY_WEBP)?;
    assert_eq!((lossy.width(), lossy.height()), (8, 8));
    for (x, y) in [(0, 0), (7, 0), (0, 7), (7, 7)] {
        assert_close(pixel(&lossy, x, y)?, [200, 100, 50, 255], 3);
    }
    Ok(())
}

#[test]
fn dispatches_png_through_the_same_entry_point() -> Result<(), CodecError> {
    let image = decode_image(TINY_PNG)?;
    assert_eq!((image.width(), image.height()), (1, 1));
    assert_eq!(pixel(&image, 0, 0)?, [0x11, 0x22, 0x33, 0xFF]);
    Ok(())
}

#[test]
fn decodes_cmyk_jpeg_to_rgb() -> Result<(), CodecError> {
    let image = decode_image(CMYK_JPEG)?;
    assert_eq!((image.width(), image.height()), (8, 8));
    assert_close(pixel(&image, 0, 0)?, [255, 0, 0, 255], 4);
    assert_close(pixel(&image, 7, 7)?, [255, 0, 0, 255], 4);
    Ok(())
}

#[test]
fn applies_exif_orientation_from_webp_and_reads_icc() -> Result<(), CodecError> {
    let image = decode_image(ORIENTED_WEBP)?;
    assert_eq!((image.width(), image.height()), (4, 8));
    assert_close(pixel(&image, 0, 0)?, [200, 100, 50, 255], 4);
    assert_close(pixel(&image, 3, 7)?, [200, 100, 50, 255], 4);

    let tagged = decode_image(TAGGED_WEBP)?;
    assert_eq!((tagged.width(), tagged.height()), (8, 4));
    assert_close(pixel(&tagged, 4, 2)?, [200, 100, 50, 255], 4);
    Ok(())
}

#[test]
fn decodes_bmp_and_ico_fixtures() -> Result<(), CodecError> {
    for fixture in [SOLID_BMP, SOLID_ICO] {
        let image = decode_image(fixture)?;
        assert_eq!((image.width(), image.height()), (8, 8));
        assert_close(pixel(&image, 0, 0)?, [200, 100, 50, 255], 4);
        assert_close(pixel(&image, 7, 7)?, [200, 100, 50, 255], 4);
    }
    Ok(())
}

#[test]
fn rejects_unknown_containers() {
    assert_eq!(decode_image(b""), Err(CodecError::UnknownFormat));
    assert_eq!(
        decode_image(b"<html>not an image</html>"),
        Err(CodecError::UnknownFormat)
    );
    assert_eq!(
        decode_image(b"RIFF\0\0\0\0WAVEfmt "),
        Err(CodecError::UnknownFormat)
    );
}

#[test]
fn untagged_fixtures_report_no_color_profile() -> Result<(), CodecError> {
    for fixture in [
        TINY_PNG,
        BASELINE_JPEG,
        PROGRESSIVE_JPEG,
        TRANSPARENT_GIF,
        LOSSLESS_WEBP,
        SOLID_BMP,
        SOLID_ICO,
    ] {
        assert_eq!(extract_icc_profile(fixture)?, None);
    }
    assert_eq!(
        extract_icc_profile(TAGGED_WEBP)?,
        Some(b"fake-icc-profile".to_vec())
    );
    assert_eq!(
        extract_icc_profile(b"<html>not an image</html>"),
        Err(CodecError::UnknownFormat)
    );
    Ok(())
}

#[test]
fn every_truncated_prefix_is_a_typed_error_or_a_short_frame() {
    for fixture in [
        BASELINE_JPEG,
        PROGRESSIVE_JPEG,
        GRAY_JPEG,
        ORIENTED_JPEG,
        TRANSPARENT_GIF,
        LOSSLESS_WEBP,
        LOSSY_WEBP,
        TINY_PNG,
        CMYK_JPEG,
        ORIENTED_WEBP,
        TAGGED_WEBP,
        SOLID_BMP,
        SOLID_ICO,
    ] {
        for end in 0..fixture.len() {
            let _ = decode_image(&fixture[..end]);
        }
    }
}
