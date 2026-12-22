//! Compact intermediate framebuffer pixel formats for fast CPU rasterization.
//!
//! `PremulLinearColor` uses 16 bytes/pixel (`4 × f32`). Tile-local and retained
//! compact surfaces can store pixels in `RgbaF16` (8 bytes/pixel, IEEE 754
//! binary16 round-to-nearest-even) or `Rgba8` (4 bytes/pixel, premultiplied
//! gamma-encoded sRGB), cutting framebuffer and cache footprint by 2×–4×.
//!
//! Spec: IEEE 754-2008 §3.6 (binary16); CSS Color 4 §4.4 (sRGB).

use crate::RasterError;
use crate::color::{
    PremulLinearColor, SrgbQuantizeTables, quantize_srgb_u8_with_tables, quantize_u8,
    srgb_encode_sqrt_lut, srgb_encode_with_lut, srgb_quantize_tables,
};
use crate::scene::{Image, pixel_byte_len};

/// Storage format for a compact CPU raster surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// 4 bytes/pixel: premultiplied gamma-encoded sRGB bytes `[r, g, b, a]`.
    Rgba8,
    /// 8 bytes/pixel: premultiplied linear-light IEEE 754 binary16 channels.
    RgbaF16,
    /// 16 bytes/pixel: premultiplied linear-light IEEE 754 binary32 channels.
    RgbaF32,
}

impl PixelFormat {
    /// Bytes occupied by one pixel in this format.
    #[must_use]
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgba8 => 4,
            Self::RgbaF16 => 8,
            Self::RgbaF32 => 16,
        }
    }

    /// Stable lowercase identifier for benchmarks and receipts.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Rgba8 => "rgba8",
            Self::RgbaF16 => "rgba-f16",
            Self::RgbaF32 => "rgba-f32",
        }
    }
}

/// Premultiplied IEEE 754 binary16 linear-light color (8 bytes/pixel).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RgbaF16 {
    /// Raw IEEE 754 binary16 bits `[r, g, b, a]`.
    pub channels: [u16; 4],
}

impl RgbaF16 {
    /// Packs a binary32 premultiplied linear color into binary16.
    #[inline]
    #[must_use]
    pub(crate) fn from_premul(color: PremulLinearColor) -> Self {
        Self {
            channels: [
                f32_to_f16(color.r),
                f32_to_f16(color.g),
                f32_to_f16(color.b),
                f32_to_f16(color.a),
            ],
        }
    }

    /// Unpacks back to binary32 premultiplied linear color.
    #[inline]
    #[must_use]
    pub(crate) fn to_premul(self) -> PremulLinearColor {
        PremulLinearColor {
            r: f16_to_f32(self.channels[0]),
            g: f16_to_f32(self.channels[1]),
            b: f16_to_f32(self.channels[2]),
            a: f16_to_f32(self.channels[3]),
        }
    }
}

/// Premultiplied gamma-encoded sRGB 8-bit color (4 bytes/pixel).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rgba8Premul {
    /// Premultiplied sRGB bytes `[r, g, b, a]`.
    pub channels: [u8; 4],
}

impl Rgba8Premul {
    /// Packs a binary32 premultiplied linear color into premultiplied sRGB bytes.
    #[inline]
    #[must_use]
    pub(crate) fn from_premul(
        color: PremulLinearColor,
        enc_lut: &[f32; crate::color::SRGB_LUT_LEN],
    ) -> Self {
        if color.a <= 0.0 || !color.a.is_finite() {
            return Self { channels: [0; 4] };
        }
        let a = color.a.clamp(0.0, 1.0);
        let inv_a = 1.0 / a;
        let sr = srgb_encode_with_lut(color.r * inv_a, enc_lut).clamp(0.0, 1.0);
        let sg = srgb_encode_with_lut(color.g * inv_a, enc_lut).clamp(0.0, 1.0);
        let sb = srgb_encode_with_lut(color.b * inv_a, enc_lut).clamp(0.0, 1.0);
        Self {
            channels: [
                quantize_u8(sr * a),
                quantize_u8(sg * a),
                quantize_u8(sb * a),
                quantize_u8(a),
            ],
        }
    }

    /// Converts to straight-alpha sRGB RGBA8 bytes.
    #[inline]
    #[must_use]
    pub fn to_straight_rgba8(self) -> [u8; 4] {
        let [r, g, b, a] = self.channels;
        if a == 0 {
            return [0, 0, 0, 0];
        }
        if a == 255 {
            return [r, g, b, 255];
        }
        let inv_a = 255.0 / f32::from(a);
        [
            quantize_u8((f32::from(r) * inv_a) / 255.0),
            quantize_u8((f32::from(g) * inv_a) / 255.0),
            quantize_u8((f32::from(b) * inv_a) / 255.0),
            a,
        ]
    }
}

/// Converts a binary32 float to IEEE 754 binary16 using round-to-nearest-even.
///
/// Spec: IEEE 754-2008 §3.6 (binary16), §4.3.1 (ties to even).
#[inline]
#[must_use]
pub fn f32_to_f16(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    #[allow(clippy::cast_possible_wrap)]
    let exp = ((bits >> 23) & 0xFF) as i32;
    let frac = bits & 0x007F_FFFF;

    if exp == 255 {
        // Preserve sign; collapse non-zero payloads to quiet NaN.
        if frac != 0 {
            return sign | 0x7E00;
        }
        return sign | 0x7C00;
    }

    let half_exp = exp - 127 + 15;
    if half_exp >= 31 {
        return sign | 0x7C00;
    }
    if half_exp <= 0 {
        if half_exp < -10 {
            return sign;
        }
        // Subnormal binary16: restore implicit leading 1 bit and round to even.
        let mantissa = frac | 0x0080_0000;
        let shift = (14 - half_exp).cast_unsigned();
        let rounded = mantissa >> shift;
        let rem_mask = (1_u32 << shift) - 1;
        let rem = mantissa & rem_mask;
        let half = 1_u32 << (shift - 1);
        let inc = u32::from(rem > half || (rem == half && (rounded & 1) != 0));
        return sign | u16::try_from(rounded + inc).unwrap_or(0x03FF);
    }

    // Normal binary16: shift 23-bit mantissa down to 10 bits with round-to-even.
    let rounded = frac >> 13;
    let rem = frac & 0x1FFF;
    let inc = u32::from(rem > 0x1000 || (rem == 0x1000 && (rounded & 1) != 0));
    let packed = (half_exp.cast_unsigned() << 10) + rounded + inc;
    // Overflow from mantissa rounding naturally bumps exponent to 31 (infinity).
    sign | u16::try_from(packed).unwrap_or(0x7C00)
}

/// Converts an IEEE 754 binary16 value exactly to binary32.
#[inline]
#[must_use]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = u32::from((bits >> 10) & 0x1F);
    let frac = u32::from(bits & 0x03FF);

    let out = if exp == 0 {
        if frac == 0 {
            sign
        } else {
            // Normalize subnormal binary16 into binary32.
            let mut m = frac;
            let mut e: i32 = -14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03FF;
            sign | ((e + 127).cast_unsigned() << 23) | (m << 13)
        }
    } else if exp == 31 {
        sign | 0x7F80_0000 | (frac << 13)
    } else {
        sign | ((exp + (127 - 15)) << 23) | (frac << 13)
    };
    f32::from_bits(out)
}

/// Backing storage for a [`CompactSurface`].
#[derive(Debug, Clone)]
pub(crate) enum CompactBuffer {
    Rgba8(Vec<Rgba8Premul>),
    RgbaF16(Vec<RgbaF16>),
    RgbaF32(Vec<PremulLinearColor>),
}

/// Retained framebuffer stored in a chosen [`PixelFormat`].
#[derive(Debug, Clone)]
pub struct CompactSurface {
    /// Width in device pixels.
    pub width: u32,
    /// Height in device pixels.
    pub height: u32,
    /// Pixel format used for backing storage.
    pub format: PixelFormat,
    pub(crate) buffer: CompactBuffer,
}

impl CompactSurface {
    pub(crate) fn new(width: u32, height: u32, format: PixelFormat) -> Result<Self, RasterError> {
        let _ = pixel_byte_len(width, height)?;
        let count = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| RasterError::Validation("surface pixel count overflows usize".into()))?;
        let buffer = match format {
            PixelFormat::Rgba8 => CompactBuffer::Rgba8(vec![Rgba8Premul::default(); count]),
            PixelFormat::RgbaF16 => CompactBuffer::RgbaF16(vec![RgbaF16::default(); count]),
            PixelFormat::RgbaF32 => CompactBuffer::RgbaF32(vec![
                PremulLinearColor {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                };
                count
            ]),
        };
        Ok(Self {
            width,
            height,
            format,
            buffer,
        })
    }

    /// Backing pixel-buffer allocation size in bytes.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        match &self.buffer {
            CompactBuffer::Rgba8(v) => v.len().saturating_mul(4),
            CompactBuffer::RgbaF16(v) => v.len().saturating_mul(8),
            CompactBuffer::RgbaF32(v) => v.len().saturating_mul(16),
        }
    }

    /// Writes one row starting at `(x0, y)` from `src`.
    pub(crate) fn write_span(&mut self, x0: u32, y: u32, src: &[PremulLinearColor]) {
        let start = (y as usize) * (self.width as usize) + (x0 as usize);
        match &mut self.buffer {
            CompactBuffer::Rgba8(v) => {
                let enc_lut = srgb_encode_sqrt_lut();
                for (dst, &px) in v[start..start + src.len()].iter_mut().zip(src) {
                    *dst = Rgba8Premul::from_premul(px, enc_lut);
                }
            }
            CompactBuffer::RgbaF16(v) => {
                for (dst, &px) in v[start..start + src.len()].iter_mut().zip(src) {
                    *dst = RgbaF16::from_premul(px);
                }
            }
            CompactBuffer::RgbaF32(v) => {
                v[start..start + src.len()].copy_from_slice(src);
            }
        }
    }

    /// Converts the compact framebuffer into a straight-alpha sRGB RGBA8 [`Image`].
    ///
    /// # Errors
    /// Returns [`RasterError::Validation`] if dimensions or buffer length are invalid.
    pub fn to_rgba8_image(&self) -> Result<Image, RasterError> {
        let byte_len = pixel_byte_len(self.width, self.height)?;
        let mut pixels = vec![0_u8; byte_len];
        let tables = srgb_quantize_tables();
        match &self.buffer {
            CompactBuffer::Rgba8(v) => {
                for (&px, dst) in v.iter().zip(pixels.as_chunks_mut::<4>().0) {
                    *dst = px.to_straight_rgba8();
                }
            }
            CompactBuffer::RgbaF16(v) => {
                for (&px, dst) in v.iter().zip(pixels.as_chunks_mut::<4>().0) {
                    *dst = quantize_premul_with_tables(px.to_premul(), tables);
                }
            }
            CompactBuffer::RgbaF32(v) => {
                for (&px, dst) in v.iter().zip(pixels.as_chunks_mut::<4>().0) {
                    *dst = quantize_premul_with_tables(px, tables);
                }
            }
        }
        Image::new(self.width, self.height, pixels)
    }
}

#[inline]
pub(crate) fn quantize_premul_with_tables(
    color: PremulLinearColor,
    tables: &SrgbQuantizeTables,
) -> [u8; 4] {
    if color.a == 0.0 {
        return [0, 0, 0, 0];
    }
    if (color.a - 1.0).abs() == 0.0 {
        return [
            quantize_srgb_u8_with_tables(color.r, tables),
            quantize_srgb_u8_with_tables(color.g, tables),
            quantize_srgb_u8_with_tables(color.b, tables),
            255,
        ];
    }
    let inv_a = 1.0 / color.a;
    [
        quantize_srgb_u8_with_tables(color.r * inv_a, tables),
        quantize_srgb_u8_with_tables(color.g * inv_a, tables),
        quantize_srgb_u8_with_tables(color.b * inv_a, tables),
        quantize_u8(color.a),
    ]
}

/// Quantizes a linear slice directly into straight-alpha RGBA8 bytes.
#[inline]
pub(crate) fn quantize_span_rgba8(
    src: &[PremulLinearColor],
    dst: &mut [u8],
    tables: &SrgbQuantizeTables,
) {
    let mut last_bits: Option<[u32; 4]> = None;
    let mut last_rgba = [0_u8; 4];
    for (&px, out) in src.iter().zip(dst.as_chunks_mut::<4>().0) {
        let bits = [
            px.r.to_bits(),
            px.g.to_bits(),
            px.b.to_bits(),
            px.a.to_bits(),
        ];
        if last_bits != Some(bits) {
            last_rgba = quantize_premul_with_tables(px, tables);
            last_bits = Some(bits);
        }
        *out = last_rgba;
    }
}
