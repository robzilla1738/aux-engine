//! Color spaces, transfer functions, and conversion used by rasterization.
//!
//! Spec: CSS Color 4 §4.4 (sRGB), §4.7 (`display-p3`), §10 (interpolation);
//! CSS Color 5 §4 (wide-gamut color spaces).

use std::sync::OnceLock;

use crate::RasterError;

const SRGB_LUT_STEPS: u16 = 4096;
pub(crate) const SRGB_LUT_LEN: usize = (SRGB_LUT_STEPS as usize) + 1;
const SRGB_LUT_SCALE: f32 = SRGB_LUT_STEPS as f32;

pub(crate) struct SrgbQuantizeTables {
    coarse: [u8; 512],
    thresholds: [f32; 255],
}

fn exact_srgb_encode(value: f32) -> f32 {
    let sign = if value < 0.0 { -1.0 } else { 1.0 };
    let abs = value.abs();
    if abs <= 0.003_130_8 {
        return value * 12.92;
    }
    sign * ((1.055 * abs.powf(1.0 / 2.4)) - 0.055)
}

fn exact_srgb_decode(value: f32) -> f32 {
    let sign = if value < 0.0 { -1.0 } else { 1.0 };
    let abs = value.abs();
    if abs <= 0.04045 {
        return value / 12.92;
    }
    sign * ((abs + 0.055) / 1.055).powf(2.4)
}

pub(crate) fn srgb_quantize_tables() -> &'static SrgbQuantizeTables {
    static TABLES: OnceLock<SrgbQuantizeTables> = OnceLock::new();
    TABLES.get_or_init(|| {
        // Exact smallest f32 for each byte transition `k -> k + 1` under
        // `quantize_u8(exact_srgb_encode(v))`. Monotonicity guarantees every
        // `v >= 0` maps identically to the exact `powf` path.
        let thresholds: [f32; 255] = std::array::from_fn(|k| {
            let k_u8 = u8::try_from(k).unwrap_or(254);
            let mut bits = exact_srgb_decode((f32::from(k_u8) + 0.5) / 255.0).to_bits();
            while bits > 0 && quantize_u8(exact_srgb_encode(f32::from_bits(bits - 1))) > k_u8 {
                bits -= 1;
            }
            while quantize_u8(exact_srgb_encode(f32::from_bits(bits))) <= k_u8 {
                bits += 1;
            }
            f32::from_bits(bits)
        });
        // Across `[i / 512, (i + 1) / 512]` in `sqrt(v)` space, `255 * srgb_encode(u^2)`
        // increases by at most ~0.72 bytes, so the true output is always `coarse[i]` or
        // `coarse[i] + 1`.
        let coarse: [u8; 512] = std::array::from_fn(|i| {
            let u = f32::from(u16::try_from(i).unwrap_or(511)) / 512.0;
            quantize_u8(exact_srgb_encode(u * u))
        });
        SrgbQuantizeTables { coarse, thresholds }
    })
}

#[inline]
pub(crate) fn quantize_srgb_u8_with_tables(value: f32, tables: &SrgbQuantizeTables) -> u8 {
    if value.is_nan() || value <= 0.0 {
        return 0;
    }
    if value >= 1.0 {
        return 255;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let idx = ((value.sqrt() * 512.0) as usize).min(511);
    let byte = tables.coarse[idx];
    if byte < 255 && value >= tables.thresholds[usize::from(byte)] {
        byte + 1
    } else {
        byte
    }
}

/// Encodes and quantizes a linear-light sRGB channel to an 8-bit sRGB byte,
/// bit-for-bit identical to `quantize_u8(srgb_encode(value))` using exact
/// IEC 61966-2-1 transfer thresholds without per-pixel `powf`.
///
/// Spec: CSS Color 4 §4.4, §12; IEC 61966-2-1.
#[inline]
#[must_use]
pub fn quantize_srgb_u8(value: f32) -> u8 {
    quantize_srgb_u8_with_tables(value, srgb_quantize_tables())
}

#[inline]
pub(crate) fn srgb_decode_u8_lut() -> &'static [f32; 256] {
    static LUT: OnceLock<[f32; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        std::array::from_fn(|i| {
            let v = f32::from(u8::try_from(i).unwrap_or(u8::MAX)) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        })
    })
}

#[inline]
pub(crate) fn srgb_decode_lut() -> &'static [f32; SRGB_LUT_LEN] {
    static LUT: OnceLock<Box<[f32; SRGB_LUT_LEN]>> = OnceLock::new();
    LUT.get_or_init(|| {
        Box::new(std::array::from_fn(|i| {
            let x = f32::from(u16::try_from(i).unwrap_or(SRGB_LUT_STEPS)) / SRGB_LUT_SCALE;
            ((x + 0.055) / 1.055).powf(2.4)
        }))
    })
}

#[inline]
pub(crate) fn srgb_encode_sqrt_lut() -> &'static [f32; SRGB_LUT_LEN] {
    static LUT: OnceLock<Box<[f32; SRGB_LUT_LEN]>> = OnceLock::new();
    LUT.get_or_init(|| {
        Box::new(std::array::from_fn(|i| {
            let u = f32::from(u16::try_from(i).unwrap_or(SRGB_LUT_STEPS)) / SRGB_LUT_SCALE;
            (1.055 * (u * u).powf(1.0 / 2.4)) - 0.055
        }))
    })
}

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
            quantize_srgb_u8(self.r),
            quantize_srgb_u8(self.g),
            quantize_srgb_u8(self.b),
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
    #[inline]
    #[must_use]
    pub(crate) fn to_straight(self) -> LinearColor {
        if self.a == 0.0 {
            return LinearColor::TRANSPARENT;
        }
        if (self.a - 1.0).abs() == 0.0 {
            return LinearColor {
                r: self.r,
                g: self.g,
                b: self.b,
                a: 1.0,
            };
        }
        let inv_a = 1.0 / self.a;
        LinearColor {
            r: self.r * inv_a,
            g: self.g * inv_a,
            b: self.b * inv_a,
            a: self.a,
        }
    }

    #[inline]
    #[must_use]
    pub(crate) fn to_rgba8_srgb_with_tables(self, tables: &SrgbQuantizeTables) -> [u8; 4] {
        let straight = self.to_straight();
        [
            quantize_srgb_u8_with_tables(straight.r, tables),
            quantize_srgb_u8_with_tables(straight.g, tables),
            quantize_srgb_u8_with_tables(straight.b, tables),
            quantize_u8(straight.a),
        ]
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

/// Decodes an 8-bit sRGB channel directly into linear-light `[0, 1]`.
///
/// Spec: CSS Color 4 §4.4; IEC 61966-2-1.
#[inline]
#[must_use]
pub fn srgb_decode_u8(byte: u8) -> f32 {
    srgb_decode_u8_lut()[usize::from(byte)]
}

#[inline]
pub(crate) fn srgb_decode_with_lut(value: f32, lut: &[f32; SRGB_LUT_LEN]) -> f32 {
    let sign = if value < 0.0 { -1.0 } else { 1.0 };
    let abs = value.abs();
    if abs <= 0.04045 {
        return value / 12.92;
    }
    if abs <= 1.0 {
        let scaled = abs * SRGB_LUT_SCALE;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let idx = (scaled as u16).min(SRGB_LUT_STEPS - 1);
        let frac = scaled - f32::from(idx);
        let lo = lut[usize::from(idx)];
        let hi = lut[usize::from(idx) + 1];
        return sign * (lo + (hi - lo) * frac);
    }
    sign * ((abs + 0.055) / 1.055).powf(2.4)
}

/// Decodes the sRGB electro-optical transfer function.
///
/// Uses a 4096-segment piecewise-linear LUT on `[0.04045, 1.0]` (`< 3e-8` max
/// error vs exact `powf(2.4)`) and exact `powf` outside `[0, 1]` for extended-
/// gamut spaces.
///
/// Spec: CSS Color 4 §4.4; IEC 61966-2-1.
#[inline]
#[must_use]
pub fn srgb_decode(value: f32) -> f32 {
    srgb_decode_with_lut(value, srgb_decode_lut())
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
    saturate_rgb(r, g, b, 1.0 - clamped)
}

/// `saturate(amount)` on straight linear-light RGB channels in gamma-encoded sRGB.
///
/// Spec: CSS Filter Effects Module Level 1 §9.3 (`<feColorMatrix type="saturate">`).
#[allow(clippy::float_cmp)]
#[must_use]
pub fn saturate_rgb(r: f32, g: f32, b: f32, amount: f32) -> (f32, f32, f32) {
    let s = amount.max(0.0);
    if s == 1.0 {
        return (r, g, b);
    }
    transform_srgb_channels(r, g, b, |sr, sg, sb| {
        let lum = (0.2126 * sr) + (0.7152 * sg) + (0.0722 * sb);
        (
            (lum + (s * (sr - lum))).clamp(0.0, 1.0),
            (lum + (s * (sg - lum))).clamp(0.0, 1.0),
            (lum + (s * (sb - lum))).clamp(0.0, 1.0),
        )
    })
}

/// `sepia(amount)` on straight linear-light RGB channels in gamma-encoded sRGB.
///
/// Spec: CSS Filter Effects Module Level 1 §9.4.
#[allow(clippy::float_cmp)]
#[must_use]
pub fn sepia_rgb(r: f32, g: f32, b: f32, amount: f32) -> (f32, f32, f32) {
    let a = amount.clamp(0.0, 1.0);
    if a == 0.0 {
        return (r, g, b);
    }
    transform_srgb_channels(r, g, b, |sr, sg, sb| {
        let nr = (0.393 + 0.607 * (1.0 - a)) * sr
            + (0.769 - 0.769 * (1.0 - a)) * sg
            + (0.189 - 0.189 * (1.0 - a)) * sb;
        let ng = (0.349 - 0.349 * (1.0 - a)) * sr
            + (0.686 + 0.314 * (1.0 - a)) * sg
            + (0.168 - 0.168 * (1.0 - a)) * sb;
        let nb = (0.272 - 0.272 * (1.0 - a)) * sr
            + (0.534 - 0.534 * (1.0 - a)) * sg
            + (0.131 + 0.869 * (1.0 - a)) * sb;
        (nr.clamp(0.0, 1.0), ng.clamp(0.0, 1.0), nb.clamp(0.0, 1.0))
    })
}

/// `brightness(amount)` on straight linear-light RGB channels in gamma-encoded sRGB.
///
/// Spec: CSS Filter Effects Module Level 1 §9.5.
#[allow(clippy::float_cmp)]
#[must_use]
pub fn brightness_rgb(r: f32, g: f32, b: f32, amount: f32) -> (f32, f32, f32) {
    let k = amount.max(0.0);
    if k == 1.0 {
        return (r, g, b);
    }
    transform_srgb_channels(r, g, b, |sr, sg, sb| {
        (
            (sr * k).clamp(0.0, 1.0),
            (sg * k).clamp(0.0, 1.0),
            (sb * k).clamp(0.0, 1.0),
        )
    })
}

/// `contrast(amount)` on straight linear-light RGB channels in gamma-encoded sRGB.
///
/// Spec: CSS Filter Effects Module Level 1 §9.6.
#[allow(clippy::float_cmp)]
#[must_use]
pub fn contrast_rgb(r: f32, g: f32, b: f32, amount: f32) -> (f32, f32, f32) {
    let k = amount.max(0.0);
    if k == 1.0 {
        return (r, g, b);
    }
    let offset = 0.5 * (1.0 - k);
    transform_srgb_channels(r, g, b, |sr, sg, sb| {
        (
            (sr * k + offset).clamp(0.0, 1.0),
            (sg * k + offset).clamp(0.0, 1.0),
            (sb * k + offset).clamp(0.0, 1.0),
        )
    })
}

/// `hue-rotate(angle)` on straight linear-light RGB channels in gamma-encoded sRGB.
///
/// Spec: CSS Filter Effects Module Level 1 §9.2 (`<feColorMatrix type="hueRotate">`).
#[allow(clippy::float_cmp)]
#[must_use]
pub fn hue_rotate_rgb(r: f32, g: f32, b: f32, degrees: f32) -> (f32, f32, f32) {
    let rad = degrees.to_radians();
    let (sin, cos) = rad.sin_cos();
    if sin == 0.0 && cos == 1.0 {
        return (r, g, b);
    }
    transform_srgb_channels(r, g, b, |sr, sg, sb| {
        let m00 = 0.213 + cos * 0.787 - sin * 0.213;
        let m01 = 0.715 - cos * 0.715 - sin * 0.715;
        let m02 = 0.072 - cos * 0.072 + sin * 0.928;
        let m10 = 0.213 - cos * 0.213 + sin * 0.143;
        let m11 = 0.715 + cos * 0.285 + sin * 0.140;
        let m12 = 0.072 - cos * 0.072 - sin * 0.283;
        let m20 = 0.213 - cos * 0.213 - sin * 0.787;
        let m21 = 0.715 - cos * 0.715 + sin * 0.715;
        let m22 = 0.072 + cos * 0.928 + sin * 0.072;
        (
            (m00 * sr + m01 * sg + m02 * sb).clamp(0.0, 1.0),
            (m10 * sr + m11 * sg + m12 * sb).clamp(0.0, 1.0),
            (m20 * sr + m21 * sg + m22 * sb).clamp(0.0, 1.0),
        )
    })
}

#[allow(clippy::float_cmp)]
fn transform_srgb_channels(
    r: f32,
    g: f32,
    b: f32,
    f: impl FnOnce(f32, f32, f32) -> (f32, f32, f32),
) -> (f32, f32, f32) {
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
    let (out_r, out_g, out_b) = f(encode(r), encode(g), encode(b));
    (decode(out_r), decode(out_g), decode(out_b))
}

/// Evaluates the CSS Compositing and Blending Level 1 §§9–10 separable or
/// non-separable blend function `B(Cb, Cs)` on straight gamma-encoded sRGB
/// triples in `[0, 1]`.
///
/// Spec: Compositing and Blending Level 1 §9 (Separable Blend Modes) and §10
/// (Non-Separable Blend Modes).
#[must_use]
pub fn blend_srgb(
    backdrop: (f32, f32, f32),
    source: (f32, f32, f32),
    mode: crate::BlendMode,
) -> (f32, f32, f32) {
    use crate::BlendMode;
    let cb = [
        backdrop.0.clamp(0.0, 1.0),
        backdrop.1.clamp(0.0, 1.0),
        backdrop.2.clamp(0.0, 1.0),
    ];
    let cs = [
        source.0.clamp(0.0, 1.0),
        source.1.clamp(0.0, 1.0),
        source.2.clamp(0.0, 1.0),
    ];
    let sep = |f: fn(f32, f32) -> f32| (f(cb[0], cs[0]), f(cb[1], cs[1]), f(cb[2], cs[2]));
    match mode {
        // A Porter-Duff operator leaves the source color as it is.
        BlendMode::Normal
        | BlendMode::Clear
        | BlendMode::Copy
        | BlendMode::Destination
        | BlendMode::DestinationOver
        | BlendMode::SourceIn
        | BlendMode::DestinationIn
        | BlendMode::SourceOut
        | BlendMode::DestinationOut
        | BlendMode::SourceAtop
        | BlendMode::DestinationAtop
        | BlendMode::Xor
        | BlendMode::Lighter => (cs[0], cs[1], cs[2]),
        BlendMode::Multiply => sep(|b, s| b * s),
        BlendMode::Screen => sep(|b, s| b + s - b * s),
        BlendMode::Overlay => sep(|b, s| hard_light_channel(s, b)),
        BlendMode::Darken => sep(f32::min),
        BlendMode::Lighten => sep(f32::max),
        BlendMode::ColorDodge => sep(color_dodge_channel),
        BlendMode::ColorBurn => sep(color_burn_channel),
        BlendMode::HardLight => sep(hard_light_channel),
        BlendMode::SoftLight => sep(soft_light_channel),
        BlendMode::Difference => sep(|b, s| (b - s).abs()),
        BlendMode::Exclusion => sep(|b, s| b + s - 2.0 * b * s),
        BlendMode::Hue => set_lum(set_sat(cs, sat(cb)), lum(cb)),
        BlendMode::Saturation => set_lum(set_sat(cb, sat(cs)), lum(cb)),
        BlendMode::Color => set_lum(cs, lum(cb)),
        BlendMode::Luminosity => set_lum(cb, lum(cs)),
    }
}

fn hard_light_channel(b: f32, s: f32) -> f32 {
    if s <= 0.5 {
        b * (2.0 * s)
    } else {
        let s2 = 2.0 * s - 1.0;
        b + s2 - b * s2
    }
}

fn color_dodge_channel(b: f32, s: f32) -> f32 {
    if b == 0.0 {
        0.0
    } else if s >= 1.0 {
        1.0
    } else {
        (b / (1.0 - s)).min(1.0)
    }
}

fn color_burn_channel(b: f32, s: f32) -> f32 {
    if b >= 1.0 {
        1.0
    } else if s == 0.0 {
        0.0
    } else {
        1.0 - ((1.0 - b) / s).min(1.0)
    }
}

fn soft_light_channel(b: f32, s: f32) -> f32 {
    if s <= 0.5 {
        b - (1.0 - 2.0 * s) * b * (1.0 - b)
    } else {
        let d = if b <= 0.25 {
            ((16.0 * b - 12.0) * b + 4.0) * b
        } else {
            b.sqrt()
        };
        b + (2.0 * s - 1.0) * (d - b)
    }
}

fn lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn clip_color(mut c: [f32; 3]) -> (f32, f32, f32) {
    let l = lum(c);
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    if n < 0.0 && l > n {
        let scale = l / (l - n);
        for v in &mut c {
            *v = l + (*v - l) * scale;
        }
    }
    if x > 1.0 && x > l {
        let scale = (1.0 - l) / (x - l);
        for v in &mut c {
            *v = l + (*v - l) * scale;
        }
    }
    (
        c[0].clamp(0.0, 1.0),
        c[1].clamp(0.0, 1.0),
        c[2].clamp(0.0, 1.0),
    )
}

fn set_lum(c: [f32; 3], target: f32) -> (f32, f32, f32) {
    let d = target - lum(c);
    clip_color([c[0] + d, c[1] + d, c[2] + d])
}

fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let mut order = [(0_usize, c[0]), (1_usize, c[1]), (2_usize, c[2])];
    order.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut out = [0.0_f32; 3];
    if order[2].1 > order[0].1 {
        out[order[1].0] = (order[1].1 - order[0].1) * s / (order[2].1 - order[0].1);
        out[order[2].0] = s;
    }
    out
}

#[inline]
pub(crate) fn srgb_encode_with_lut(value: f32, lut: &[f32; SRGB_LUT_LEN]) -> f32 {
    let sign = if value < 0.0 { -1.0 } else { 1.0 };
    let abs = value.abs();
    if abs <= 0.003_130_8 {
        return value * 12.92;
    }
    if abs <= 1.0 {
        let scaled = abs.sqrt() * SRGB_LUT_SCALE;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let idx = (scaled as u16).min(SRGB_LUT_STEPS - 1);
        let frac = scaled - f32::from(idx);
        let lo = lut[usize::from(idx)];
        let hi = lut[usize::from(idx) + 1];
        return sign * (lo + (hi - lo) * frac);
    }
    sign * ((1.055 * abs.powf(1.0 / 2.4)) - 0.055)
}

/// Encodes the sRGB electro-optical transfer function.
///
/// Uses a `sqrt`-indexed 4096-segment piecewise-linear LUT on `(0.0031308, 1.0]`
/// (`< 4e-8` max error vs exact `powf(1.0 / 2.4)` and bit-identical `u8`
/// quantization) and exact `powf` outside `[0, 1]` for extended-gamut spaces.
///
/// Spec: CSS Color 4 §4.4; IEC 61966-2-1.
#[inline]
#[must_use]
pub fn srgb_encode(value: f32) -> f32 {
    srgb_encode_with_lut(value, srgb_encode_sqrt_lut())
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
    fn srgb_luts_match_iec_reference_and_quantize_bit_identically() {
        for b in 0..=255_u8 {
            let expected = exact_srgb_decode(f32::from(b) / 255.0);
            assert_eq!(srgb_decode_u8(b).to_bits(), expected.to_bits());
            assert_eq!(quantize_srgb_u8(expected), b);
        }

        // Verify every single quantization threshold boundary to +/- 1 ULP.
        let tables = srgb_quantize_tables();
        for (k, &thresh) in tables.thresholds.iter().enumerate() {
            let k_u8 = u8::try_from(k).unwrap_or(254);
            let below = f32::from_bits(thresh.to_bits() - 1);
            assert_eq!(quantize_srgb_u8(below), k_u8);
            assert_eq!(quantize_u8(exact_srgb_encode(below)), k_u8);
            assert_eq!(quantize_srgb_u8(thresh), k_u8 + 1);
            assert_eq!(quantize_u8(exact_srgb_encode(thresh)), k_u8 + 1);
        }

        let mut max_decode_err = 0.0_f32;
        let mut max_encode_err = 0.0_f32;
        for step in 0..=u16::MAX {
            let v = f32::from(step) / f32::from(u16::MAX);
            let dec_err = (srgb_decode(v) - exact_srgb_decode(v)).abs();
            let enc_err = (srgb_encode(v) - exact_srgb_encode(v)).abs();
            max_decode_err = max_decode_err.max(dec_err);
            max_encode_err = max_encode_err.max(enc_err);
            assert_eq!(
                quantize_srgb_u8(v),
                quantize_u8(exact_srgb_encode(v)),
                "u8 quantization mismatch at v={v}"
            );
        }
        assert!(max_decode_err < 1e-6, "max_decode_err={max_decode_err}");
        assert!(max_encode_err < 1e-6, "max_encode_err={max_encode_err}");
        assert!((srgb_encode(-0.5) - exact_srgb_encode(-0.5)).abs() < 1e-6);
        assert!((srgb_encode(1.5) - exact_srgb_encode(1.5)).abs() < 1e-6);
        assert!((srgb_decode(-0.5) - exact_srgb_decode(-0.5)).abs() < 1e-6);
        assert!((srgb_decode(1.5) - exact_srgb_decode(1.5)).abs() < 1e-6);
        assert_eq!(quantize_srgb_u8(f32::NAN), 0);
        assert_eq!(quantize_srgb_u8(-0.1), 0);
        assert_eq!(quantize_srgb_u8(0.0), 0);
        assert_eq!(quantize_srgb_u8(1.0), 255);
        assert_eq!(quantize_srgb_u8(2.0), 255);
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
