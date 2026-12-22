//! Minimal ICC display-profile reader for color-managed images.
//!
//! Supports version 2 and 4 matrix-based RGB display profiles (`mntr` and
//! `spac` classes with an `RGB ` data color space): the red/green/blue colorant
//! tags (`rXYZ`/`gXYZ`/`bXYZ`), per-channel tone curves (`rTRC`/`gTRC`/`bTRC` as
//! `curv` tables or `para` parametric curves), the media white point (`wtpt`),
//! and chromatic adaptation of the profile connection space to D65. Anything
//! else (LUT profiles, CMYK, abstract/named/link classes) is a typed
//! [`CodecError::Unsupported`], never a silent sRGB assumption.
//!
//! Spec: ICC Specification ICC.1:2022 (profile format, tag tables, `curv` and
//! `para` encodings); ICC white-point and chromatic-adaptation guidance.

use crate::error::CodecError;
use crate::inflate::inflate_zlib;

/// Largest accepted inflated ICC profile, in bytes.
pub const MAX_PROFILE_BYTES: usize = 4 * 1024 * 1024;

/// An RGB matrix ICC profile resolved to plain arithmetic.
#[derive(Debug, Clone)]
pub struct IccMatrixProfile {
    /// Profile connection space → D65 XYZ rows are folded into this matrix:
    /// linear profile RGB → linear sRGB, applied after the TRC decode.
    matrix: [[f64; 3]; 3],
    /// Per-channel tone-curve decode tables (input `0..=1` → linear).
    red: Vec<f32>,
    green: Vec<f32>,
    blue: Vec<f32>,
}

impl IccMatrixProfile {
    /// Maps profile-encoded `rgb` (`0..=1`) to sRGB (`0..=1`, unclamped).
    #[must_use]
    pub fn map_rgb(&self, rgb: [f64; 3]) -> [f64; 3] {
        let lin = [
            decode_channel(&self.red, rgb[0]),
            decode_channel(&self.green, rgb[1]),
            decode_channel(&self.blue, rgb[2]),
        ];
        [
            self.matrix[0][0] * lin[0] + self.matrix[0][1] * lin[1] + self.matrix[0][2] * lin[2],
            self.matrix[1][0] * lin[0] + self.matrix[1][1] * lin[1] + self.matrix[1][2] * lin[2],
            self.matrix[2][0] * lin[0] + self.matrix[2][1] * lin[1] + self.matrix[2][2] * lin[2],
        ]
    }

    /// Maps one sRGB-encoded profile pixel to sRGB bytes.
    #[must_use]
    pub fn map_pixel(&self, pixel: [u8; 3]) -> [u8; 3] {
        let mapped = self.map_rgb([
            f64::from(pixel[0]) / 255.0,
            f64::from(pixel[1]) / 255.0,
            f64::from(pixel[2]) / 255.0,
        ]);
        [
            linear_to_srgb_u8(mapped[0]),
            linear_to_srgb_u8(mapped[1]),
            linear_to_srgb_u8(mapped[2]),
        ]
    }

    /// Applies the profile to straight RGBA8 pixels in place (alpha untouched).
    pub fn apply_rgba(&self, rgba: &mut [u8]) {
        for pixel in rgba.as_chunks_mut::<4>().0 {
            let mapped = self.map_pixel([pixel[0], pixel[1], pixel[2]]);
            pixel[0] = mapped[0];
            pixel[1] = mapped[1];
            pixel[2] = mapped[2];
        }
    }
}

/// Decodes one profile-encoded channel through a tone-curve table.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn decode_channel(table: &[f32], mut value: f64) -> f64 {
    if table.is_empty() {
        return value;
    }
    value = value.clamp(0.0, 1.0);
    #[allow(clippy::cast_precision_loss)]
    let scaled = value * (table.len() - 1) as f64;
    let lower = scaled.floor() as usize;
    let upper = scaled.ceil() as usize;
    let lower_v = f64::from(table[lower.min(table.len() - 1)]);
    let upper_v = f64::from(table[upper.min(table.len() - 1)]);
    lower_v + (upper_v - lower_v) * (scaled - lower as f64)
}

/// Gamma-encodes linear sRGB to a byte (sign-preserving for extended values).
fn linear_to_srgb_u8(value: f64) -> u8 {
    let sign = if value < 0.0 { -1.0 } else { 1.0 };
    let magnitude = value.abs();
    let encoded = if magnitude <= 0.003_130_8 {
        12.92 * magnitude
    } else {
        1.055 * magnitude.powf(1.0 / 2.4) - 0.055
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let byte = (sign * encoded.clamp(0.0, 1.0) * 255.0).round() as i32;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let clamped = byte.clamp(0, 255) as u8;
    clamped
}

/// Parses an ICC profile into an RGB matrix profile.
///
/// # Errors
/// Returns [`CodecError`] for truncated input, a non-display RGB profile, or
/// an unsupported tag encoding.
pub fn parse_icc_profile(input: &[u8]) -> Result<IccMatrixProfile, CodecError> {
    let header = input.get(..128).ok_or(CodecError::Truncated)?;
    let size = u32::from_be_bytes(header[0..4].try_into().map_err(|_| CodecError::Truncated)?);
    if size as usize != input.len() {
        return Err(CodecError::Invalid("profile size"));
    }
    let class = &header[12..16];
    if class != b"mntr" && class != b"spac" {
        return Err(CodecError::Unsupported("profile class"));
    }
    if &header[16..20] != b"RGB " {
        return Err(CodecError::Unsupported("profile color space"));
    }
    if &header[20..24] != b"XYZ " {
        return Err(CodecError::Unsupported("profile connection space"));
    }
    let tag_count = u32::from_be_bytes(
        input
            .get(128..132)
            .ok_or(CodecError::Truncated)?
            .try_into()
            .map_err(|_| CodecError::Truncated)?,
    ) as usize;
    let mut tags: Vec<([u8; 4], usize, usize)> = Vec::new();
    for index in 0..tag_count {
        let entry = input
            .get(132 + index * 12..132 + (index + 1) * 12)
            .ok_or(CodecError::Truncated)?;
        let mut signature = [0u8; 4];
        signature.copy_from_slice(&entry[0..4]);
        let offset =
            u32::from_be_bytes(entry[4..8].try_into().map_err(|_| CodecError::Truncated)?) as usize;
        let length = u32::from_be_bytes(entry[8..12].try_into().map_err(|_| CodecError::Truncated)?)
            as usize;
        let end = offset
            .checked_add(length)
            .ok_or(CodecError::Invalid("tag range"))?;
        if end > input.len() {
            return Err(CodecError::Truncated);
        }
        tags.push((signature, offset, length));
    }
    let find = |signature: &[u8; 4]| -> Result<(usize, usize), CodecError> {
        tags.iter()
            .find(|(name, _, _)| name == signature)
            .map(|(_, offset, length)| (*offset, *length))
            .ok_or(CodecError::Unsupported("profile tag"))
    };
    let (red_offset, _) = find(b"rXYZ")?;
    let (green_offset, _) = find(b"gXYZ")?;
    let (blue_offset, _) = find(b"bXYZ")?;
    let (red_trc, _) = find(b"rTRC")?;
    let (green_trc, _) = find(b"gTRC")?;
    let (blue_trc, _) = find(b"bTRC")?;
    let red_xyz = read_xyz_number(input, red_offset)?;
    let green_xyz = read_xyz_number(input, green_offset)?;
    let blue_xyz = read_xyz_number(input, blue_offset)?;
    let red = read_tone_curve(input, red_trc)?;
    let green = read_tone_curve(input, green_trc)?;
    let blue = read_tone_curve(input, blue_trc)?;
    // Spec: ICC.1:2022 §4.3 and §9.2.3 — the profile connection space is
    // always D50 XYZ, and the colorant tags are already PCS-relative. Relative
    // colorimetric conversion to the sRGB D65 working space therefore adapts
    // the fixed D50 PCS white to D65; the media white point (`wtpt`) describes
    // the measured medium, not the PCS illuminant, so it must not replace this
    // adaptation (an sRGB display profile with D65 `wtpt` otherwise rotates
    // its D50-adapted primaries and shifts pure colors).
    // Columns are the colorants; rows below fold in the PCS→D65 adaptation and
    // the D65→linear-sRGB matrix so application is one multiply.
    let to_pcs = [
        [red_xyz[0], green_xyz[0], blue_xyz[0]],
        [red_xyz[1], green_xyz[1], blue_xyz[1]],
        [red_xyz[2], green_xyz[2], blue_xyz[2]],
    ];
    let adapt = bradford_to_d65(PCS_D50);
    let pcs_to_d65 = multiply_3x3(adapt, to_pcs);
    let matrix = multiply_3x3(XYZ_D65_TO_LINEAR_SRGB, pcs_to_d65);
    Ok(IccMatrixProfile {
        matrix,
        red,
        green,
        blue,
    })
}

/// Reads an `XYZNumber` tag body (s15Fixed16 per channel, D50-adaptedPCS).
fn read_xyz_number(input: &[u8], offset: usize) -> Result<[f64; 3], CodecError> {
    let body = input
        .get(offset..offset + 20)
        .ok_or(CodecError::Truncated)?;
    if &body[0..4] != b"XYZ " {
        return Err(CodecError::Invalid("XYZNumber type"));
    }
    let channel = |range: std::ops::Range<usize>| -> Result<f64, CodecError> {
        let raw = i32::from_be_bytes(
            body.get(range)
                .ok_or(CodecError::Truncated)?
                .try_into()
                .map_err(|_| CodecError::Truncated)?,
        );
        Ok(f64::from(raw) / 65_536.0)
    };
    Ok([channel(8..12)?, channel(12..16)?, channel(16..20)?])
}

/// Reads a `curv` or `para` tone-curve tag into a 0..=1 decode table.
fn read_tone_curve(input: &[u8], offset: usize) -> Result<Vec<f32>, CodecError> {
    const SAMPLES: usize = 1024;
    let kind = input.get(offset..offset + 4).ok_or(CodecError::Truncated)?;
    if kind == b"curv" {
        let count = u32::from_be_bytes(
            input
                .get(offset + 8..offset + 12)
                .ok_or(CodecError::Truncated)?
                .try_into()
                .map_err(|_| CodecError::Truncated)?,
        ) as usize;
        if count == 0 {
            return Ok(Vec::new());
        }
        if count == 1 {
            let gamma = u16::from_be_bytes(
                input
                    .get(offset + 12..offset + 14)
                    .ok_or(CodecError::Truncated)?
                    .try_into()
                    .map_err(|_| CodecError::Truncated)?,
            );
            return Ok(gamma_table(f64::from(gamma) / 256.0));
        }
        if count > 4096 {
            return Err(CodecError::OversizedChunk);
        }
        let mut table = Vec::with_capacity(count);
        for index in 0..count {
            let entry = u16::from_be_bytes(
                input
                    .get(offset + 12 + index * 2..offset + 14 + index * 2)
                    .ok_or(CodecError::Truncated)?
                    .try_into()
                    .map_err(|_| CodecError::Truncated)?,
            );
            table.push(f32::from(entry) / 65_535.0);
        }
        return Ok(table);
    }
    if kind == b"para" {
        return read_parametric_curve(input, offset, SAMPLES);
    }
    Err(CodecError::Unsupported("tone curve type"))
}

/// Clamps a `0..=1` curve value to `f32` for table storage.
#[allow(clippy::cast_possible_truncation)]
fn table_sample(value: f64) -> f32 {
    value.clamp(0.0, 1.0) as f32
}

/// Samples a `para` parametric curve into a decode table.
#[allow(clippy::many_single_char_names)]
fn read_parametric_curve(
    input: &[u8],
    offset: usize,
    samples: usize,
) -> Result<Vec<f32>, CodecError> {
    let function = u16::from_be_bytes(
        input
            .get(offset + 8..offset + 10)
            .ok_or(CodecError::Truncated)?
            .try_into()
            .map_err(|_| CodecError::Truncated)?,
    );
    let parameter = |index: usize| -> Result<f64, CodecError> {
        let raw = i32::from_be_bytes(
            input
                .get(offset + 12 + index * 4..offset + 16 + index * 4)
                .ok_or(CodecError::Truncated)?
                .try_into()
                .map_err(|_| CodecError::Truncated)?,
        );
        Ok(f64::from(raw) / 65_536.0)
    };
    // ICC.1 §10.14 parametric curves (spec symbols g/a/b/c/d/e/f):
    // 0: Y = X^g; 1: Y = (aX+b)^g (0 below -b/a); 2: + c (c below -b/a);
    // 3: Y = (aX+b)^g above d else cX; 4: + e above d else cX + f.
    let eval = |input: f64| -> f64 {
        match function {
            0 => input.powf(parameter(0).unwrap_or(1.0)),
            1 => {
                let (g, a, b) = (
                    parameter(0).unwrap_or(1.0),
                    parameter(1).unwrap_or(1.0),
                    parameter(2).unwrap_or(0.0),
                );
                if a * input + b <= 0.0 {
                    0.0
                } else {
                    (a * input + b).powf(g)
                }
            }
            2 => {
                let (g, a, b, c) = (
                    parameter(0).unwrap_or(1.0),
                    parameter(1).unwrap_or(1.0),
                    parameter(2).unwrap_or(0.0),
                    parameter(3).unwrap_or(0.0),
                );
                if a * input + b <= 0.0 {
                    c
                } else {
                    (a * input + b).powf(g) + c
                }
            }
            3 => {
                let (g, a, b, c, d) = (
                    parameter(0).unwrap_or(1.0),
                    parameter(1).unwrap_or(1.0),
                    parameter(2).unwrap_or(0.0),
                    parameter(3).unwrap_or(0.0),
                    parameter(4).unwrap_or(0.0),
                );
                if input >= d {
                    (a * input + b).powf(g)
                } else {
                    c * input
                }
            }
            4 => {
                let (g, a, b, c, d, e, f) = (
                    parameter(0).unwrap_or(1.0),
                    parameter(1).unwrap_or(1.0),
                    parameter(2).unwrap_or(0.0),
                    parameter(3).unwrap_or(0.0),
                    parameter(4).unwrap_or(0.0),
                    parameter(5).unwrap_or(0.0),
                    parameter(6).unwrap_or(0.0),
                );
                if input >= d {
                    (a * input + b).powf(g) + e
                } else {
                    c * input + f
                }
            }
            _ => 0.0,
        }
    };
    if !matches!(function, 0..=4) {
        return Err(CodecError::Unsupported("parametric curve"));
    }
    Ok((0..samples)
        .map(|index| {
            #[allow(clippy::cast_precision_loss)]
            let input = index as f64 / (samples - 1) as f64;
            table_sample(eval(input))
        })
        .collect())
}

/// Samples a pure-gamma curve into a decode table.
fn gamma_table(gamma: f64) -> Vec<f32> {
    const SAMPLES: usize = 1024;
    (0..SAMPLES)
        .map(|index| {
            #[allow(clippy::cast_precision_loss)]
            let input = index as f64 / (SAMPLES - 1) as f64;
            table_sample(input.powf(gamma))
        })
        .collect()
}

/// Bradford chromatic-adaptation matrix from `white` to D65.
fn bradford_to_d65(white: [f64; 3]) -> [[f64; 3]; 3] {
    // Cone-response matrices (ICC §6.3.4.2, same Bradford constants the CSS
    // color code uses for D50→D65, generalized to any source white).
    const MA: [[f64; 3]; 3] = [
        [0.8951, 0.2664, -0.1614],
        [-0.7502, 1.7135, 0.0367],
        [0.0389, -0.0685, 1.0296],
    ];
    const MA_INV: [[f64; 3]; 3] = [
        [0.986_992_9, -0.147_054_3, 0.159_962_7],
        [0.432_305_3, 0.518_360_3, 0.049_291_2],
        [-0.008_528_7, 0.040_042_8, 0.968_486_7],
    ];
    const D65: [f64; 3] = [0.95047, 1.0, 1.08883];
    let source = multiply_3x3_vector(MA, white);
    let target = multiply_3x3_vector(MA, D65);
    let mut diagonal = [[0.0; 3]; 3];
    for (index, row) in diagonal.iter_mut().enumerate() {
        row[index] = if source[index].abs() < 1e-12 {
            1.0
        } else {
            target[index] / source[index]
        };
    }
    multiply_3x3(MA_INV, multiply_3x3(diagonal, MA))
}

/// ICC profile connection space illuminant (D50, ICC.1:2022 §4.3).
const PCS_D50: [f64; 3] = [0.9642, 1.0, 0.8249];

/// CIE XYZ-D65 → linear sRGB (CSS Color 4 §17, double precision).
const XYZ_D65_TO_LINEAR_SRGB: [[f64; 3]; 3] = [
    [3.240_454_2, -1.537_138_5, -0.498_531_4],
    [-0.969_266_0, 1.875_991_8, 0.041_556_0],
    [0.055_643_4, -0.204_025_9, 1.057_225_2],
];

fn multiply_3x3(left: [[f64; 3]; 3], right: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut out = [[0.0; 3]; 3];
    for (row, left_row) in left.iter().enumerate() {
        for column in 0..3 {
            out[row][column] = left_row[0] * right[0][column]
                + left_row[1] * right[1][column]
                + left_row[2] * right[2][column];
        }
    }
    out
}

fn multiply_3x3_vector(matrix: [[f64; 3]; 3], vector: [f64; 3]) -> [f64; 3] {
    [
        matrix[0][0] * vector[0] + matrix[0][1] * vector[1] + matrix[0][2] * vector[2],
        matrix[1][0] * vector[0] + matrix[1][1] * vector[1] + matrix[1][2] * vector[2],
        matrix[2][0] * vector[0] + matrix[2][1] * vector[1] + matrix[2][2] * vector[2],
    ]
}

/// Extracts the embedded color profile of an image, if it has one.
///
/// PNG profiles come from `iCCP`; JPEG profiles are reassembled from the APP2
/// `ICC_PROFILE` chunks that precede the first scan; WebP profiles come from
/// the `ICCP` RIFF chunk. GIF, BMP, and ICO return `Ok(None)`. Untagged PNG,
/// JPEG, and WebP files return `Ok(None)`.
///
/// The profile bytes are the raw ICC profile (suitable for
/// [`parse_icc_profile`]).
///
/// # Errors
/// Returns [`CodecError::UnknownFormat`] when the input is not a supported
/// container, [`CodecError::Truncated`] when a profile container is cut off,
/// and [`CodecError::Malformed`] when JPEG `ICC_PROFILE` chunks disagree.
pub fn extract_icc_profile(bytes: &[u8]) -> Result<Option<Vec<u8>>, CodecError> {
    match crate::image::sniff(bytes) {
        Some(crate::image::Container::Png) => extract_png_profile(bytes),
        Some(crate::image::Container::Jpeg) => crate::jpeg::extract_icc_profile(bytes),
        Some(crate::image::Container::Webp) => crate::webp::extract_icc_profile(bytes),
        Some(
            crate::image::Container::Gif
            | crate::image::Container::Bmp
            | crate::image::Container::Ico
            | crate::image::Container::Avif
            | crate::image::Container::Jxl,
        ) => Ok(None),
        None => Err(CodecError::UnknownFormat),
    }
}

/// Extracts and inflates the `iCCP` profile of a PNG file, if it has one.
fn extract_png_profile(png: &[u8]) -> Result<Option<Vec<u8>>, CodecError> {
    let rest = png
        .strip_prefix(&crate::png::SIGNATURE)
        .ok_or(CodecError::Invalid("signature"))?;
    let mut pos = 0usize;
    while pos < rest.len() {
        let end = pos.checked_add(8).ok_or(CodecError::Truncated)?;
        if end > rest.len() {
            return Err(CodecError::Truncated);
        }
        let length = u32::from_be_bytes(
            rest[pos..pos + 4]
                .try_into()
                .map_err(|_| CodecError::Truncated)?,
        ) as usize;
        let data_at = pos + 8;
        let data_end = data_at.checked_add(length).ok_or(CodecError::Truncated)?;
        if data_end + 4 > rest.len() {
            return Err(CodecError::Truncated);
        }
        if &rest[pos + 4..pos + 8] == b"iCCP" {
            let data = &rest[data_at..data_end];
            let null = data
                .iter()
                .position(|byte| *byte == 0)
                .ok_or(CodecError::Invalid("iCCP"))?;
            let method = *data.get(null + 1).ok_or(CodecError::Truncated)?;
            if method != 0 {
                return Err(CodecError::Unsupported("iCCP compression"));
            }
            let profile = inflate_zlib(&data[null + 2..], MAX_PROFILE_BYTES)?;
            return Ok(Some(profile));
        }
        if &rest[pos + 4..pos + 8] == b"IDAT" {
            return Ok(None);
        }
        pos = data_end + 4;
    }
    Err(CodecError::Truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_display_profile() {
        let mut profile = vec![0u8; 132];
        profile[0..4].copy_from_slice(&132u32.to_be_bytes());
        profile[12..16].copy_from_slice(b"link");
        profile[16..20].copy_from_slice(b"RGB ");
        profile[20..24].copy_from_slice(b"XYZ ");
        assert!(matches!(
            parse_icc_profile(&profile),
            Err(CodecError::Unsupported(_))
        ));
    }

    #[test]
    fn gamma_table_endpoints_are_exact() {
        let table = gamma_table(2.2);
        assert!((table[0] - 0.0).abs() < 1e-6);
        assert!((table[1023] - 1.0).abs() < 1e-6);
    }

    /// Builds a minimal matrix profile whose colorants are the D50-adapted
    /// sRGB primaries and whose media white point is D65 (the layout used by
    /// common v2 sRGB profiles).
    #[allow(clippy::cast_possible_truncation)]
    fn srgb_matrix_profile() -> Vec<u8> {
        fn xyz_tag(body: &mut Vec<u8>, xyz: [f64; 3]) {
            body.extend_from_slice(b"XYZ ");
            body.extend_from_slice(&[0; 4]);
            for value in xyz {
                #[allow(clippy::cast_possible_truncation)]
                let fixed = (value * 65_536.0).round() as i32;
                body.extend_from_slice(&fixed.to_be_bytes());
            }
        }
        let tags: Vec<([u8; 4], Vec<u8>)> = vec![
            (b"wtpt".to_owned(), {
                let mut b = Vec::new();
                xyz_tag(&mut b, [0.950_45, 1.0, 1.089_05]);
                b
            }),
            (b"rXYZ".to_owned(), {
                let mut b = Vec::new();
                xyz_tag(&mut b, [0.436_07, 0.222_49, 0.013_92]);
                b
            }),
            (b"gXYZ".to_owned(), {
                let mut b = Vec::new();
                xyz_tag(&mut b, [0.385_15, 0.716_87, 0.097_08]);
                b
            }),
            (b"bXYZ".to_owned(), {
                let mut b = Vec::new();
                xyz_tag(&mut b, [0.143_07, 0.060_61, 0.714_10]);
                b
            }),
        ];
        let trc = {
            let mut b = Vec::new();
            b.extend_from_slice(b"curv");
            b.extend_from_slice(&[0; 4]);
            b.extend_from_slice(&1_u32.to_be_bytes());
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let gamma = (2.2_f64 * 256.0).round() as u16;
            b.extend_from_slice(&gamma.to_be_bytes());
            b
        };
        let mut all_tags = tags;
        for name in [b"rTRC", b"gTRC", b"bTRC"] {
            all_tags.push((name.to_owned(), trc.clone()));
        }
        let table_start = 132 + all_tags.len() * 12;
        let mut body = vec![0_u8; table_start];
        body[0..4].copy_from_slice(&[0; 4]);
        body[8..12].copy_from_slice(&[2, 0x10, 0, 0]);
        body[12..16].copy_from_slice(b"mntr");
        body[16..20].copy_from_slice(b"RGB ");
        body[20..24].copy_from_slice(b"XYZ ");
        body[128..132].copy_from_slice(&(all_tags.len() as u32).to_be_bytes());
        let mut offset = table_start;
        for (index, (name, data)) in all_tags.iter().enumerate() {
            let entry = 132 + index * 12;
            body[entry..entry + 4].copy_from_slice(name);
            body[entry + 4..entry + 8].copy_from_slice(&(offset as u32).to_be_bytes());
            body[entry + 8..entry + 12].copy_from_slice(&(data.len() as u32).to_be_bytes());
            body.extend_from_slice(data);
            while !body.len().is_multiple_of(4) {
                body.push(0);
            }
            offset = body.len();
        }
        let size = body.len() as u32;
        body[0..4].copy_from_slice(&size.to_be_bytes());
        body
    }

    #[test]
    fn d50_pcs_colorants_map_srgb_green_without_a_red_shift() -> Result<(), CodecError> {
        let profile = srgb_matrix_profile();
        let matrix = parse_icc_profile(&profile)?;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let green = (100.0_f64).round() as u8;
        let mapped = matrix.map_pixel([0, green, 0]);
        assert!(
            i32::from(mapped[0]) <= 2 && (i32::from(mapped[1]) - 100).abs() <= 2 && mapped[2] == 0,
            "mapped green {mapped:?}"
        );
        Ok(())
    }
}
