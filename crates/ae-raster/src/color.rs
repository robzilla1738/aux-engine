//! Color spaces, transfer functions, and conversion used by rasterization.
//!
//! Spec: CSS Color 4 §4.4 (sRGB), §4.7 (`display-p3`), §10 (interpolation);
//! CSS Color 5 §4 (wide-gamut color spaces).

use crate::RasterError;

/// Color space in which [`Color`] components are encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColorSpace {
    /// Gamma-encoded sRGB (`rgb()` / `#rrggbb`).
    Srgb,
    /// Linear-light sRGB primaries with a D65 white point.
    LinearSrgb,
    /// Gamma-encoded Display P3 primaries with a D65 white point.
    DisplayP3,
}

/// Linear-light RGBA color used internally by exact raster algorithms.
///
/// Components are scene-referred linear-light values. Alpha is independent and
/// is required to lie in `[0, 1]`; RGB components are finite and may exceed 1
/// for future HDR render targets.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinearColor {
    /// Linear red channel.
    pub r: f32,
    /// Linear green channel.
    pub g: f32,
    /// Linear blue channel.
    pub b: f32,
    /// Straight alpha channel in `[0, 1]`.
    pub a: f32,
}

impl LinearColor {
    /// Constructs a linear color after finite/alpha validation.
    ///
    /// # Errors
    /// Returns [`RasterError::Validation`] if a channel is non-finite or alpha is outside `[0, 1]`.
    pub fn new(r: f32, g: f32, b: f32, a: f32) -> Result<Self, RasterError> {
        if ![r, g, b, a].iter().all(|v| v.is_finite()) {
            return Err(RasterError::Validation(
                "linear color channels must be finite".into(),
            ));
        }
        if !(0.0..=1.0).contains(&a) {
            return Err(RasterError::Validation(
                "linear color alpha must be in [0, 1]".into(),
            ));
        }
        Ok(Self { r, g, b, a })
    }

    /// Opaque black.
    pub const BLACK: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };

    /// Opaque white.
    pub const WHITE: Self = Self {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };

    /// Transparent black.
    pub const TRANSPARENT: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };

    /// Multiplies alpha by coverage without using fused multiply-add.
    #[must_use]
    pub fn scaled_alpha(self, coverage: f32) -> Self {
        Self {
            r: self.r,
            g: self.g,
            b: self.b,
            a: self.a * coverage,
        }
    }

    /// Porter-Duff source-over compositing for straight alpha colors.
    ///
    /// Spec: Compositing and Blending Level 1 §5.1 (`source-over`).
    #[must_use]
    pub fn source_over(self, dst: Self) -> Self {
        let inv_src_a = 1.0 - self.a;
        let out_a = self.a + (dst.a * inv_src_a);
        if out_a == 0.0 {
            return Self::TRANSPARENT;
        }
        let src_r = self.r * self.a;
        let src_g = self.g * self.a;
        let src_b = self.b * self.a;
        let dst_r = (dst.r * dst.a) * inv_src_a;
        let dst_g = (dst.g * dst.a) * inv_src_a;
        let dst_b = (dst.b * dst.a) * inv_src_a;
        Self {
            r: (src_r + dst_r) / out_a,
            g: (src_g + dst_g) / out_a,
            b: (src_b + dst_b) / out_a,
            a: out_a,
        }
    }

    /// Quantizes to 8-bit sRGB-encoded RGBA bytes using round-to-nearest.
    ///
    /// Output range is clamped only after all linear-light arithmetic, matching
    /// the final encoding stage of CSS Color 4 §12.
    #[must_use]
    pub fn to_rgba8_srgb(self) -> [u8; 4] {
        [
            quantize_u8(srgb_encode(self.r)),
            quantize_u8(srgb_encode(self.g)),
            quantize_u8(srgb_encode(self.b)),
            quantize_u8(self.a),
        ]
    }

    /// Quantizes already gamma-encoded channels to bytes.
    #[must_use]
    pub fn encoded_to_rgba8(self) -> [u8; 4] {
        [
            quantize_u8(self.r),
            quantize_u8(self.g),
            quantize_u8(self.b),
            quantize_u8(self.a),
        ]
    }
}

/// Premultiplied-alpha linear color used as the coherent intermediate framebuffer
/// representation on CPU and GPU rasterizers.
///
/// RGB channels store `straight_rgb * alpha`. This representation makes
/// Porter-Duff source-over a linear accumulation and avoids unrepresentable
/// color/alpha pairs while compositing transparent scenes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PremulLinearColor {
    /// Premultiplied linear red channel.
    pub(crate) r: f32,
    /// Premultiplied linear green channel.
    pub(crate) g: f32,
    /// Premultiplied linear blue channel.
    pub(crate) b: f32,
    /// Straight alpha channel in `[0, 1]`.
    pub(crate) a: f32,
}

impl PremulLinearColor {
    /// Converts straight-alpha linear input into the canonical premultiplied state.
    #[must_use]
    pub(crate) fn from_straight(color: LinearColor) -> Self {
        Self {
            r: color.r * color.a,
            g: color.g * color.a,
            b: color.b * color.a,
            a: color.a,
        }
    }

    /// Scales color and alpha by geometric coverage.
    #[must_use]
    pub(crate) fn scaled_coverage(self, coverage: f32) -> Self {
        Self {
            r: self.r * coverage,
            g: self.g * coverage,
            b: self.b * coverage,
            a: self.a * coverage,
        }
    }

    /// Converts back to straight alpha for final encoding. Fully transparent
    /// pixels have indeterminate straight color and canonically become black.
    #[must_use]
    pub(crate) fn to_straight(self) -> LinearColor {
        if self.a == 0.0 {
            return LinearColor::TRANSPARENT;
        }
        LinearColor {
            r: self.r / self.a,
            g: self.g / self.a,
            b: self.b / self.a,
            a: self.a,
        }
    }
}

/// Gamma-encoded color paired with its color space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    /// Red channel.
    pub r: f32,
    /// Green channel.
    pub g: f32,
    /// Blue channel.
    pub b: f32,
    /// Straight alpha channel in `[0, 1]`.
    pub a: f32,
    /// Space in which `r`, `g`, and `b` are encoded.
    pub space: ColorSpace,
}

impl Color {
    /// Creates an encoded color after validation.
    ///
    /// # Errors
    /// Returns [`RasterError::Validation`] for non-finite channels or invalid alpha.
    pub fn new(r: f32, g: f32, b: f32, a: f32, space: ColorSpace) -> Result<Self, RasterError> {
        if ![r, g, b, a].iter().all(|v| v.is_finite()) {
            return Err(RasterError::Validation(
                "color channels must be finite".into(),
            ));
        }
        if !(0.0..=1.0).contains(&a) {
            return Err(RasterError::Validation(
                "color alpha must be in [0, 1]".into(),
            ));
        }
        Ok(Self { r, g, b, a, space })
    }

    /// Creates a gamma-encoded sRGB color.
    ///
    /// # Errors
    /// Returns validation errors from [`Color::new`].
    pub fn srgb(r: f32, g: f32, b: f32, a: f32) -> Result<Self, RasterError> {
        Self::new(r, g, b, a, ColorSpace::Srgb)
    }

    /// Converts to linear-light sRGB components.
    ///
    /// Spec: CSS Color 4 §4.7.1 (Display P3 to linear-light conversion).
    #[must_use]
    pub fn to_linear_srgb(self) -> LinearColor {
        let (r, g, b) = match self.space {
            ColorSpace::Srgb => (
                srgb_decode(self.r),
                srgb_decode(self.g),
                srgb_decode(self.b),
            ),
            ColorSpace::LinearSrgb => (self.r, self.g, self.b),
            ColorSpace::DisplayP3 => {
                let pr = srgb_decode(self.r);
                let pg = srgb_decode(self.g);
                let pb = srgb_decode(self.b);
                p3_linear_to_srgb_linear(pr, pg, pb)
            }
        };
        LinearColor { r, g, b, a: self.a }
    }

    /// Converts into another encoded color space.
    ///
    /// Spec: CSS Color 4 §12 (color space conversion through a connection space).
    #[must_use]
    pub fn to_space(self, target: ColorSpace) -> Self {
        if self.space == target {
            return self;
        }
        let linear = self.to_linear_srgb();
        let (r, g, b) = match target {
            ColorSpace::LinearSrgb => (linear.r, linear.g, linear.b),
            ColorSpace::Srgb => (
                srgb_encode(linear.r),
                srgb_encode(linear.g),
                srgb_encode(linear.b),
            ),
            ColorSpace::DisplayP3 => {
                let (pr, pg, pb) = srgb_linear_to_p3_linear(linear.r, linear.g, linear.b);
                (srgb_encode(pr), srgb_encode(pg), srgb_encode(pb))
            }
        };
        Self {
            r,
            g,
            b,
            a: self.a,
            space: target,
        }
    }
}

/// Decodes the sRGB electro-optical transfer function.
///
/// Spec: CSS Color 4 §4.4; IEC 61966-2-1.
#[must_use]
pub fn srgb_decode(value: f32) -> f32 {
    let sign = if value < 0.0 { -1.0 } else { 1.0 };
    let abs = value.abs();
    if abs <= 0.04045 {
        return value / 12.92;
    }
    sign * ((abs + 0.055) / 1.055).powf(2.4)
}

/// `invert(amount)` on one straight color channel.
///
/// Spec: CSS Filter Effects 1 §9. The transfer runs on gamma-encoded sRGB.
/// `0` and `1` stay on those endpoints, because the binary32 evaluation of the
/// sRGB encode of `1` is one ULP under `1` and would otherwise invert to a
/// nonzero residue.
#[allow(clippy::float_cmp)]
#[must_use]
pub fn invert_channel(linear: f32, amount: f32) -> f32 {
    if amount == 0.0 {
        return linear;
    }
    let encoded = if linear == 0.0 || linear == 1.0 {
        linear
    } else {
        srgb_encode(linear)
    };
    let transferred = (encoded + amount * (1.0 - 2.0 * encoded)).clamp(0.0, 1.0);
    if transferred == 0.0 || transferred == 1.0 {
        transferred
    } else {
        srgb_decode(transferred)
    }
}

/// `grayscale(amount)` on straight linear-light RGB channels.
///
/// Spec: CSS Filter Effects Module Level 1 §6 and §9.3 — `grayscale(amount)`
/// is equivalent to `<feColorMatrix type="saturate" values="1 - amount">` in
/// gamma-encoded sRGB (`color-interpolation-filters: sRGB`). An amount of `0`
/// leaves the channels untouched without sRGB round-trip drift.
#[allow(clippy::float_cmp)]
#[must_use]
pub fn grayscale_rgb(r: f32, g: f32, b: f32, amount: f32) -> (f32, f32, f32) {
    let clamped = amount.clamp(0.0, 1.0);
    if clamped == 0.0 {
        return (r, g, b);
    }
    let encode = |v: f32| {
        if v == 0.0 || v == 1.0 {
            v
        } else {
            srgb_encode(v)
        }
    };
    let decode = |v: f32| {
        if v == 0.0 || v == 1.0 {
            v
        } else {
            srgb_decode(v)
        }
    };
    let sr = encode(r);
    let sg = encode(g);
    let sb = encode(b);
    let s = 1.0 - clamped;
    let lum = (0.2126 * sr) + (0.7152 * sg) + (0.0722 * sb);
    let out_r = (lum + (s * (sr - lum))).clamp(0.0, 1.0);
    let out_g = (lum + (s * (sg - lum))).clamp(0.0, 1.0);
    let out_b = (lum + (s * (sb - lum))).clamp(0.0, 1.0);
    (decode(out_r), decode(out_g), decode(out_b))
}

/// Encodes the sRGB electro-optical transfer function.
///
/// Spec: CSS Color 4 §4.4; IEC 61966-2-1.
#[must_use]
pub fn srgb_encode(value: f32) -> f32 {
    let sign = if value < 0.0 { -1.0 } else { 1.0 };
    let abs = value.abs();
    if abs <= 0.003_130_8 {
        return value * 12.92;
    }
    sign * ((1.055 * abs.powf(1.0 / 2.4)) - 0.055)
}

fn mul_row(row: [f32; 3], r: f32, g: f32, b: f32) -> f32 {
    (row[0] * r) + (row[1] * g) + (row[2] * b)
}

fn p3_linear_to_srgb_linear(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    // Spec: CSS Color 4 `XYZ_to_lin_sRGB` × `lin_P3_to_XYZ`, each coefficient
    // rounded once to binary32.
    const M: [[f32; 3]; 3] = [
        [
            f32::from_bits(0x3f9c_cad7),
            f32::from_bits(0xbe66_56b8),
            0.0,
        ],
        [
            f32::from_bits(0xbd2c_43ea),
            f32::from_bits(0x3f85_621f),
            0.0,
        ],
        [
            f32::from_bits(0xbca0_def0),
            f32::from_bits(0xbda1_0bef),
            f32::from_bits(0x3f8c_943b),
        ],
    ];
    (
        mul_row(M[0], r, g, b),
        mul_row(M[1], r, g, b),
        mul_row(M[2], r, g, b),
    )
}

fn srgb_linear_to_p3_linear(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    // Spec: CSS Color 4 `XYZ_to_lin_P3` × `lin_sRGB_to_XYZ`, same rounding.
    const M: [[f32; 3]; 3] = [
        [
            f32::from_bits(0x3f52_8cde),
            f32::from_bits(0x3e35_cc88),
            0.0,
        ],
        [
            f32::from_bits(0x3d07_f6a4),
            f32::from_bits(0x3f77_8096),
            0.0,
        ],
        [
            f32::from_bits(0x3c8b_f0e0),
            f32::from_bits(0x3d94_451c),
            f32::from_bits(0x3f69_17d6),
        ],
    ];
    (
        mul_row(M[0], r, g, b),
        mul_row(M[1], r, g, b),
        mul_row(M[2], r, g, b),
    )
}

/// Binary32 round-to-nearest byte quantization shared by CPU and GPU golden tests.
#[must_use]
pub fn quantize_u8(value: f32) -> u8 {
    let clamped = value.clamp(0.0, 1.0);
    let scaled = (clamped * 255.0) + 0.5;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let byte = scaled.floor() as u8;
    byte
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srgb_transfer_round_trips_midtone() {
        let linear = srgb_decode(0.5);
        assert!((srgb_encode(linear) - 0.5).abs() < 0.000_001);
    }

    #[test]
    fn display_p3_red_converts_to_out_of_srgb_gamut() -> Result<(), RasterError> {
        let red = Color::new(1.0, 0.0, 0.0, 1.0, ColorSpace::DisplayP3)?;
        let srgb = red.to_space(ColorSpace::Srgb);
        assert!(srgb.r > 1.0);
        assert!(srgb.g < 0.0);
        Ok(())
    }

    #[test]
    fn display_p3_matrices_match_css_color_4_once_rounded() {
        let (r, g, b) = p3_linear_to_srgb_linear(1.0, 0.0, 0.0);
        assert_eq!(
            (r.to_bits(), g.to_bits(), b.to_bits()),
            (0x3f9c_cad7, 0xbd2c_43ea, 0xbca0_def0)
        );
        let (r, g, b) = p3_linear_to_srgb_linear(0.0, 1.0, 0.0);
        assert_eq!(
            (r.to_bits(), g.to_bits(), b.to_bits()),
            (0xbe66_56b8, 0x3f85_621f, 0xbda1_0bef)
        );
        let (r, g, b) = p3_linear_to_srgb_linear(0.0, 0.0, 1.0);
        assert_eq!((r.to_bits(), g.to_bits(), b.to_bits()), (0, 0, 0x3f8c_943b));
        let (r, g, b) = srgb_linear_to_p3_linear(1.0, 0.0, 0.0);
        assert_eq!(
            (r.to_bits(), g.to_bits(), b.to_bits()),
            (0x3f52_8cde, 0x3d07_f6a4, 0x3c8b_f0e0)
        );
        let (r, g, b) = srgb_linear_to_p3_linear(0.0, 0.0, 1.0);
        assert_eq!((r.to_bits(), g.to_bits(), b.to_bits()), (0, 0, 0x3f69_17d6));
        let forward = p3_linear_to_srgb_linear(1.0, 0.0, 0.0);
        let back = srgb_linear_to_p3_linear(forward.0, forward.1, forward.2);
        assert!((back.0 - 1.0).abs() < 1.0e-6);
        assert!(back.1.abs() < 1.0e-6);
        assert!(back.2.abs() < 1.0e-6);
    }
}
