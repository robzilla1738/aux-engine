//! CSS Color Level 4, 5, and 6 parser, wide-gamut color-space conversions,
//! missing/powerless component propagation, `alpha()`, `color-mix()`, `light-dark()`,
//! relative color syntax, and `color-layers()`.
//!
//! Spec: W3C CSS Color Module Level 4, Level 5, and Level 6 §3.

use std::fmt;

use crate::parser::{
    ComponentValue, parse_component_values_str, split_top_level_commas, trim_whitespace_slice,
};
use crate::tokenizer::Token;
use crate::values::{AngleUnit, CalcExpr, ValueContext};

pub use crate::color_specified::{canonical_specified_color_value, is_css_color_property};

/// Resolved sRGB color with floating-point RGBA channels (`0.0..=1.0` in-gamut, unclamped when
/// converted from wide-gamut spaces before gamut mapping).
///
/// Spec: W3C CSS Color Module Level 4 §5 & §10.2.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    /// Red channel (`0.0..=1.0` for standard sRGB).
    pub r: f32,
    /// Green channel (`0.0..=1.0` for standard sRGB).
    pub g: f32,
    /// Blue channel (`0.0..=1.0` for standard sRGB).
    pub b: f32,
    /// Alpha channel (`0.0..=1.0`).
    pub a: f32,
}

impl Rgba {
    /// Transparent black (`rgba(0, 0, 0, 0)`).
    pub const TRANSPARENT: Self = Self::new(0.0, 0.0, 0.0, 0.0);
    /// Opaque black (`#000000`).
    pub const BLACK: Self = Self::new(0.0, 0.0, 0.0, 1.0);
    /// Opaque white (`#ffffff`).
    pub const WHITE: Self = Self::new(1.0, 1.0, 1.0, 1.0);

    /// Constructs a floating-point `Rgba`.
    #[must_use]
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    /// Constructs an `Rgba` from 8-bit sRGB channels.
    #[must_use]
    pub fn from_u8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r: f32::from(r) / 255.0,
            g: f32::from(g) / 255.0,
            b: f32::from(b) / 255.0,
            a: f32::from(a) / 255.0,
        }
    }

    /// Converts to clamped 8-bit `[r, g, b, a]` bytes.
    #[must_use]
    pub fn to_u8_rgba(self) -> [u8; 4] {
        [
            float_to_u8(self.r),
            float_to_u8(self.g),
            float_to_u8(self.b),
            float_to_u8(self.a),
        ]
    }

    /// Clamps channels to `[0.0, 1.0]`.
    #[must_use]
    pub const fn clamp(self) -> Self {
        Self {
            r: self.r.clamp(0.0, 1.0),
            g: self.g.clamp(0.0, 1.0),
            b: self.b.clamp(0.0, 1.0),
            a: self.a.clamp(0.0, 1.0),
        }
    }

    /// Converts this sRGB color to perceptual [`Oklab`].
    #[must_use]
    pub fn to_oklab(self) -> Oklab {
        let lin = [
            srgb_to_linear(f64::from(self.r)),
            srgb_to_linear(f64::from(self.g)),
            srgb_to_linear(f64::from(self.b)),
        ];
        let xyz = linear_srgb_to_xyz_d65(lin);
        let [l, a, b] = xyz_d65_to_oklab(xyz);
        Oklab {
            l,
            a,
            b,
            alpha: f64::from(self.a),
        }
    }

    /// Converts this sRGB color to perceptual [`Oklch`].
    #[must_use]
    pub fn to_oklch(self) -> Oklch {
        self.to_oklab().to_oklch()
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn float_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn quantize_srgb_channel(v: f32) -> f32 {
    f32::from(float_to_u8(v)) / 255.0
}

#[allow(clippy::cast_possible_truncation)]
const fn f64_to_f32(v: f64) -> f32 {
    v as f32
}

const fn censor_nan(v: f64) -> f64 {
    if v.is_nan() { 0.0 } else { v }
}

/// Perceptual Oklab color (`L` in `[0, 1]`, `a` and `b` unbounded, `alpha` in `[0, 1]`).
///
/// Spec: W3C CSS Color Module Level 4 §9.2.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Oklab {
    /// Perceptual lightness (`0.0` = black, `1.0` = white).
    pub l: f64,
    /// Green–red opponent axis.
    pub a: f64,
    /// Blue–yellow opponent axis.
    pub b: f64,
    /// Alpha in `[0.0, 1.0]`.
    pub alpha: f64,
}

impl Oklab {
    /// Converts Oklab to polar [`Oklch`].
    #[must_use]
    pub fn to_oklch(self) -> Oklch {
        let c = self.a.hypot(self.b);
        let h = if c <= 0.000_004 + 1e-12 {
            None
        } else {
            Some(normalize_hue(self.b.atan2(self.a).to_degrees()))
        };
        Oklch {
            l: self.l,
            c: if h.is_none() { 0.0 } else { c },
            h,
            alpha: self.alpha,
        }
    }

    /// Converts Oklab to linear sRGB then gamma-encoded sRGB [`Rgba`] (unclamped).
    #[must_use]
    pub fn to_srgb(self) -> Rgba {
        let xyz = oklab_to_xyz_d65([self.l, self.a, self.b]);
        let lin = xyz_d65_to_linear_srgb(xyz);
        Rgba::new(
            f64_to_f32(linear_to_srgb(lin[0])),
            f64_to_f32(linear_to_srgb(lin[1])),
            f64_to_f32(linear_to_srgb(lin[2])),
            f64_to_f32(self.alpha.clamp(0.0, 1.0)),
        )
    }

    /// Converts Oklab to gamut-mapped sRGB [`Rgba`].
    ///
    /// Spec: W3C CSS Color Module Level 4 §13.2.
    #[must_use]
    pub fn to_srgb_gamut_mapped(self) -> Rgba {
        self.to_oklch().to_srgb_gamut_mapped()
    }
}

/// Perceptual polar Oklch color (`L` in `[0, 1]`, `C >= 0`, `H` in `[0, 360)` degrees or `None`).
///
/// Spec: W3C CSS Color Module Level 4 §9.3.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Oklch {
    /// Perceptual lightness (`0.0..=1.0`).
    pub l: f64,
    /// Chroma (`>= 0.0`).
    pub c: f64,
    /// Hue in degrees (`0.0..360.0`), or `None` when achromatic/powerless.
    pub h: Option<f64>,
    /// Alpha (`0.0..=1.0`).
    pub alpha: f64,
}

impl Oklch {
    /// Converts Oklch to rectangular [`Oklab`].
    #[must_use]
    pub fn to_oklab(self) -> Oklab {
        if self.c.abs() <= 0.000_004 + 1e-12 {
            return Oklab {
                l: self.l,
                a: 0.0,
                b: 0.0,
                alpha: self.alpha,
            };
        }
        let h_rad = self.h.unwrap_or(0.0).to_radians();
        Oklab {
            l: self.l,
            a: self.c * h_rad.cos(),
            b: self.c * h_rad.sin(),
            alpha: self.alpha,
        }
    }

    /// Converts Oklch to gamut-mapped sRGB [`Rgba`] using chroma binary search in Oklch.
    #[must_use]
    pub fn to_srgb_gamut_mapped(self) -> Rgba {
        let l = self.l.clamp(0.0, 1.0);
        if l <= 1e-6 {
            return Rgba::new(0.0, 0.0, 0.0, f64_to_f32(self.alpha.clamp(0.0, 1.0)));
        }
        if l >= 1.0 - 1e-6 {
            return Rgba::new(1.0, 1.0, 1.0, f64_to_f32(self.alpha.clamp(0.0, 1.0)));
        }
        let direct = Self { l, ..self }.to_oklab().to_srgb();
        if in_srgb_gamut(direct) {
            return direct.clamp();
        }
        let mut lo = 0.0;
        let mut hi = self.c.max(0.0);
        for _ in 0..24 {
            let mid = f64::midpoint(lo, hi);
            let candidate = Self {
                l,
                c: mid,
                h: self.h,
                alpha: self.alpha,
            }
            .to_oklab()
            .to_srgb();
            if in_srgb_gamut(candidate) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        Self {
            l,
            c: lo,
            h: self.h,
            alpha: self.alpha,
        }
        .to_oklab()
        .to_srgb()
        .clamp()
    }
}

fn in_srgb_gamut(c: Rgba) -> bool {
    const EPS: f32 = 1e-5;
    (-EPS..=1.0 + EPS).contains(&c.r)
        && (-EPS..=1.0 + EPS).contains(&c.g)
        && (-EPS..=1.0 + EPS).contains(&c.b)
}

/// Predefined color spaces accepted by CSS `color(<space> ...)`.
///
/// Spec: W3C CSS Color Module Level 4 §10.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PredefinedColorSpace {
    /// `srgb`
    Srgb,
    /// `srgb-linear`
    SrgbLinear,
    /// `display-p3`
    DisplayP3,
    /// `display-p3-linear`
    DisplayP3Linear,
    /// `a98-rgb`
    A98Rgb,
    /// `prophoto-rgb`
    ProphotoRgb,
    /// `rec2020`
    Rec2020,
    /// `xyz-d50`
    XyzD50,
    /// `xyz` / `xyz-d65`
    XyzD65,
}

impl PredefinedColorSpace {
    /// Parses a CSS `color()` space identifier.
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "srgb" => Some(Self::Srgb),
            "srgb-linear" => Some(Self::SrgbLinear),
            "display-p3" => Some(Self::DisplayP3),
            "display-p3-linear" => Some(Self::DisplayP3Linear),
            "a98-rgb" => Some(Self::A98Rgb),
            "prophoto-rgb" => Some(Self::ProphotoRgb),
            "rec2020" => Some(Self::Rec2020),
            "xyz-d50" => Some(Self::XyzD50),
            "xyz" | "xyz-d65" => Some(Self::XyzD65),
            _ => None,
        }
    }

    /// Canonical CSS name for this predefined color space.
    #[must_use]
    pub const fn css_name(self) -> &'static str {
        match self {
            Self::Srgb => "srgb",
            Self::SrgbLinear => "srgb-linear",
            Self::DisplayP3 => "display-p3",
            Self::DisplayP3Linear => "display-p3-linear",
            Self::A98Rgb => "a98-rgb",
            Self::ProphotoRgb => "prophoto-rgb",
            Self::Rec2020 => "rec2020",
            Self::XyzD50 => "xyz-d50",
            Self::XyzD65 => "xyz-d65",
        }
    }
}

/// Color interpolation space for `color-mix()`.
///
/// Spec: W3C CSS Color Module Level 4 §12.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InterpolationColorSpace {
    /// `srgb`
    Srgb,
    /// `srgb-linear`
    SrgbLinear,
    /// `display-p3`
    DisplayP3,
    /// `display-p3-linear`
    DisplayP3Linear,
    /// `a98-rgb`
    A98Rgb,
    /// `prophoto-rgb`
    ProphotoRgb,
    /// `rec2020`
    Rec2020,
    /// `lab`
    Lab,
    /// `oklab`
    Oklab,
    /// `xyz-d50`
    XyzD50,
    /// `xyz` / `xyz-d65`
    XyzD65,
    /// `hsl`
    Hsl,
    /// `hwb`
    Hwb,
    /// `lch`
    Lch,
    /// `oklch`
    Oklch,
}

impl InterpolationColorSpace {
    /// Parses a color interpolation space identifier.
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "srgb" => Some(Self::Srgb),
            "srgb-linear" => Some(Self::SrgbLinear),
            "display-p3" => Some(Self::DisplayP3),
            "display-p3-linear" => Some(Self::DisplayP3Linear),
            "a98-rgb" => Some(Self::A98Rgb),
            "prophoto-rgb" => Some(Self::ProphotoRgb),
            "rec2020" => Some(Self::Rec2020),
            "lab" => Some(Self::Lab),
            "oklab" => Some(Self::Oklab),
            "xyz-d50" => Some(Self::XyzD50),
            "xyz" | "xyz-d65" => Some(Self::XyzD65),
            "hsl" => Some(Self::Hsl),
            "hwb" => Some(Self::Hwb),
            "lch" => Some(Self::Lch),
            "oklch" => Some(Self::Oklch),
            _ => None,
        }
    }

    /// Returns `true` for polar color spaces (`hsl`, `hwb`, `lch`, `oklch`).
    #[must_use]
    pub const fn is_polar(self) -> bool {
        matches!(self, Self::Hsl | Self::Hwb | Self::Lch | Self::Oklch)
    }

    const fn to_native(self) -> NativeColorSpace {
        match self {
            Self::Srgb => NativeColorSpace::Srgb,
            Self::SrgbLinear => NativeColorSpace::Predefined(PredefinedColorSpace::SrgbLinear),
            Self::DisplayP3 => NativeColorSpace::Predefined(PredefinedColorSpace::DisplayP3),
            Self::DisplayP3Linear => {
                NativeColorSpace::Predefined(PredefinedColorSpace::DisplayP3Linear)
            }
            Self::A98Rgb => NativeColorSpace::Predefined(PredefinedColorSpace::A98Rgb),
            Self::ProphotoRgb => NativeColorSpace::Predefined(PredefinedColorSpace::ProphotoRgb),
            Self::Rec2020 => NativeColorSpace::Predefined(PredefinedColorSpace::Rec2020),
            Self::XyzD50 => NativeColorSpace::Predefined(PredefinedColorSpace::XyzD50),
            Self::XyzD65 => NativeColorSpace::Predefined(PredefinedColorSpace::XyzD65),
            Self::Lab => NativeColorSpace::Lab,
            Self::Oklab => NativeColorSpace::Oklab,
            Self::Hsl => NativeColorSpace::Hsl,
            Self::Hwb => NativeColorSpace::Hwb,
            Self::Lch => NativeColorSpace::Lch,
            Self::Oklch => NativeColorSpace::Oklch,
        }
    }
}

/// Hue interpolation strategy for polar color spaces in `color-mix()`.
///
/// Spec: W3C CSS Color Module Level 4 §12.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HueInterpolationMethod {
    /// Shortest arc (`shorter hue`, default).
    #[default]
    Shorter,
    /// Longest arc (`longer hue`).
    Longer,
    /// Increasing angle (`increasing hue`).
    Increasing,
    /// Decreasing angle (`decreasing hue`).
    Decreasing,
}

/// Native representation space of an evaluated or authored CSS Color 4/5 value.
///
/// Channel conventions:
/// - `Srgb` / `Predefined(_)`: `[c0, c1, c2]` (`0..1` nominal).
/// - `Hsl`: `[h_deg, s_pct, l_pct]` (`s_pct, l_pct` in `0..100`).
/// - `Hwb`: `[h_deg, w_pct, b_pct]` (`w_pct, b_pct` in `0..100`).
/// - `Lab`: `[l, a, b]` (`l` in `0..100`).
/// - `Lch`: `[l, c, h_deg]` (`l` in `0..100`).
/// - `Oklab`: `[l, a, b]` (`l` in `0..1`).
/// - `Oklch`: `[l, c, h_deg]` (`l` in `0..1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeColorSpace {
    /// Legacy or relative `srgb`.
    Srgb,
    /// `hsl`
    Hsl,
    /// `hwb`
    Hwb,
    /// `lab`
    Lab,
    /// `lch`
    Lch,
    /// `oklab`
    Oklab,
    /// `oklch`
    Oklch,
    /// Predefined `color(<space> ...)` space.
    Predefined(PredefinedColorSpace),
}

impl NativeColorSpace {
    const fn hue_index(self) -> Option<usize> {
        match self {
            Self::Hsl | Self::Hwb => Some(0),
            Self::Lch | Self::Oklch => Some(2),
            _ => None,
        }
    }

    const fn is_rgb_or_xyz(self) -> bool {
        matches!(self, Self::Srgb | Self::Predefined(_))
    }

    const fn lightness_index(self) -> Option<usize> {
        match self {
            Self::Lab | Self::Lch | Self::Oklab | Self::Oklch => Some(0),
            Self::Hsl => Some(2),
            _ => None,
        }
    }

    const fn colorfulness_index(self) -> Option<usize> {
        match self {
            Self::Lch | Self::Oklch | Self::Hsl => Some(1),
            _ => None,
        }
    }
}

/// Full-precision CSS Color 4/5 color preserving authored color space, per-channel
/// `none` flags, missing alpha, and legacy-sRGB serialization status.
///
/// Spec: W3C CSS Color Module Level 4 §4.4, §12.2, & §15.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetailedColor {
    /// Color space of `channels`.
    pub space: NativeColorSpace,
    /// Three color components in `space` (`0.0` stored for `missing[i] == true`).
    pub channels: [f64; 3],
    /// Per-channel missing (`none`) flags.
    pub missing: [bool; 3],
    /// Alpha channel (`0.0..=1.0`), or `None` when `alpha` is `none`.
    pub alpha: Option<f64>,
    /// Whether this color was authored in a legacy sRGB syntax without `none`
    /// (so it serializes as `rgb()`/`rgba()` and quantizes used sRGB to 8-bit).
    pub legacy_srgb: bool,
}

impl DetailedColor {
    const fn from_rgba_legacy(rgba: Rgba) -> Self {
        Self {
            space: NativeColorSpace::Srgb,
            channels: [rgba.r as f64, rgba.g as f64, rgba.b as f64],
            missing: [false, false, false],
            alpha: Some(rgba.a as f64),
            legacy_srgb: true,
        }
    }

    fn effective_channels(self) -> [f64; 3] {
        [
            if self.missing[0] {
                0.0
            } else {
                self.channels[0]
            },
            if self.missing[1] {
                0.0
            } else {
                self.channels[1]
            },
            if self.missing[2] {
                0.0
            } else {
                self.channels[2]
            },
        ]
    }

    fn to_xyz_d65_raw(self) -> [f64; 3] {
        let c = self.effective_channels();
        match self.space {
            NativeColorSpace::Srgb => space_to_xyz_d65(PredefinedColorSpace::Srgb, c),
            NativeColorSpace::Predefined(sp) => space_to_xyz_d65(sp, c),
            NativeColorSpace::Hsl => space_to_xyz_d65(
                PredefinedColorSpace::Srgb,
                hsl_to_srgb(c[0], c[1] / 100.0, c[2] / 100.0),
            ),
            NativeColorSpace::Hwb => space_to_xyz_d65(
                PredefinedColorSpace::Srgb,
                hwb_to_srgb(c[0], c[1] / 100.0, c[2] / 100.0),
            ),
            NativeColorSpace::Lab => xyz_d50_to_d65(lab_to_xyz_d50(c)),
            NativeColorSpace::Lch => {
                let lab = lch_to_lab(c);
                xyz_d50_to_d65(lab_to_xyz_d50(lab))
            }
            NativeColorSpace::Oklab => oklab_to_xyz_d65(c),
            NativeColorSpace::Oklch => {
                let oklab = oklch_to_oklab(c);
                oklab_to_xyz_d65(oklab)
            }
        }
    }

    /// Converts this color into `target`, detecting powerless components (`1e-5` of reference
    /// range) and carrying forward analogous missing (`none`) components per CSS Color 4 §4.4.1.
    #[must_use]
    pub fn convert_to(self, target: NativeColorSpace) -> Self {
        if self.space == target {
            return Self {
                legacy_srgb: false,
                ..self
            };
        }

        // Check whether source has a powerless hue before leaving `self.space`.
        let mut src_missing = self.missing;
        let c = self.effective_channels();
        match self.space {
            NativeColorSpace::Hsl if c[1].abs() <= 0.001 + 1e-9 => {
                src_missing[0] = true;
            }
            NativeColorSpace::Hwb if c[1] + c[2] >= 99.999 - 1e-9 => {
                src_missing[0] = true;
            }
            NativeColorSpace::Lch if c[1].abs() <= 0.0015 + 1e-10 => {
                src_missing[2] = true;
            }
            NativeColorSpace::Oklch if c[1].abs() <= 0.000_004 + 1e-12 => {
                src_missing[2] = true;
            }
            _ => {}
        }

        // Convert numerically (avoid XYZ round-trip when both spaces are sRGB-based).
        let (mut dst_channels, mut dst_missing) = match (self.space, target) {
            (
                NativeColorSpace::Srgb | NativeColorSpace::Predefined(PredefinedColorSpace::Srgb),
                NativeColorSpace::Srgb | NativeColorSpace::Predefined(PredefinedColorSpace::Srgb),
            ) => (c, [false, false, false]),
            (
                NativeColorSpace::Srgb
                | NativeColorSpace::Hsl
                | NativeColorSpace::Hwb
                | NativeColorSpace::Predefined(PredefinedColorSpace::Srgb),
                NativeColorSpace::Hsl,
            ) => {
                let srgb = self.to_srgb_channels_direct();
                srgb_to_hsl_pct(srgb)
            }
            (
                NativeColorSpace::Srgb
                | NativeColorSpace::Hsl
                | NativeColorSpace::Hwb
                | NativeColorSpace::Predefined(PredefinedColorSpace::Srgb),
                NativeColorSpace::Hwb,
            ) => {
                let srgb = self.to_srgb_channels_direct();
                srgb_to_hwb_pct(srgb)
            }
            (
                NativeColorSpace::Hsl | NativeColorSpace::Hwb,
                NativeColorSpace::Srgb | NativeColorSpace::Predefined(PredefinedColorSpace::Srgb),
            ) => (self.to_srgb_channels_direct(), [false, false, false]),
            (NativeColorSpace::Lab, NativeColorSpace::Lch) => lab_to_lch_with_powerless(c),
            (NativeColorSpace::Lch, NativeColorSpace::Lab) => {
                (lch_to_lab(c), [false, false, false])
            }
            (NativeColorSpace::Oklab, NativeColorSpace::Oklch) => oklab_to_oklch_with_powerless(c),
            (NativeColorSpace::Oklch, NativeColorSpace::Oklab) => {
                (oklch_to_oklab(c), [false, false, false])
            }
            _ => {
                let xyz = self.to_xyz_d65_raw();
                xyz_to_native_with_powerless(target, xyz)
            }
        };

        // Analogous missing-component carry-forward (CSS Color 4 §4.4.1).
        let carried = carry_analogous_missing(self.space, src_missing, target);
        for i in 0..3 {
            if carried[i] {
                dst_missing[i] = true;
                dst_channels[i] = 0.0;
            }
        }

        Self {
            space: target,
            channels: dst_channels,
            missing: dst_missing,
            alpha: self.alpha,
            legacy_srgb: false,
        }
    }

    fn to_srgb_channels_direct(self) -> [f64; 3] {
        let c = self.effective_channels();
        match self.space {
            NativeColorSpace::Srgb | NativeColorSpace::Predefined(PredefinedColorSpace::Srgb) => c,
            NativeColorSpace::Hsl => hsl_to_srgb(c[0], c[1] / 100.0, c[2] / 100.0),
            NativeColorSpace::Hwb => hwb_to_srgb(c[0], c[1] / 100.0, c[2] / 100.0),
            _ => xyz_d65_to_space(PredefinedColorSpace::Srgb, self.to_xyz_d65_raw()),
        }
    }

    /// Serializes this color into its canonical CSSOM computed-value string per CSS Color 4 §15.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn serialize_computed(self) -> String {
        let has_missing = self.missing != [false, false, false] || self.alpha.is_none();
        match self.space {
            NativeColorSpace::Srgb => {
                if self.legacy_srgb && !has_missing {
                    let a = self.alpha.unwrap_or(1.0);
                    return serialize_cssom_rgba(Rgba::new(
                        f64_to_f32(self.channels[0]),
                        f64_to_f32(self.channels[1]),
                        f64_to_f32(self.channels[2]),
                        f64_to_f32(a),
                    ));
                }
                serialize_space_triple(
                    "color(srgb ",
                    self.channels,
                    self.missing,
                    [false, false, false],
                    self.alpha,
                )
            }
            NativeColorSpace::Hsl => {
                if has_missing {
                    return serialize_space_triple(
                        "hsl(",
                        self.channels,
                        self.missing,
                        [false, true, true],
                        self.alpha,
                    );
                }
                let srgb = hsl_to_srgb(
                    self.channels[0],
                    self.channels[1] / 100.0,
                    self.channels[2] / 100.0,
                );
                if self.legacy_srgb {
                    let a = self.alpha.unwrap_or(1.0);
                    serialize_cssom_rgba(Rgba::new(
                        f64_to_f32(srgb[0]),
                        f64_to_f32(srgb[1]),
                        f64_to_f32(srgb[2]),
                        f64_to_f32(a),
                    ))
                } else {
                    serialize_space_triple(
                        "color(srgb ",
                        srgb,
                        [false, false, false],
                        [false, false, false],
                        self.alpha,
                    )
                }
            }
            NativeColorSpace::Hwb => {
                if has_missing {
                    return serialize_space_triple(
                        "hwb(",
                        self.channels,
                        self.missing,
                        [false, true, true],
                        self.alpha,
                    );
                }
                let srgb = hwb_to_srgb(
                    self.channels[0],
                    self.channels[1] / 100.0,
                    self.channels[2] / 100.0,
                );
                if self.legacy_srgb {
                    let a = self.alpha.unwrap_or(1.0);
                    serialize_cssom_rgba(Rgba::new(
                        f64_to_f32(srgb[0]),
                        f64_to_f32(srgb[1]),
                        f64_to_f32(srgb[2]),
                        f64_to_f32(a),
                    ))
                } else {
                    serialize_space_triple(
                        "color(srgb ",
                        srgb,
                        [false, false, false],
                        [false, false, false],
                        self.alpha,
                    )
                }
            }
            NativeColorSpace::Lab => serialize_space_triple(
                "lab(",
                self.channels,
                self.missing,
                [false, false, false],
                self.alpha,
            ),
            NativeColorSpace::Lch => serialize_space_triple(
                "lch(",
                self.channels,
                self.missing,
                [false, false, false],
                self.alpha,
            ),
            NativeColorSpace::Oklab => serialize_space_triple(
                "oklab(",
                self.channels,
                self.missing,
                [false, false, false],
                self.alpha,
            ),
            NativeColorSpace::Oklch => serialize_space_triple(
                "oklch(",
                self.channels,
                self.missing,
                [false, false, false],
                self.alpha,
            ),
            NativeColorSpace::Predefined(sp) => {
                let prefix = format!("color({} ", sp.css_name());
                serialize_space_triple(
                    &prefix,
                    self.channels,
                    self.missing,
                    [false, false, false],
                    self.alpha,
                )
            }
        }
    }
}

fn serialize_space_triple(
    prefix: &str,
    channels: [f64; 3],
    missing: [bool; 3],
    is_pct: [bool; 3],
    alpha: Option<f64>,
) -> String {
    let mut parts = [String::new(), String::new(), String::new()];
    for i in 0..3 {
        if missing[i] {
            "none".clone_into(&mut parts[i]);
        } else if is_pct[i] {
            parts[i] = format!("{}%", format_cssom_float(channels[i]));
        } else {
            parts[i] = format_cssom_float(channels[i]);
        }
    }
    match alpha {
        None => format!("{prefix}{} {} {} / none)", parts[0], parts[1], parts[2]),
        Some(raw) => {
            let a = raw.clamp(0.0, 1.0);
            if (a - 1.0).abs() < 1e-6 {
                format!("{prefix}{} {} {})", parts[0], parts[1], parts[2])
            } else {
                format!(
                    "{prefix}{} {} {} / {})",
                    parts[0],
                    parts[1],
                    parts[2],
                    format_cssom_float(a)
                )
            }
        }
    }
}

/// Propagates analogous missing (`none`) flags from `src` to `dst` per CSS Color 4 §4.4.1.
fn carry_analogous_missing(
    src: NativeColorSpace,
    sm: [bool; 3],
    dst: NativeColorSpace,
) -> [bool; 3] {
    if sm == [false, false, false] {
        return [false, false, false];
    }
    if sm == [true, true, true] {
        return [true, true, true];
    }
    let mut dm = [false, false, false];

    // 1. {Red, X}, {Green, Y}, {Blue, Z} across all RGB and XYZ spaces.
    if src.is_rgb_or_xyz() && dst.is_rgb_or_xyz() {
        for i in 0..3 {
            if sm[i] {
                dm[i] = true;
            }
        }
    }

    // 2. {Lightness}: Lab[0], Lch[0], Oklab[0], Oklch[0], Hsl[2].
    let lightness_missing = src.lightness_index().is_some_and(|idx| sm[idx]);
    if lightness_missing && let Some(dst_l) = dst.lightness_index() {
        dm[dst_l] = true;
    }

    // 3. {Colorfulness}: Lch[1], Oklch[1], Hsl[1].
    let chroma_missing = src.colorfulness_index().is_some_and(|idx| sm[idx]);
    if chroma_missing && let Some(dst_c) = dst.colorfulness_index() {
        dm[dst_c] = true;
    }

    // 4. {Hue}: Hsl[0], Hwb[0], Lch[2], Oklch[2].
    let hue_missing = src.hue_index().is_some_and(|idx| sm[idx]);
    if hue_missing && let Some(dst_h) = dst.hue_index() {
        dm[dst_h] = true;
    }

    // 5. Opponent (a, b) between Lab and Oklab, and biconditional pair carry-forward
    // between (a, b) in Lab/Oklab and (Colorfulness, Hue) in Lch/Oklch/Hsl (plus Hue in Hwb).
    if matches!(src, NativeColorSpace::Lab | NativeColorSpace::Oklab) {
        if matches!(dst, NativeColorSpace::Lab | NativeColorSpace::Oklab) {
            if sm[1] {
                dm[1] = true;
            }
            if sm[2] {
                dm[2] = true;
            }
        }
        if sm[1] && sm[2] {
            if let Some(dst_c) = dst.colorfulness_index() {
                dm[dst_c] = true;
            }
            if let Some(dst_h) = dst.hue_index() {
                dm[dst_h] = true;
            }
        }
    }
    if chroma_missing
        && hue_missing
        && matches!(dst, NativeColorSpace::Lab | NativeColorSpace::Oklab)
    {
        dm[1] = true;
        dm[2] = true;
    }

    // 6. HWB (w, b) pair <-> (Lightness, Colorfulness) pair.
    if src == NativeColorSpace::Hwb && sm[1] && sm[2] {
        if let Some(dst_l) = dst.lightness_index() {
            dm[dst_l] = true;
        }
        if let Some(dst_c) = dst.colorfulness_index() {
            dm[dst_c] = true;
        }
        if sm[0] && matches!(dst, NativeColorSpace::Lab | NativeColorSpace::Oklab) {
            dm = [true, true, true];
        }
    }
    let src_lc_both_missing = match src {
        NativeColorSpace::Hsl | NativeColorSpace::Lch | NativeColorSpace::Oklch => {
            lightness_missing && chroma_missing
        }
        NativeColorSpace::Lab | NativeColorSpace::Oklab => sm[0] && sm[1] && sm[2],
        _ => false,
    };
    if src_lc_both_missing && dst == NativeColorSpace::Hwb {
        dm[1] = true;
        dm[2] = true;
    }

    dm
}

/// Parsed CSS Color Level 4 / 5 / 6 value preserving wide-gamut fidelity and dynamic functions.
#[derive(Debug, Clone, PartialEq)]
pub enum CssColor {
    /// Resolved legacy sRGB color.
    Srgb(Rgba),
    /// Wide-gamut color stored in its predefined space.
    Space {
        /// Predefined color space.
        space: PredefinedColorSpace,
        /// Three color components (unclamped).
        channels: [f64; 3],
        /// Alpha (`0.0..=1.0`).
        alpha: f64,
    },
    /// Full-fidelity authored color in any CSS Color 4 space with per-channel `none` flags.
    Authored(DetailedColor),
    /// `currentcolor` keyword.
    CurrentColor,
    /// `light-dark(<light>, <dark>)` (CSS Color Level 5 §5).
    LightDark {
        /// Color used in light color-scheme.
        light: Box<Self>,
        /// Color used in dark color-scheme.
        dark: Box<Self>,
    },
    /// `color-mix([in <space> [<hue> hue]?,]? [<color> && <percentage>?]#)` (CSS Color Level 5 §3).
    ColorMix {
        /// Interpolation color space.
        space: InterpolationColorSpace,
        /// Hue interpolation method (only meaningful for polar spaces).
        hue_method: HueInterpolationMethod,
        /// One or more `<color> && <percentage>?` items.
        items: Vec<(Self, Option<f64>)>,
    },
    /// `contrast-color(<color>)` (CSS Color Level 5 §6).
    ContrastColor {
        /// Base color the contrast is computed against.
        base: Box<Self>,
    },
    /// `color-layers([<blend-mode>,]? <color>#)` (CSS Color Level 6 §3).
    ColorLayers {
        /// Blend mode applied as each upper layer is placed over the stack beneath it.
        blend: crate::color_layers::LayerBlend,
        /// Colors from top to bottom.
        layers: Vec<Self>,
    },
    /// Relative color `rgb(from <origin> ...)`, `hsl(from ...)`, ..., or
    /// `color(from <origin> <space> ...)` (CSS Color Level 5 §4).
    Relative {
        /// Target space the origin is converted to before substitution.
        space: RelativeSpace,
        /// Origin color (`currentcolor`, a named color, or any nested color).
        origin: Box<Self>,
        /// Three overridden channels in the target space's component order.
        channels: [RelativeChannel; 3],
        /// Alpha override (`Origin` keeps the origin's alpha).
        alpha: RelativeAlpha,
    },
    /// `alpha(from <origin> / <alpha>)` (CSS Color Level 5 §4.2).
    AlphaFrom {
        /// Origin color whose color space and channels are preserved.
        origin: Box<Self>,
        /// Overridden alpha component.
        alpha: RelativeAlpha,
    },
}

/// Target space of a relative color: one origin conversion per function family.
///
/// Spec: W3C CSS Color Module Level 5 §4 (relative colors) & Level 4 §10.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelativeSpace {
    /// `rgb(from ... r g b)`.
    Rgb,
    /// `hsl(from ... h s l)`.
    Hsl,
    /// `hwb(from ... h w b)`.
    Hwb,
    /// `lab(from ... l a b)`.
    Lab,
    /// `lch(from ... l c h)`.
    Lch,
    /// `oklab(from ... l a b)`.
    Oklab,
    /// `oklch(from ... l c h)`.
    Oklch,
    /// `color(from ... <space> ...)` in any predefined space.
    Color(PredefinedColorSpace),
}

impl RelativeSpace {
    const fn to_native(self) -> NativeColorSpace {
        match self {
            Self::Rgb => NativeColorSpace::Srgb,
            Self::Hsl => NativeColorSpace::Hsl,
            Self::Hwb => NativeColorSpace::Hwb,
            Self::Lab => NativeColorSpace::Lab,
            Self::Lch => NativeColorSpace::Lch,
            Self::Oklab => NativeColorSpace::Oklab,
            Self::Oklch => NativeColorSpace::Oklch,
            Self::Color(sp) => NativeColorSpace::Predefined(sp),
        }
    }

    /// Allowed channel variable identifiers inside math expressions for this relative color space.
    #[must_use]
    pub const fn allowed_channel_vars(self) -> &'static [&'static str] {
        match self {
            Self::Hsl => &["h", "s", "l", "alpha"],
            Self::Hwb => &["h", "w", "b", "alpha"],
            Self::Lab | Self::Oklab => &["l", "a", "b", "alpha"],
            Self::Lch | Self::Oklch => &["l", "c", "h", "alpha"],
            Self::Color(PredefinedColorSpace::XyzD50 | PredefinedColorSpace::XyzD65) => {
                &["x", "y", "z", "alpha"]
            }
            Self::Rgb | Self::Color(_) => &["r", "g", "b", "alpha"],
        }
    }
}

/// A channel reference inside a relative color.
///
/// Spec: W3C CSS Color Module Level 5 §4.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelativeComponent {
    /// Red (`rgb()`, `color()` RGB spaces).
    R,
    /// Green (`rgb()`, `color()` RGB spaces).
    G,
    /// Blue (`rgb()`, `color()` RGB spaces).
    B,
    /// Hue (`hsl()`, `hwb()`, `lch()`, `oklch()`).
    H,
    /// Saturation (`hsl()`).
    S,
    /// Lightness (`hsl()`, `lab()`, `lch()`, `oklab()`, `oklch()`).
    L,
    /// Whiteness (`hwb()`).
    W,
    /// Blackness (`hwb()`).
    Bk,
    /// a-axis (`lab()`, `oklab()`).
    A,
    /// b-axis (`lab()`, `oklab()`).
    Bb,
    /// Chroma (`lch()`, `oklch()`).
    C,
    /// X (`color()` XYZ spaces).
    X,
    /// Y (`color()` XYZ spaces).
    Y,
    /// Z (`color()` XYZ spaces).
    Z,
    /// Alpha (`alpha` in any relative function).
    Alpha,
}

impl RelativeComponent {
    /// Parses a relative-color channel identifier.
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "r" => Some(Self::R),
            "g" => Some(Self::G),
            "b" => Some(Self::B),
            "h" => Some(Self::H),
            "s" => Some(Self::S),
            "l" => Some(Self::L),
            "w" => Some(Self::W),
            "a" => Some(Self::A),
            "c" => Some(Self::C),
            "x" => Some(Self::X),
            "y" => Some(Self::Y),
            "z" => Some(Self::Z),
            "alpha" => Some(Self::Alpha),
            _ => None,
        }
    }

    /// Whether this component is a legal channel reference in `space`.
    #[must_use]
    pub const fn is_legal_in(self, space: RelativeSpace) -> bool {
        match space {
            RelativeSpace::Rgb => matches!(self, Self::R | Self::G | Self::B | Self::Alpha),
            RelativeSpace::Hsl => matches!(self, Self::H | Self::S | Self::L | Self::Alpha),
            RelativeSpace::Hwb => {
                matches!(self, Self::H | Self::W | Self::Bk | Self::B | Self::Alpha)
            }
            RelativeSpace::Lab | RelativeSpace::Oklab => {
                matches!(self, Self::L | Self::A | Self::B | Self::Bb | Self::Alpha)
            }
            RelativeSpace::Lch | RelativeSpace::Oklch => {
                matches!(self, Self::L | Self::C | Self::H | Self::Alpha)
            }
            RelativeSpace::Color(PredefinedColorSpace::XyzD50 | PredefinedColorSpace::XyzD65) => {
                matches!(self, Self::X | Self::Y | Self::Z | Self::Alpha)
            }
            RelativeSpace::Color(_) => {
                matches!(self, Self::R | Self::G | Self::B | Self::Alpha)
            }
        }
    }
}

/// One channel of a relative color: an origin-component reference, a literal value,
/// a CSS Values 4 math expression referencing origin channels, or `none`.
///
/// Spec: W3C CSS Color Module Level 5 §4.
#[derive(Debug, Clone, PartialEq)]
pub enum RelativeChannel {
    /// Origin component reference (`r`, `h`, ...).
    Component(RelativeComponent),
    /// Literal `<number>`.
    Number(f64),
    /// Literal `<percentage>` (stored as written, e.g. `50` for `50%`).
    Percentage(f64),
    /// Literal `<angle>` in degrees.
    Angle(f64),
    /// CSS Values 4 math expression (`calc()`, `sin()`, `sign()`, ...) using channel keywords.
    Calc(Box<CalcExpr>),
    /// `none` keyword.
    None,
}

/// Alpha of a relative color or `alpha(from <origin> / <alpha>)`.
///
/// Spec: W3C CSS Color Module Level 5 §4.
#[derive(Debug, Clone, PartialEq)]
pub enum RelativeAlpha {
    /// Keep the origin color's alpha (no `/ <alpha>` present).
    Origin,
    /// Literal `<number>` alpha.
    Number(f64),
    /// Literal `<percentage>` alpha (stored as written, e.g. `50` for `50%`).
    Percentage(f64),
    /// Origin channel or `alpha` reference (`r`, `g`, `l`, `alpha`, ...).
    Channel(RelativeComponent),
    /// CSS Values 4 math expression referencing origin channel keywords / `alpha`.
    Calc(Box<CalcExpr>),
    /// `none` keyword.
    None,
}

impl CssColor {
    /// Whether this color (or any nested color) references `currentcolor`.
    #[must_use]
    pub fn uses_currentcolor(&self) -> bool {
        match self {
            Self::Srgb(_) | Self::Space { .. } | Self::Authored(_) => false,
            Self::CurrentColor => true,
            Self::LightDark { light, dark } => {
                light.uses_currentcolor() || dark.uses_currentcolor()
            }
            Self::ColorMix { items, .. } => items.iter().any(|(c, _)| c.uses_currentcolor()),
            Self::ColorLayers { layers, .. } => layers.iter().any(Self::uses_currentcolor),
            Self::ContrastColor { base } => base.uses_currentcolor(),
            Self::Relative { origin, .. } | Self::AlphaFrom { origin, .. } => {
                origin.uses_currentcolor()
            }
        }
    }

    /// Whether resolving this color depends on the element's `color-scheme` (`light-dark()`).
    #[must_use]
    pub fn uses_light_dark(&self) -> bool {
        match self {
            Self::Srgb(_) | Self::Space { .. } | Self::Authored(_) | Self::CurrentColor => false,
            Self::LightDark { .. } => true,
            Self::ColorMix { items, .. } => items.iter().any(|(c, _)| c.uses_light_dark()),
            Self::ColorLayers { layers, .. } => layers.iter().any(Self::uses_light_dark),
            Self::ContrastColor { base } => base.uses_light_dark(),
            Self::Relative { origin, .. } | Self::AlphaFrom { origin, .. } => {
                origin.uses_light_dark()
            }
        }
    }

    /// Evaluates this color into a [`DetailedColor`] preserving its native color space and `none` flags.
    #[must_use]
    pub fn eval_detailed(&self, current_color: Rgba, is_dark: bool) -> DetailedColor {
        self.eval_detailed_with_context(current_color, is_dark, &ValueContext::default())
    }

    /// Evaluates this color into a [`DetailedColor`] against an element [`ValueContext`].
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn eval_detailed_with_context(
        &self,
        current_color: Rgba,
        is_dark: bool,
        ctx: &ValueContext,
    ) -> DetailedColor {
        match self {
            Self::Srgb(rgba) => DetailedColor::from_rgba_legacy(*rgba),
            Self::Space {
                space,
                channels,
                alpha,
            } => DetailedColor {
                space: NativeColorSpace::Predefined(*space),
                channels: *channels,
                missing: [false, false, false],
                alpha: Some(*alpha),
                legacy_srgb: false,
            },
            Self::Authored(d) => *d,
            Self::CurrentColor => DetailedColor::from_rgba_legacy(current_color),
            Self::LightDark { light, dark } => {
                if is_dark {
                    dark.eval_detailed_with_context(current_color, is_dark, ctx)
                } else {
                    light.eval_detailed_with_context(current_color, is_dark, ctx)
                }
            }
            Self::ColorMix {
                space,
                hue_method,
                items,
            } => {
                let resolved: Vec<(DetailedColor, Option<f64>)> = items
                    .iter()
                    .map(|(c, p)| {
                        (
                            c.eval_detailed_with_context(current_color, is_dark, ctx),
                            *p,
                        )
                    })
                    .collect();
                mix_variadic_in_space(*space, *hue_method, &resolved)
            }
            Self::ContrastColor { base } => {
                let resolved = base.resolve_with_context(current_color, is_dark, ctx);
                let winner = contrast_srgb(resolved);
                DetailedColor::from_rgba_legacy(winner)
            }
            Self::ColorLayers { blend, layers } => {
                let resolved =
                    crate::color_layers::composite_layers(*blend, layers, current_color, is_dark);
                DetailedColor::from_rgba_legacy(resolved)
            }
            Self::AlphaFrom { origin, alpha } => {
                let mut orig = origin.eval_detailed_with_context(current_color, is_dark, ctx);
                // Spec: CSS Color 5 §4.2 — legacy sRGB origins (`red`, `hsl(...)`, `hwb(...)`)
                // upgrade to modern `color(srgb ...)` unless they carry missing components in hsl/hwb.
                if orig.legacy_srgb {
                    match orig.space {
                        NativeColorSpace::Hsl | NativeColorSpace::Hwb
                            if orig.missing == [false, false, false] =>
                        {
                            orig = orig.convert_to(NativeColorSpace::Srgb);
                        }
                        _ => {
                            orig.legacy_srgb = false;
                        }
                    }
                }
                let origin_alpha_num = orig.alpha.unwrap_or(0.0);
                let new_alpha = match alpha {
                    RelativeAlpha::Origin | RelativeAlpha::Channel(RelativeComponent::Alpha) => {
                        orig.alpha
                    }
                    RelativeAlpha::Channel(_) => Some(0.0),
                    RelativeAlpha::Number(v) => Some(censor_nan(*v).clamp(0.0, 1.0)),
                    RelativeAlpha::Percentage(p) => Some((censor_nan(*p) / 100.0).clamp(0.0, 1.0)),
                    RelativeAlpha::Calc(expr) => {
                        let vars = |name: &str| {
                            if name == "alpha" {
                                origin_alpha_num
                            } else {
                                0.0
                            }
                        };
                        let raw = expr
                            .resolve_number_with(ctx, &vars)
                            .or_else(|| expr.resolve_percentage_with(ctx, &vars).map(|p| p / 100.0))
                            .unwrap_or(0.0);
                        Some(censor_nan(raw).clamp(0.0, 1.0))
                    }
                    RelativeAlpha::None => None,
                };
                orig.alpha = new_alpha;
                orig.legacy_srgb = false;
                orig
            }
            Self::Relative {
                space,
                origin,
                channels,
                alpha,
            } => eval_relative_color(*space, origin, channels, alpha, current_color, is_dark, ctx),
        }
    }

    /// Resolves this color to XYZ-D65 + alpha for exact wide-gamut interpolation.
    #[must_use]
    pub fn to_xyz_d65(&self, current_color: Rgba, is_dark: bool) -> ([f64; 3], f64) {
        let d = self.eval_detailed(current_color, is_dark);
        (d.to_xyz_d65_raw(), d.alpha.unwrap_or(0.0))
    }

    /// Resolves this CSS color to a used sRGB [`Rgba`].
    #[must_use]
    pub fn resolve(&self, current_color: Rgba, is_dark: bool) -> Rgba {
        self.resolve_with_context(current_color, is_dark, &ValueContext::default())
    }

    /// Resolves this CSS color to a used sRGB [`Rgba`] against `ctx`.
    #[must_use]
    pub fn resolve_with_context(
        &self,
        current_color: Rgba,
        is_dark: bool,
        ctx: &ValueContext,
    ) -> Rgba {
        match self {
            Self::Srgb(rgba) if in_srgb_gamut(*rgba) => quantize_legacy_rgba(*rgba),
            Self::CurrentColor => current_color.clamp(),
            Self::ContrastColor { base } => {
                contrast_srgb(base.resolve_with_context(current_color, is_dark, ctx))
            }
            Self::LightDark { light, dark } => {
                if is_dark {
                    dark.resolve_with_context(current_color, is_dark, ctx)
                } else {
                    light.resolve_with_context(current_color, is_dark, ctx)
                }
            }
            Self::ColorLayers { blend, layers } => {
                crate::color_layers::composite_layers(*blend, layers, current_color, is_dark)
            }
            _ => {
                let d = self.eval_detailed_with_context(current_color, is_dark, ctx);
                let alpha = f64_to_f32(d.alpha.unwrap_or(0.0).clamp(0.0, 1.0));
                if d.legacy_srgb {
                    let srgb = d.to_srgb_channels_direct();
                    let raw = Rgba::new(
                        f64_to_f32(srgb[0]),
                        f64_to_f32(srgb[1]),
                        f64_to_f32(srgb[2]),
                        alpha,
                    );
                    if in_srgb_gamut(raw) {
                        return quantize_legacy_rgba(raw);
                    }
                }
                let xyz = d.to_xyz_d65_raw();
                let [l, _, _] = xyz_d65_to_oklab(xyz);
                if l <= 1e-6 {
                    return Rgba::new(0.0, 0.0, 0.0, alpha);
                }
                if l >= 1.0 - 1e-6 {
                    return Rgba::new(1.0, 1.0, 1.0, alpha);
                }
                let lin = xyz_d65_to_linear_srgb(xyz);
                Rgba::new(
                    f64_to_f32(linear_to_srgb(lin[0])),
                    f64_to_f32(linear_to_srgb(lin[1])),
                    f64_to_f32(linear_to_srgb(lin[2])),
                    alpha,
                )
                .clamp()
            }
        }
    }

    /// Resolves this CSS color into an 8-bit sRGB `[r, g, b, a]` pixel using
    /// perceptual Oklch chroma gamut mapping (CSS Color Level 4 §13.2).
    #[must_use]
    pub fn resolve_gamut_mapped_srgb(&self, current_color: Rgba, is_dark: bool) -> [u8; 4] {
        if let Self::Srgb(rgba) = self
            && in_srgb_gamut(*rgba)
        {
            return rgba.clamp().to_u8_rgba();
        }
        let (xyz, alpha) = self.to_xyz_d65(current_color, is_dark);
        gamut_map_xyz_to_u8(xyz, alpha, PredefinedColorSpace::Srgb)
    }

    /// Resolves this CSS color into an 8-bit Display P3 `[r, g, b, a]` pixel using
    /// perceptual Oklch chroma gamut mapping (CSS Color Level 4 §13.2).
    #[must_use]
    pub fn resolve_gamut_mapped_display_p3(&self, current_color: Rgba, is_dark: bool) -> [u8; 4] {
        let d = self.eval_detailed(current_color, is_dark);
        if d.space == NativeColorSpace::Predefined(PredefinedColorSpace::DisplayP3) {
            let c = d.effective_channels();
            if c.iter().all(|v| (-1e-5..=1.0 + 1e-5).contains(v)) {
                return [
                    float_to_u8(f64_to_f32(c[0])),
                    float_to_u8(f64_to_f32(c[1])),
                    float_to_u8(f64_to_f32(c[2])),
                    float_to_u8(f64_to_f32(d.alpha.unwrap_or(0.0))),
                ];
            }
        }
        let xyz = d.to_xyz_d65_raw();
        gamut_map_xyz_to_u8(xyz, d.alpha.unwrap_or(0.0), PredefinedColorSpace::DisplayP3)
    }
}

fn quantize_legacy_rgba(rgba: Rgba) -> Rgba {
    let clamped = rgba.clamp();
    Rgba::new(
        quantize_srgb_channel(clamped.r),
        quantize_srgb_channel(clamped.g),
        quantize_srgb_channel(clamped.b),
        clamped.a,
    )
}

/// Converts an 8-bit pixel between `srgb` and `display-p3` using perceptual gamut mapping.
#[must_use]
pub fn convert_pixel_color_space(
    rgba: [u8; 4],
    from: PredefinedColorSpace,
    to: PredefinedColorSpace,
) -> [u8; 4] {
    if from == to {
        return rgba;
    }
    let channels = [
        f64::from(rgba[0]) / 255.0,
        f64::from(rgba[1]) / 255.0,
        f64::from(rgba[2]) / 255.0,
    ];
    let alpha = f64::from(rgba[3]) / 255.0;
    let xyz = space_to_xyz_d65(from, channels);
    gamut_map_xyz_to_u8(xyz, alpha, to)
}

fn gamut_map_xyz_to_u8(xyz: [f64; 3], alpha: f64, target: PredefinedColorSpace) -> [u8; 4] {
    let a_u8 = float_to_u8(f64_to_f32(alpha.clamp(0.0, 1.0)));
    let direct = xyz_d65_to_space(target, xyz);
    if direct.iter().all(|c| (-1e-6..=1.0 + 1e-6).contains(c)) {
        return [
            float_to_u8(f64_to_f32(direct[0])),
            float_to_u8(f64_to_f32(direct[1])),
            float_to_u8(f64_to_f32(direct[2])),
            a_u8,
        ];
    }
    let [l, ok_a, ok_b] = xyz_d65_to_oklab(xyz);
    if l <= 0.0 {
        return [0, 0, 0, a_u8];
    }
    if l >= 1.0 {
        return [255, 255, 255, a_u8];
    }
    let chroma = ok_a.hypot(ok_b);
    let cos_h = if chroma > 1e-12 { ok_a / chroma } else { 1.0 };
    let sin_h = if chroma > 1e-12 { ok_b / chroma } else { 0.0 };
    let mut lo = 0.0_f64;
    let mut hi = chroma;
    for _ in 0..32 {
        let mid = f64::midpoint(lo, hi);
        let cand_xyz = oklab_to_xyz_d65([l, mid * cos_h, mid * sin_h]);
        let cand_rgb = xyz_d65_to_space(target, cand_xyz);
        if cand_rgb.iter().all(|v| (0.0..=1.0).contains(v)) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let mapped_xyz = oklab_to_xyz_d65([l, lo * cos_h, lo * sin_h]);
    let mapped = xyz_d65_to_space(target, mapped_xyz);
    [
        float_to_u8(f64_to_f32(mapped[0])),
        float_to_u8(f64_to_f32(mapped[1])),
        float_to_u8(f64_to_f32(mapped[2])),
        a_u8,
    ]
}

/// Errors produced when parsing a CSS color.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColorParseError {
    /// Empty or unexpected syntax.
    InvalidSyntax,
    /// Unknown color keyword or function name.
    UnknownColor,
    /// Invalid hex digit count or character.
    InvalidHex,
    /// Invalid color space in `color()` or `color-mix()`.
    InvalidColorSpace,
    /// Invalid percentage sum or out-of-range percentage in `color-mix()`.
    InvalidMixPercentage,
}

impl fmt::Display for ColorParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSyntax => f.write_str("invalid CSS color syntax"),
            Self::UnknownColor => f.write_str("unknown CSS color"),
            Self::InvalidHex => f.write_str("invalid CSS hex color"),
            Self::InvalidColorSpace => f.write_str("invalid CSS color space"),
            Self::InvalidMixPercentage => f.write_str("invalid color-mix() percentage"),
        }
    }
}

impl std::error::Error for ColorParseError {}

/// Parses a CSS Color Level 4/5 expression from a string.
///
/// # Errors
/// Returns [`ColorParseError`] if `input` is not a valid CSS color.
pub fn parse_color(input: &str) -> Result<CssColor, ColorParseError> {
    let values = parse_component_values_str(input);
    parse_color_from_values(&values)
}

/// Parses a CSS Color Level 4/5 expression from component values.
///
/// Spec: W3C CSS Color Module Level 4 §4–§10 & Level 5 §3–§6.
///
/// # Errors
/// Returns [`ColorParseError`] if the component values do not form a valid CSS color.
pub fn parse_color_from_values(values: &[ComponentValue]) -> Result<CssColor, ColorParseError> {
    parse_color_from_values_with_context(values, &ValueContext::default())
}

/// Parses a CSS Color Level 4/5 expression resolving non-relative math expressions against `ctx`.
///
/// # Errors
/// Returns [`ColorParseError`] if the component values do not form a valid CSS color.
pub fn parse_color_from_values_with_context(
    values: &[ComponentValue],
    ctx: &ValueContext,
) -> Result<CssColor, ColorParseError> {
    let trimmed = trim_whitespace_slice(values);
    match trimmed {
        [ComponentValue::PreservedToken(Token::Hash { value, .. })] => {
            parse_hex_color(value).map(CssColor::Srgb)
        }
        [ComponentValue::PreservedToken(Token::Ident(name))] => {
            let lower = name.to_ascii_lowercase();
            if lower == "transparent" {
                return Ok(CssColor::Srgb(Rgba::TRANSPARENT));
            }
            if lower == "currentcolor" {
                return Ok(CssColor::CurrentColor);
            }
            if let Some(system) = lookup_system_color(&lower) {
                return Ok(CssColor::Srgb(system));
            }
            if let Some(target) = deprecated_system_alias(&lower)
                && let Some(system) = lookup_system_color(target)
            {
                return Ok(CssColor::Srgb(system));
            }
            lookup_named_color(&lower)
                .map(CssColor::Srgb)
                .ok_or(ColorParseError::UnknownColor)
        }
        [ComponentValue::Function { name, value }] => parse_color_function(name, value, ctx),
        _ => Err(ColorParseError::InvalidSyntax),
    }
}

fn parse_hex_color(hex: &str) -> Result<Rgba, ColorParseError> {
    let bytes = hex.as_bytes();
    let hex_val = |b: u8| -> Result<u8, ColorParseError> {
        match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            b'A'..=b'F' => Ok(b - b'A' + 10),
            _ => Err(ColorParseError::InvalidHex),
        }
    };
    let pair =
        |hi: u8, lo: u8| -> Result<u8, ColorParseError> { Ok((hex_val(hi)? << 4) | hex_val(lo)?) };
    match bytes.len() {
        3 => {
            let r = hex_val(bytes[0])?;
            let g = hex_val(bytes[1])?;
            let b = hex_val(bytes[2])?;
            Ok(Rgba::from_u8((r << 4) | r, (g << 4) | g, (b << 4) | b, 255))
        }
        4 => {
            let r = hex_val(bytes[0])?;
            let g = hex_val(bytes[1])?;
            let b = hex_val(bytes[2])?;
            let a = hex_val(bytes[3])?;
            Ok(Rgba::from_u8(
                (r << 4) | r,
                (g << 4) | g,
                (b << 4) | b,
                (a << 4) | a,
            ))
        }
        6 => Ok(Rgba::from_u8(
            pair(bytes[0], bytes[1])?,
            pair(bytes[2], bytes[3])?,
            pair(bytes[4], bytes[5])?,
            255,
        )),
        8 => Ok(Rgba::from_u8(
            pair(bytes[0], bytes[1])?,
            pair(bytes[2], bytes[3])?,
            pair(bytes[4], bytes[5])?,
            pair(bytes[6], bytes[7])?,
        )),
        _ => Err(ColorParseError::InvalidHex),
    }
}

fn parse_color_function(
    name: &str,
    args: &[ComponentValue],
    ctx: &ValueContext,
) -> Result<CssColor, ColorParseError> {
    match name.to_ascii_lowercase().as_str() {
        "rgb" | "rgba" => parse_rgb_fn(args, ctx),
        "hsl" | "hsla" => parse_hsl_fn(args, ctx),
        "hwb" => parse_hwb_fn(args, ctx),
        "lab" => parse_lab_fn(args, ctx),
        "lch" => parse_lch_fn(args, ctx),
        "oklab" => parse_oklab_fn(args, ctx),
        "oklch" => parse_oklch_fn(args, ctx),
        "color" => parse_color_space_fn(args, ctx),
        "alpha" => parse_alpha_fn(args, ctx),
        "color-mix" => parse_color_mix_fn(args, ctx),
        "color-layers" => crate::color_layers::parse_color_layers(args),
        "light-dark" => parse_light_dark_fn(args, ctx),
        "contrast-color" => parse_contrast_color_fn(args, ctx),
        _ => Err(ColorParseError::UnknownColor),
    }
}

fn is_from_keyword(cv: &ComponentValue) -> bool {
    matches!(cv, ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("from"))
}

/// Spec: W3C CSS Color Module Level 5 §4.2 (`alpha(from <origin> / <alpha>)`).
fn parse_alpha_fn(
    args: &[ComponentValue],
    ctx: &ValueContext,
) -> Result<CssColor, ColorParseError> {
    if has_top_level_comma(args) {
        return Err(ColorParseError::InvalidSyntax);
    }
    let (channels, alpha_cv) = split_space_slash_args(args)?;
    if channels.len() != 2 || !is_from_keyword(channels[0]) {
        return Err(ColorParseError::InvalidSyntax);
    }
    let Some(acv) = alpha_cv else {
        return Err(ColorParseError::InvalidSyntax);
    };
    let origin = parse_color_from_values_with_context(std::slice::from_ref(channels[1]), ctx)?;
    let alpha = parse_alpha_only_relative_arg(acv)?;
    Ok(CssColor::AlphaFrom {
        origin: Box::new(origin),
        alpha,
    })
}

fn parse_alpha_only_relative_arg(cv: &ComponentValue) -> Result<RelativeAlpha, ColorParseError> {
    match cv {
        ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("none") => {
            Ok(RelativeAlpha::None)
        }
        ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("alpha") => {
            Ok(RelativeAlpha::Channel(RelativeComponent::Alpha))
        }
        ComponentValue::PreservedToken(Token::Number { value, .. }) => {
            Ok(RelativeAlpha::Number(*value))
        }
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
            Ok(RelativeAlpha::Percentage(*value))
        }
        ComponentValue::Function { name, value } => {
            let expr = CalcExpr::parse_function_with_vars(name, value, &["alpha"])
                .map_err(|_| ColorParseError::InvalidSyntax)?;
            match expr
                .calc_type()
                .map_err(|_| ColorParseError::InvalidSyntax)?
            {
                crate::values::CalcType::Number | crate::values::CalcType::Percentage => {
                    Ok(RelativeAlpha::Calc(Box::new(expr)))
                }
                _ => Err(ColorParseError::InvalidSyntax),
            }
        }
        _ => Err(ColorParseError::InvalidSyntax),
    }
}

/// Parses one relative-color channel: an origin-component reference, a literal,
/// a CSS Values 4 math expression referencing allowed channel keywords, or `none`.
fn parse_relative_channel(
    cv: &ComponentValue,
    space: RelativeSpace,
    index: usize,
) -> Result<RelativeChannel, ColorParseError> {
    let is_hue_position = matches!(
        (space, index),
        (RelativeSpace::Hsl | RelativeSpace::Hwb, 0)
            | (RelativeSpace::Lch | RelativeSpace::Oklch, 2)
    );
    match cv {
        ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("none") => {
            Ok(RelativeChannel::None)
        }
        ComponentValue::PreservedToken(Token::Ident(s)) => {
            let component =
                RelativeComponent::from_ident(s).ok_or(ColorParseError::InvalidSyntax)?;
            if !component.is_legal_in(space) {
                return Err(ColorParseError::InvalidSyntax);
            }
            Ok(RelativeChannel::Component(component))
        }
        ComponentValue::PreservedToken(Token::Number { value, .. }) => {
            Ok(RelativeChannel::Number(*value))
        }
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
            if is_hue_position {
                return Err(ColorParseError::InvalidSyntax);
            }
            Ok(RelativeChannel::Percentage(*value))
        }
        ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) => {
            if !is_hue_position {
                return Err(ColorParseError::InvalidSyntax);
            }
            let angle_unit = AngleUnit::from_ident(unit).ok_or(ColorParseError::InvalidSyntax)?;
            Ok(RelativeChannel::Angle(
                crate::values::Angle {
                    value: *value,
                    unit: angle_unit,
                }
                .to_degrees(),
            ))
        }
        ComponentValue::Function { name, value } => {
            let expr =
                CalcExpr::parse_function_with_vars(name, value, space.allowed_channel_vars())
                    .map_err(|_| ColorParseError::InvalidSyntax)?;
            let ty = expr
                .calc_type()
                .map_err(|_| ColorParseError::InvalidSyntax)?;
            let valid_ty = if is_hue_position {
                matches!(
                    ty,
                    crate::values::CalcType::Number | crate::values::CalcType::Angle
                )
            } else {
                matches!(
                    ty,
                    crate::values::CalcType::Number | crate::values::CalcType::Percentage
                )
            };
            if !valid_ty {
                return Err(ColorParseError::InvalidSyntax);
            }
            Ok(RelativeChannel::Calc(Box::new(expr)))
        }
        _ => Err(ColorParseError::InvalidSyntax),
    }
}

/// Parses the `/ <alpha>` of a relative color (absent keeps the origin's alpha).
fn parse_relative_alpha(
    alpha: Option<&ComponentValue>,
    space: RelativeSpace,
) -> Result<RelativeAlpha, ColorParseError> {
    match alpha {
        None => Ok(RelativeAlpha::Origin),
        Some(ComponentValue::PreservedToken(Token::Ident(s))) if s.eq_ignore_ascii_case("none") => {
            Ok(RelativeAlpha::None)
        }
        Some(ComponentValue::PreservedToken(Token::Ident(s))) => {
            let comp = RelativeComponent::from_ident(s).ok_or(ColorParseError::InvalidSyntax)?;
            if !comp.is_legal_in(space) {
                return Err(ColorParseError::InvalidSyntax);
            }
            Ok(RelativeAlpha::Channel(comp))
        }
        Some(ComponentValue::PreservedToken(Token::Number { value, .. })) => {
            Ok(RelativeAlpha::Number(*value))
        }
        Some(ComponentValue::PreservedToken(Token::Percentage { value, .. })) => {
            Ok(RelativeAlpha::Percentage(*value))
        }
        Some(ComponentValue::Function { name, value }) => {
            let expr =
                CalcExpr::parse_function_with_vars(name, value, space.allowed_channel_vars())
                    .map_err(|_| ColorParseError::InvalidSyntax)?;
            match expr
                .calc_type()
                .map_err(|_| ColorParseError::InvalidSyntax)?
            {
                crate::values::CalcType::Number | crate::values::CalcType::Percentage => {
                    Ok(RelativeAlpha::Calc(Box::new(expr)))
                }
                _ => Err(ColorParseError::InvalidSyntax),
            }
        }
        Some(_) => Err(ColorParseError::InvalidSyntax),
    }
}

fn try_parse_relative(
    args: &[ComponentValue],
    space: RelativeSpace,
    ctx: &ValueContext,
) -> Result<Option<CssColor>, ColorParseError> {
    if has_top_level_comma(args) {
        return Ok(None);
    }
    let (channels, alpha_cv) = split_space_slash_args(args)?;
    if channels.is_empty() || !is_from_keyword(channels[0]) {
        return Ok(None);
    }
    if channels.len() != 5 {
        return Err(ColorParseError::InvalidSyntax);
    }
    let origin = parse_color_from_values_with_context(std::slice::from_ref(channels[1]), ctx)?;
    let mut out = [const { RelativeChannel::None }; 3];
    for (index, cv) in channels[2..5].iter().enumerate() {
        out[index] = parse_relative_channel(cv, space, index)?;
    }
    Ok(Some(CssColor::Relative {
        space,
        origin: Box::new(origin),
        channels: out,
        alpha: parse_relative_alpha(alpha_cv, space)?,
    }))
}

fn parse_contrast_color_fn(
    args: &[ComponentValue],
    ctx: &ValueContext,
) -> Result<CssColor, ColorParseError> {
    let trimmed = trim_whitespace_slice(args);
    let [single] = trimmed else {
        return Err(ColorParseError::InvalidSyntax);
    };
    let base = parse_color_from_values_with_context(std::slice::from_ref(single), ctx)?;
    Ok(CssColor::ContrastColor {
        base: Box::new(base),
    })
}

pub(crate) fn split_space_slash_args(
    args: &[ComponentValue],
) -> Result<(Vec<&ComponentValue>, Option<&ComponentValue>), ColorParseError> {
    let mut channels = Vec::new();
    let mut alpha = None;
    let mut seen_slash = false;
    for cv in args {
        match cv {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Delim('/')) => {
                if seen_slash {
                    return Err(ColorParseError::InvalidSyntax);
                }
                seen_slash = true;
            }
            ComponentValue::PreservedToken(Token::Comma) => {
                return Err(ColorParseError::InvalidSyntax);
            }
            other => {
                if seen_slash {
                    if alpha.is_some() {
                        return Err(ColorParseError::InvalidSyntax);
                    }
                    alpha = Some(other);
                } else {
                    channels.push(other);
                }
            }
        }
    }
    if seen_slash && alpha.is_none() {
        return Err(ColorParseError::InvalidSyntax);
    }
    Ok((channels, alpha))
}

pub(crate) fn has_top_level_comma(args: &[ComponentValue]) -> bool {
    args.iter()
        .any(|cv| matches!(cv, ComponentValue::PreservedToken(Token::Comma)))
}

pub(crate) fn extract_single_cv(
    slice: &[ComponentValue],
) -> Result<&ComponentValue, ColorParseError> {
    let trimmed = trim_whitespace_slice(slice);
    let [single] = trimmed else {
        return Err(ColorParseError::InvalidSyntax);
    };
    Ok(single)
}

fn parse_alpha_opt(
    cv: Option<&ComponentValue>,
    allow_none: bool,
    ctx: &ValueContext,
) -> Result<Option<f64>, ColorParseError> {
    let Some(cv) = cv else {
        return Ok(Some(1.0));
    };
    match cv {
        ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("none") => {
            if allow_none {
                Ok(None)
            } else {
                Err(ColorParseError::InvalidSyntax)
            }
        }
        ComponentValue::PreservedToken(Token::Number { value, .. }) => {
            Ok(Some(censor_nan(*value).clamp(0.0, 1.0)))
        }
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
            Ok(Some((censor_nan(*value) / 100.0).clamp(0.0, 1.0)))
        }
        ComponentValue::Function { name, value } => {
            let expr = CalcExpr::parse_function(name, value)
                .map_err(|_| ColorParseError::InvalidSyntax)?;
            if let Some(n) = expr.resolve_number_with(ctx, &|_| 0.0) {
                Ok(Some(censor_nan(n).clamp(0.0, 1.0)))
            } else if let Some(p) = expr.resolve_percentage_with(ctx, &|_| 0.0) {
                Ok(Some((censor_nan(p) / 100.0).clamp(0.0, 1.0)))
            } else {
                Err(ColorParseError::InvalidSyntax)
            }
        }
        _ => Err(ColorParseError::InvalidSyntax),
    }
}

/// Parses `<number> | <percentage> | none` (when `allow_none` is true), returning `Ok(None)` for `none`
/// and censoring `NaN` from top-level `calc()` to `0.0` (preserving `±Infinity` for caller clamping).
fn parse_channel_opt(
    cv: &ComponentValue,
    pct_scale: f64,
    allow_none: bool,
    ctx: &ValueContext,
) -> Result<Option<f64>, ColorParseError> {
    match cv {
        ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("none") => {
            if allow_none {
                Ok(None)
            } else {
                Err(ColorParseError::InvalidSyntax)
            }
        }
        ComponentValue::PreservedToken(Token::Number { value, .. }) => Ok(Some(censor_nan(*value))),
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
            Ok(Some((censor_nan(*value) / 100.0) * pct_scale))
        }
        ComponentValue::Function { name, value } => {
            let expr = CalcExpr::parse_function(name, value)
                .map_err(|_| ColorParseError::InvalidSyntax)?;
            if let Some(n) = expr.resolve_number_with(ctx, &|_| 0.0) {
                Ok(Some(censor_nan(n)))
            } else if let Some(p) = expr.resolve_percentage_with(ctx, &|_| 0.0) {
                Ok(Some((censor_nan(p) / 100.0) * pct_scale))
            } else {
                Err(ColorParseError::InvalidSyntax)
            }
        }
        _ => Err(ColorParseError::InvalidSyntax),
    }
}

fn parse_hue_opt(
    cv: &ComponentValue,
    allow_none: bool,
    ctx: &ValueContext,
) -> Result<Option<f64>, ColorParseError> {
    match cv {
        ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("none") => {
            if allow_none {
                Ok(None)
            } else {
                Err(ColorParseError::InvalidSyntax)
            }
        }
        ComponentValue::PreservedToken(Token::Number { value, .. }) => {
            Ok(Some(normalize_hue(*value)))
        }
        ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) => {
            let au = AngleUnit::from_ident(unit).ok_or(ColorParseError::InvalidSyntax)?;
            let deg = crate::values::Angle {
                value: *value,
                unit: au,
            }
            .to_degrees();
            Ok(Some(normalize_hue(deg)))
        }
        ComponentValue::Function { name, value } => {
            let expr = CalcExpr::parse_function(name, value)
                .map_err(|_| ColorParseError::InvalidSyntax)?;
            if let Some(d) = expr.resolve_angle_deg_with(ctx, &|_| 0.0) {
                Ok(Some(normalize_hue(d)))
            } else if let Some(n) = expr.resolve_number_with(ctx, &|_| 0.0) {
                Ok(Some(normalize_hue(n)))
            } else {
                Err(ColorParseError::InvalidSyntax)
            }
        }
        _ => Err(ColorParseError::InvalidSyntax),
    }
}

/// Checks whether a legacy comma-separated `rgb()`/`hsl()` argument has `<percentage>` type
/// (either a `<percentage>` token or a math function with `CalcType::Percentage`).
fn cv_is_percentage_typed(cv: &ComponentValue) -> Result<bool, ColorParseError> {
    match cv {
        ComponentValue::PreservedToken(Token::Percentage { .. }) => Ok(true),
        ComponentValue::PreservedToken(Token::Number { .. }) => Ok(false),
        ComponentValue::Function { name, value } => {
            let expr = CalcExpr::parse_function(name, value)
                .map_err(|_| ColorParseError::InvalidSyntax)?;
            match expr
                .calc_type()
                .map_err(|_| ColorParseError::InvalidSyntax)?
            {
                crate::values::CalcType::Percentage => Ok(true),
                crate::values::CalcType::Number => Ok(false),
                _ => Err(ColorParseError::InvalidSyntax),
            }
        }
        _ => Err(ColorParseError::InvalidSyntax),
    }
}

/// Spec: W3C CSS Color Module Level 4 §5.1 (`rgb()` / `rgba()`).
fn parse_rgb_fn(args: &[ComponentValue], ctx: &ValueContext) -> Result<CssColor, ColorParseError> {
    if let Some(relative) = try_parse_relative(args, RelativeSpace::Rgb, ctx)? {
        return Ok(relative);
    }
    if has_top_level_comma(args) {
        let parts = split_top_level_commas(args);
        if parts.len() != 3 && parts.len() != 4 {
            return Err(ColorParseError::InvalidSyntax);
        }
        let c0 = extract_single_cv(parts[0])?;
        let c1 = extract_single_cv(parts[1])?;
        let c2 = extract_single_cv(parts[2])?;
        let p0 = cv_is_percentage_typed(c0)?;
        let p1 = cv_is_percentage_typed(c1)?;
        let p2 = cv_is_percentage_typed(c2)?;
        if p0 != p1 || p1 != p2 {
            return Err(ColorParseError::InvalidSyntax);
        }
        let r = (parse_channel_opt(c0, 255.0, false, ctx)?.unwrap_or(0.0) / 255.0).clamp(0.0, 1.0);
        let g = (parse_channel_opt(c1, 255.0, false, ctx)?.unwrap_or(0.0) / 255.0).clamp(0.0, 1.0);
        let b = (parse_channel_opt(c2, 255.0, false, ctx)?.unwrap_or(0.0) / 255.0).clamp(0.0, 1.0);
        let a_cv = if parts.len() == 4 {
            Some(extract_single_cv(parts[3])?)
        } else {
            None
        };
        let a = parse_alpha_opt(a_cv, false, ctx)?.unwrap_or(1.0);
        return Ok(CssColor::Srgb(Rgba::new(
            f64_to_f32(r),
            f64_to_f32(g),
            f64_to_f32(b),
            f64_to_f32(a),
        )));
    }

    let (channels, alpha_cv) = split_space_slash_args(args)?;
    if channels.len() != 3 {
        return Err(ColorParseError::InvalidSyntax);
    }
    let r_opt =
        parse_channel_opt(channels[0], 255.0, true, ctx)?.map(|v| (v / 255.0).clamp(0.0, 1.0));
    let g_opt =
        parse_channel_opt(channels[1], 255.0, true, ctx)?.map(|v| (v / 255.0).clamp(0.0, 1.0));
    let b_opt =
        parse_channel_opt(channels[2], 255.0, true, ctx)?.map(|v| (v / 255.0).clamp(0.0, 1.0));
    let alpha = parse_alpha_opt(alpha_cv, true, ctx)?;
    let missing = [r_opt.is_none(), g_opt.is_none(), b_opt.is_none()];
    let has_missing = missing != [false, false, false] || alpha.is_none();
    if !has_missing {
        let a = alpha.unwrap_or(1.0);
        return Ok(CssColor::Srgb(Rgba::new(
            f64_to_f32(r_opt.unwrap_or(0.0)),
            f64_to_f32(g_opt.unwrap_or(0.0)),
            f64_to_f32(b_opt.unwrap_or(0.0)),
            f64_to_f32(a),
        )));
    }
    Ok(CssColor::Authored(DetailedColor {
        space: NativeColorSpace::Srgb,
        channels: [
            r_opt.unwrap_or(0.0),
            g_opt.unwrap_or(0.0),
            b_opt.unwrap_or(0.0),
        ],
        missing,
        alpha,
        legacy_srgb: false,
    }))
}

/// Spec: W3C CSS Color Module Level 4 §7 (`hsl()` / `hsla()`).
fn parse_hsl_fn(args: &[ComponentValue], ctx: &ValueContext) -> Result<CssColor, ColorParseError> {
    if let Some(relative) = try_parse_relative(args, RelativeSpace::Hsl, ctx)? {
        return Ok(relative);
    }
    let (h_opt, s_opt, l_opt, alpha) = if has_top_level_comma(args) {
        let parts = split_top_level_commas(args);
        if parts.len() != 3 && parts.len() != 4 {
            return Err(ColorParseError::InvalidSyntax);
        }
        let h = parse_hue_opt(extract_single_cv(parts[0])?, false, ctx)?;
        let c1 = extract_single_cv(parts[1])?;
        let c2 = extract_single_cv(parts[2])?;
        if !cv_is_percentage_typed(c1)? || !cv_is_percentage_typed(c2)? {
            return Err(ColorParseError::InvalidSyntax);
        }
        let s = parse_channel_opt(c1, 100.0, false, ctx)?.map(|v| v.max(0.0));
        let l = parse_channel_opt(c2, 100.0, false, ctx)?;
        let a_cv = if parts.len() == 4 {
            Some(extract_single_cv(parts[3])?)
        } else {
            None
        };
        let a = parse_alpha_opt(a_cv, false, ctx)?;
        (h, s, l, a)
    } else {
        let (channels, alpha_cv) = split_space_slash_args(args)?;
        if channels.len() != 3 {
            return Err(ColorParseError::InvalidSyntax);
        }
        let h = parse_hue_opt(channels[0], true, ctx)?;
        let s = parse_channel_opt(channels[1], 100.0, true, ctx)?.map(|v| v.max(0.0));
        let l = parse_channel_opt(channels[2], 100.0, true, ctx)?;
        let a = parse_alpha_opt(alpha_cv, true, ctx)?;
        (h, s, l, a)
    };
    let missing = [h_opt.is_none(), s_opt.is_none(), l_opt.is_none()];
    let has_missing = missing != [false, false, false] || alpha.is_none();
    Ok(CssColor::Authored(DetailedColor {
        space: NativeColorSpace::Hsl,
        channels: [
            h_opt.unwrap_or(0.0),
            s_opt.unwrap_or(0.0),
            l_opt.unwrap_or(0.0),
        ],
        missing,
        alpha,
        legacy_srgb: !has_missing,
    }))
}

/// Spec: W3C CSS Color Module Level 4 §8 (`hwb()`).
fn parse_hwb_fn(args: &[ComponentValue], ctx: &ValueContext) -> Result<CssColor, ColorParseError> {
    if let Some(relative) = try_parse_relative(args, RelativeSpace::Hwb, ctx)? {
        return Ok(relative);
    }
    let (channels, alpha_cv) = split_space_slash_args(args)?;
    if channels.len() != 3 {
        return Err(ColorParseError::InvalidSyntax);
    }
    let h_opt = parse_hue_opt(channels[0], true, ctx)?;
    let w_opt = parse_channel_opt(channels[1], 100.0, true, ctx)?;
    let b_opt = parse_channel_opt(channels[2], 100.0, true, ctx)?;
    let alpha = parse_alpha_opt(alpha_cv, true, ctx)?;
    let missing = [h_opt.is_none(), w_opt.is_none(), b_opt.is_none()];
    let has_missing = missing != [false, false, false] || alpha.is_none();
    Ok(CssColor::Authored(DetailedColor {
        space: NativeColorSpace::Hwb,
        channels: [
            h_opt.unwrap_or(0.0),
            w_opt.unwrap_or(0.0),
            b_opt.unwrap_or(0.0),
        ],
        missing,
        alpha,
        legacy_srgb: !has_missing,
    }))
}

/// Spec: W3C CSS Color Module Level 4 §9.1 (`lab()`).
fn parse_lab_fn(args: &[ComponentValue], ctx: &ValueContext) -> Result<CssColor, ColorParseError> {
    if let Some(relative) = try_parse_relative(args, RelativeSpace::Lab, ctx)? {
        return Ok(relative);
    }
    let (channels, alpha_cv) = split_space_slash_args(args)?;
    if channels.len() != 3 {
        return Err(ColorParseError::InvalidSyntax);
    }
    let l_opt = parse_channel_opt(channels[0], 100.0, true, ctx)?.map(|v| v.clamp(0.0, 100.0));
    let a_opt =
        parse_channel_opt(channels[1], 125.0, true, ctx)?.map(|v| v.clamp(f64::MIN, f64::MAX));
    let b_opt =
        parse_channel_opt(channels[2], 125.0, true, ctx)?.map(|v| v.clamp(f64::MIN, f64::MAX));
    let alpha = parse_alpha_opt(alpha_cv, true, ctx)?;
    Ok(CssColor::Authored(DetailedColor {
        space: NativeColorSpace::Lab,
        channels: [
            l_opt.unwrap_or(0.0),
            a_opt.unwrap_or(0.0),
            b_opt.unwrap_or(0.0),
        ],
        missing: [l_opt.is_none(), a_opt.is_none(), b_opt.is_none()],
        alpha,
        legacy_srgb: false,
    }))
}

/// Spec: W3C CSS Color Module Level 4 §9.1 (`lch()`).
fn parse_lch_fn(args: &[ComponentValue], ctx: &ValueContext) -> Result<CssColor, ColorParseError> {
    if let Some(relative) = try_parse_relative(args, RelativeSpace::Lch, ctx)? {
        return Ok(relative);
    }
    let (channels, alpha_cv) = split_space_slash_args(args)?;
    if channels.len() != 3 {
        return Err(ColorParseError::InvalidSyntax);
    }
    let l_opt = parse_channel_opt(channels[0], 100.0, true, ctx)?.map(|v| v.clamp(0.0, 100.0));
    let c_opt = parse_channel_opt(channels[1], 150.0, true, ctx)?.map(|v| v.clamp(0.0, f64::MAX));
    let h_opt = parse_hue_opt(channels[2], true, ctx)?;
    let alpha = parse_alpha_opt(alpha_cv, true, ctx)?;
    Ok(CssColor::Authored(DetailedColor {
        space: NativeColorSpace::Lch,
        channels: [
            l_opt.unwrap_or(0.0),
            c_opt.unwrap_or(0.0),
            h_opt.unwrap_or(0.0),
        ],
        missing: [l_opt.is_none(), c_opt.is_none(), h_opt.is_none()],
        alpha,
        legacy_srgb: false,
    }))
}

/// Spec: W3C CSS Color Module Level 4 §9.2 (`oklab()`).
fn parse_oklab_fn(
    args: &[ComponentValue],
    ctx: &ValueContext,
) -> Result<CssColor, ColorParseError> {
    if let Some(relative) = try_parse_relative(args, RelativeSpace::Oklab, ctx)? {
        return Ok(relative);
    }
    let (channels, alpha_cv) = split_space_slash_args(args)?;
    if channels.len() != 3 {
        return Err(ColorParseError::InvalidSyntax);
    }
    let l_opt = parse_channel_opt(channels[0], 1.0, true, ctx)?.map(|v| v.clamp(0.0, 1.0));
    let a_opt =
        parse_channel_opt(channels[1], 0.4, true, ctx)?.map(|v| v.clamp(f64::MIN, f64::MAX));
    let b_opt =
        parse_channel_opt(channels[2], 0.4, true, ctx)?.map(|v| v.clamp(f64::MIN, f64::MAX));
    let alpha = parse_alpha_opt(alpha_cv, true, ctx)?;
    Ok(CssColor::Authored(DetailedColor {
        space: NativeColorSpace::Oklab,
        channels: [
            l_opt.unwrap_or(0.0),
            a_opt.unwrap_or(0.0),
            b_opt.unwrap_or(0.0),
        ],
        missing: [l_opt.is_none(), a_opt.is_none(), b_opt.is_none()],
        alpha,
        legacy_srgb: false,
    }))
}

/// Spec: W3C CSS Color Module Level 4 §9.3 (`oklch()`).
fn parse_oklch_fn(
    args: &[ComponentValue],
    ctx: &ValueContext,
) -> Result<CssColor, ColorParseError> {
    if let Some(relative) = try_parse_relative(args, RelativeSpace::Oklch, ctx)? {
        return Ok(relative);
    }
    let (channels, alpha_cv) = split_space_slash_args(args)?;
    if channels.len() != 3 {
        return Err(ColorParseError::InvalidSyntax);
    }
    let l_opt = parse_channel_opt(channels[0], 1.0, true, ctx)?.map(|v| v.clamp(0.0, 1.0));
    let c_opt = parse_channel_opt(channels[1], 0.4, true, ctx)?.map(|v| v.clamp(0.0, f64::MAX));
    let h_opt = parse_hue_opt(channels[2], true, ctx)?;
    let alpha = parse_alpha_opt(alpha_cv, true, ctx)?;
    Ok(CssColor::Authored(DetailedColor {
        space: NativeColorSpace::Oklch,
        channels: [
            l_opt.unwrap_or(0.0),
            c_opt.unwrap_or(0.0),
            h_opt.unwrap_or(0.0),
        ],
        missing: [l_opt.is_none(), c_opt.is_none(), h_opt.is_none()],
        alpha,
        legacy_srgb: false,
    }))
}

/// Spec: W3C CSS Color Module Level 4 §10 (`color(<space> <c1> <c2> <c3> [/ <alpha>])`).
fn parse_color_space_fn(
    args: &[ComponentValue],
    ctx: &ValueContext,
) -> Result<CssColor, ColorParseError> {
    let (items, alpha_cv) = split_space_slash_args(args)?;
    if items.first().is_some_and(|first| is_from_keyword(first)) {
        if items.len() != 6 {
            return Err(ColorParseError::InvalidSyntax);
        }
        let origin = parse_color_from_values_with_context(std::slice::from_ref(items[1]), ctx)?;
        let ComponentValue::PreservedToken(Token::Ident(space_name)) = items[2] else {
            return Err(ColorParseError::InvalidColorSpace);
        };
        let predefined = PredefinedColorSpace::from_ident(space_name)
            .ok_or(ColorParseError::InvalidColorSpace)?;
        let space = RelativeSpace::Color(predefined);
        let mut channels = [const { RelativeChannel::None }; 3];
        for (index, cv) in items[3..6].iter().enumerate() {
            channels[index] = parse_relative_channel(cv, space, index)?;
        }
        return Ok(CssColor::Relative {
            space,
            origin: Box::new(origin),
            channels,
            alpha: parse_relative_alpha(alpha_cv, space)?,
        });
    }
    if items.len() != 4 {
        return Err(ColorParseError::InvalidSyntax);
    }
    let ComponentValue::PreservedToken(Token::Ident(space_name)) = items[0] else {
        return Err(ColorParseError::InvalidColorSpace);
    };
    let space =
        PredefinedColorSpace::from_ident(space_name).ok_or(ColorParseError::InvalidColorSpace)?;
    let c1 = parse_channel_opt(items[1], 1.0, true, ctx)?.map(|v| v.clamp(f64::MIN, f64::MAX));
    let c2 = parse_channel_opt(items[2], 1.0, true, ctx)?.map(|v| v.clamp(f64::MIN, f64::MAX));
    let c3 = parse_channel_opt(items[3], 1.0, true, ctx)?.map(|v| v.clamp(f64::MIN, f64::MAX));
    let alpha = parse_alpha_opt(alpha_cv, true, ctx)?;
    Ok(CssColor::Authored(DetailedColor {
        space: NativeColorSpace::Predefined(space),
        channels: [c1.unwrap_or(0.0), c2.unwrap_or(0.0), c3.unwrap_or(0.0)],
        missing: [c1.is_none(), c2.is_none(), c3.is_none()],
        alpha,
        legacy_srgb: false,
    }))
}

/// Spec: W3C CSS Color Module Level 5 §5 (`light-dark(<light>, <dark>)`).
fn parse_light_dark_fn(
    args: &[ComponentValue],
    ctx: &ValueContext,
) -> Result<CssColor, ColorParseError> {
    let parts = split_top_level_commas(args);
    if parts.len() != 2 {
        return Err(ColorParseError::InvalidSyntax);
    }
    let light = parse_color_from_values_with_context(parts[0], ctx)?;
    let dark = parse_color_from_values_with_context(parts[1], ctx)?;
    Ok(CssColor::LightDark {
        light: Box::new(light),
        dark: Box::new(dark),
    })
}

pub(crate) fn slice_starts_with_in_keyword(slice: &[ComponentValue]) -> bool {
    matches!(
        trim_whitespace_slice(slice).first(),
        Some(ComponentValue::PreservedToken(Token::Ident(s))) if s.eq_ignore_ascii_case("in")
    )
}

/// Spec: W3C CSS Color Module Level 5 §3 (`color-mix()` — variadic 1+ colors, optional `in <space>`).
fn parse_color_mix_fn(
    args: &[ComponentValue],
    ctx: &ValueContext,
) -> Result<CssColor, ColorParseError> {
    let parts = split_top_level_commas(args);
    if parts.is_empty() {
        return Err(ColorParseError::InvalidSyntax);
    }
    let ((space, hue_method, _explicit_hue), color_parts) =
        if slice_starts_with_in_keyword(parts[0]) {
            (parse_color_interpolation_method(parts[0])?, &parts[1..])
        } else {
            (
                (
                    InterpolationColorSpace::Oklab,
                    HueInterpolationMethod::Shorter,
                    false,
                ),
                parts.as_slice(),
            )
        };
    if color_parts.is_empty() {
        return Err(ColorParseError::InvalidSyntax);
    }
    let mut items = Vec::with_capacity(color_parts.len());
    for part in color_parts {
        let (c, p) = parse_mix_arg(part, ctx)?;
        items.push((c, p));
    }
    Ok(CssColor::ColorMix {
        space,
        hue_method,
        items,
    })
}

pub(crate) fn parse_color_interpolation_method(
    slice: &[ComponentValue],
) -> Result<(InterpolationColorSpace, HueInterpolationMethod, bool), ColorParseError> {
    let idents: Vec<&str> = slice
        .iter()
        .filter_map(|cv| match cv {
            ComponentValue::PreservedToken(Token::Whitespace) => None,
            ComponentValue::PreservedToken(Token::Ident(s)) => Some(Ok(s.as_str())),
            _ => Some(Err(ColorParseError::InvalidSyntax)),
        })
        .collect::<Result<Vec<_>, _>>()?;

    if idents.len() < 2 || !idents[0].eq_ignore_ascii_case("in") {
        return Err(ColorParseError::InvalidSyntax);
    }
    let space =
        InterpolationColorSpace::from_ident(idents[1]).ok_or(ColorParseError::InvalidColorSpace)?;
    let (hue_method, explicit_hue) = match idents.len() {
        2 => (HueInterpolationMethod::Shorter, false),
        4 if space.is_polar() && idents[3].eq_ignore_ascii_case("hue") => {
            let hm = match idents[2].to_ascii_lowercase().as_str() {
                "shorter" => HueInterpolationMethod::Shorter,
                "longer" => HueInterpolationMethod::Longer,
                "increasing" => HueInterpolationMethod::Increasing,
                "decreasing" => HueInterpolationMethod::Decreasing,
                _ => return Err(ColorParseError::InvalidSyntax),
            };
            (hm, true)
        }
        _ => return Err(ColorParseError::InvalidSyntax),
    };
    Ok((space, hue_method, explicit_hue))
}

enum MixPctResult {
    NotPct,
    Valid(f64),
    OutOfRange,
}

fn classify_mix_pct(cv: &ComponentValue, ctx: &ValueContext) -> MixPctResult {
    match cv {
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
            if value.is_finite() && (0.0..=100.0).contains(value) {
                MixPctResult::Valid(*value)
            } else {
                MixPctResult::OutOfRange
            }
        }
        ComponentValue::Function { name, value } if crate::values::is_math_function_name(name) => {
            let Ok(expr) = CalcExpr::parse_function(name, value) else {
                return MixPctResult::NotPct;
            };
            let Some(p) = expr.resolve_percentage_with(ctx, &|_| 0.0) else {
                return MixPctResult::NotPct;
            };
            // CSS Values 4 §10.9: top-level math expressions clamp to the allowed [0%, 100%] range.
            MixPctResult::Valid(censor_nan(p).clamp(0.0, 100.0))
        }
        _ => MixPctResult::NotPct,
    }
}

fn parse_mix_arg(
    slice: &[ComponentValue],
    ctx: &ValueContext,
) -> Result<(CssColor, Option<f64>), ColorParseError> {
    let items: Vec<&ComponentValue> = slice
        .iter()
        .filter(|cv| !matches!(cv, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    match items.as_slice() {
        [single] => {
            if !matches!(classify_mix_pct(single, ctx), MixPctResult::NotPct) {
                return Err(ColorParseError::InvalidSyntax);
            }
            Ok((
                parse_color_from_values_with_context(std::slice::from_ref(*single), ctx)?,
                None,
            ))
        }
        [first, second] => match (classify_mix_pct(first, ctx), classify_mix_pct(second, ctx)) {
            (MixPctResult::OutOfRange, _) | (_, MixPctResult::OutOfRange) => {
                Err(ColorParseError::InvalidMixPercentage)
            }
            (MixPctResult::Valid(p), MixPctResult::NotPct) => Ok((
                parse_color_from_values_with_context(std::slice::from_ref(*second), ctx)?,
                Some(p),
            )),
            (MixPctResult::NotPct, MixPctResult::Valid(p)) => Ok((
                parse_color_from_values_with_context(std::slice::from_ref(*first), ctx)?,
                Some(p),
            )),
            _ => Err(ColorParseError::InvalidSyntax),
        },
        _ => Err(ColorParseError::InvalidSyntax),
    }
}

// ---------------------------------------------------------------------------
// Exact CSS Color Level 4 & 5 Space Conversions & Matrices
// ---------------------------------------------------------------------------

/// Spec: W3C CSS Color Module Level 4 §10.2 (sRGB gamma -> linear, extended sign-preserving).
#[must_use]
pub fn srgb_to_linear(val: f64) -> f64 {
    let sign = if val < 0.0 { -1.0 } else { 1.0 };
    let abs = val.abs();
    let lin = if abs <= 0.04045 {
        abs / 12.92
    } else {
        ((abs + 0.055) / 1.055).powf(2.4)
    };
    sign * lin
}

/// Spec: W3C CSS Color Module Level 4 §10.2 (linear -> sRGB gamma, extended sign-preserving).
#[must_use]
pub fn linear_to_srgb(val: f64) -> f64 {
    let sign = if val < 0.0 { -1.0 } else { 1.0 };
    let abs = val.abs();
    let enc = if abs <= 0.003_130_8 {
        12.92 * abs
    } else {
        1.055 * abs.powf(1.0 / 2.4) - 0.055
    };
    sign * enc
}

fn a98_to_linear(val: f64) -> f64 {
    val.signum() * val.abs().powf(563.0 / 256.0)
}

fn linear_to_a98(val: f64) -> f64 {
    val.signum() * val.abs().powf(256.0 / 563.0)
}

fn prophoto_to_linear(val: f64) -> f64 {
    let abs = val.abs();
    let lin = if abs <= 16.0 / 512.0 {
        abs / 16.0
    } else {
        abs.powf(1.8)
    };
    val.signum() * lin
}

fn linear_to_prophoto(val: f64) -> f64 {
    let abs = val.abs();
    let enc = if abs >= 1.0 / 512.0 {
        abs.powf(1.0 / 1.8)
    } else {
        16.0 * abs
    };
    val.signum() * enc
}

fn rec2020_to_linear(val: f64) -> f64 {
    val.signum() * val.abs().powf(2.4)
}

fn linear_to_rec2020(val: f64) -> f64 {
    val.signum() * val.abs().powf(1.0 / 2.4)
}

fn mul3(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

/// Converts linear sRGB to CIE XYZ-D65.
///
/// Spec: W3C CSS Color Module Level 4 §17.
#[must_use]
pub fn linear_srgb_to_xyz_d65(rgb: [f64; 3]) -> [f64; 3] {
    const M: [[f64; 3]; 3] = [
        [
            506_752.0 / 1_228_815.0,
            87_881.0 / 245_763.0,
            12_673.0 / 70_218.0,
        ],
        [
            87_098.0 / 409_605.0,
            175_762.0 / 245_763.0,
            12_673.0 / 175_545.0,
        ],
        [
            7_918.0 / 409_605.0,
            87_881.0 / 737_289.0,
            1_001_167.0 / 1_053_270.0,
        ],
    ];
    mul3(M, rgb)
}

/// Converts CIE XYZ-D65 to linear sRGB.
///
/// Spec: W3C CSS Color Module Level 4 §17.
#[must_use]
pub fn xyz_d65_to_linear_srgb(xyz: [f64; 3]) -> [f64; 3] {
    const M: [[f64; 3]; 3] = [
        [12_831.0 / 3_959.0, -329.0 / 214.0, -1_974.0 / 3_959.0],
        [
            -851_781.0 / 878_810.0,
            1_648_619.0 / 878_810.0,
            36_519.0 / 878_810.0,
        ],
        [705.0 / 12_673.0, -2_585.0 / 12_673.0, 705.0 / 667.0],
    ];
    mul3(M, xyz)
}

/// Converts linear Display P3 to CIE XYZ-D65.
///
/// Spec: W3C CSS Color Module Level 4 §17.
#[must_use]
pub fn linear_display_p3_to_xyz_d65(rgb: [f64; 3]) -> [f64; 3] {
    const M: [[f64; 3]; 3] = [
        [
            608_311.0 / 1_250_200.0,
            189_793.0 / 714_400.0,
            198_249.0 / 1_000_160.0,
        ],
        [
            35_783.0 / 156_275.0,
            247_089.0 / 357_200.0,
            198_249.0 / 2_500_400.0,
        ],
        [0.0, 32_229.0 / 714_400.0, 5_220_557.0 / 5_000_800.0],
    ];
    mul3(M, rgb)
}

/// Converts CIE XYZ-D65 to linear Display P3.
///
/// Spec: W3C CSS Color Module Level 4 §17.
#[must_use]
pub fn xyz_d65_to_linear_display_p3(xyz: [f64; 3]) -> [f64; 3] {
    const M: [[f64; 3]; 3] = [
        [
            446_124.0 / 178_915.0,
            -333_277.0 / 357_830.0,
            -72_051.0 / 178_915.0,
        ],
        [-14_852.0 / 17_905.0, 63_121.0 / 35_810.0, 423.0 / 17_905.0],
        [
            11_844.0 / 330_415.0,
            -50_337.0 / 660_830.0,
            316_169.0 / 330_415.0,
        ],
    ];
    mul3(M, xyz)
}

fn linear_a98_to_xyz_d65(rgb: [f64; 3]) -> [f64; 3] {
    const M: [[f64; 3]; 3] = [
        [
            573_536.0 / 994_567.0,
            263_643.0 / 1_420_810.0,
            187_206.0 / 994_567.0,
        ],
        [
            591_459.0 / 1_989_134.0,
            623_955.0 / 994_567.0,
            374_412.0 / 4_972_835.0,
        ],
        [
            53_769.0 / 1_989_134.0,
            351_524.0 / 4_972_835.0,
            4_929_758.0 / 4_972_835.0,
        ],
    ];
    mul3(M, rgb)
}

fn xyz_d65_to_linear_a98(xyz: [f64; 3]) -> [f64; 3] {
    const M: [[f64; 3]; 3] = [
        [2.041_587_958_9, -0.565_007_080_9, -0.344_731_353_1],
        [-0.969_243_819_1, 1.875_967_855_4, 0.041_555_065_2],
        [0.013_444_292_2, -0.118_362_414_6, 1.015_174_993_9],
    ];
    mul3(M, xyz)
}

fn linear_prophoto_to_xyz_d50(rgb: [f64; 3]) -> [f64; 3] {
    const M: [[f64; 3]; 3] = [
        [
            0.797_760_489_672_302_7,
            0.135_185_837_175_740_31,
            0.031_349_349_581_524_8,
        ],
        [
            0.288_071_128_229_293_4,
            0.711_843_217_810_101_4,
            0.000_085_653_960_605_259_02,
        ],
        [0.0, 0.0, 0.825_104_602_510_460_1],
    ];
    mul3(M, rgb)
}

fn xyz_d50_to_linear_prophoto(xyz: [f64; 3]) -> [f64; 3] {
    const M: [[f64; 3]; 3] = [
        [
            1.345_798_973_102_828_1,
            -0.255_580_100_079_975_34,
            -0.051_106_285_067_534_01,
        ],
        [
            -0.544_622_493_902_834_7,
            1.508_232_741_313_278_1,
            0.020_536_032_391_479_73,
        ],
        [0.0, 0.0, 1.211_967_545_638_945_4],
    ];
    mul3(M, xyz)
}

fn linear_rec2020_to_xyz_d65(rgb: [f64; 3]) -> [f64; 3] {
    const M: [[f64; 3]; 3] = [
        [
            634_265_340.0 / 995_772_550.0,
            201_607_760.0 / 1_394_081_570.0,
            470_867_710.0 / 2_788_163_140.0,
        ],
        [
            261_589_660.0 / 995_772_550.0,
            472_592_308.0 / 697_040_785.0,
            82_671_430.0 / 1_394_081_570.0,
        ],
        [
            0.0,
            19_567_812.0 / 697_040_785.0,
            2_958_199_430.0 / 2_788_163_140.0,
        ],
    ];
    mul3(M, rgb)
}

fn xyz_d65_to_linear_rec2020(xyz: [f64; 3]) -> [f64; 3] {
    const M: [[f64; 3]; 3] = [
        [
            1.716_651_187_971_267_4,
            -0.355_670_783_776_392_33,
            -0.253_366_281_373_659_74,
        ],
        [
            -0.666_684_351_832_489_2,
            1.616_481_236_634_939_5,
            0.015_768_545_813_911_13,
        ],
        [
            0.017_639_857_445_310_783,
            -0.042_770_613_257_808_524,
            0.942_103_121_235_473_8,
        ],
    ];
    mul3(M, xyz)
}

/// Bradford chromatic adaptation: CIE XYZ-D65 -> CIE XYZ-D50.
///
/// Spec: W3C CSS Color Module Level 4 §17.
#[must_use]
pub fn xyz_d65_to_d50(xyz: [f64; 3]) -> [f64; 3] {
    // Use the full-precision Bradford inverse so neutral white stays achromatic in HSL.
    const M: [[f64; 3]; 3] = [
        [
            1.047_929_792_544_996_6,
            0.022_946_870_601_609_527,
            -0.050_192_266_289_205_194,
        ],
        [
            0.029_627_808_770_055_674,
            0.990_434_426_753_88,
            -0.017_073_799_063_418_79,
        ],
        [
            -0.009_243_040_646_204_521,
            0.015_055_191_490_298_164,
            0.751_874_281_428_137,
        ],
    ];
    mul3(M, xyz)
}

/// Bradford chromatic adaptation: CIE XYZ-D50 -> CIE XYZ-D65.
///
/// Spec: W3C CSS Color Module Level 4 §17.
#[must_use]
pub fn xyz_d50_to_d65(xyz: [f64; 3]) -> [f64; 3] {
    // Use the full-precision Bradford inverse so neutral white stays achromatic in HSL.
    const M: [[f64; 3]; 3] = [
        [
            0.955_473_421_488_075_2,
            -0.023_098_454_948_764_523,
            0.063_259_243_200_570_66,
        ],
        [
            -0.028_369_709_333_863_583,
            1.009_995_398_081_304_1,
            0.021_041_441_191_917_306,
        ],
        [
            0.012_314_014_864_481_996,
            -0.020_507_649_298_898_98,
            1.330_365_926_242_124,
        ],
    ];
    mul3(M, xyz)
}

/// Converts CIE XYZ-D65 to Oklab `[L, a, b]`.
///
/// Spec: W3C CSS Color Module Level 4 §9.2 & §17.
#[must_use]
pub fn xyz_d65_to_oklab(xyz: [f64; 3]) -> [f64; 3] {
    const XYZ_TO_LMS: [[f64; 3]; 3] = [
        [
            0.819_022_437_996_703,
            0.361_906_260_052_890_4,
            -0.128_873_781_520_987_9,
        ],
        [
            0.032_983_653_932_388_5,
            0.929_286_861_586_343_4,
            0.036_144_666_350_642_4,
        ],
        [
            0.048_177_189_359_624_2,
            0.264_239_531_752_730_8,
            0.633_547_828_469_430_9,
        ],
    ];
    const LMS_TO_OKLAB: [[f64; 3]; 3] = [
        [
            0.210_454_268_309_314,
            0.793_617_774_702_305_4,
            -0.004_072_043_011_619_3,
        ],
        [
            1.977_998_532_431_168_4,
            -2.428_592_242_048_58,
            0.450_593_709_617_411,
        ],
        [
            0.025_904_042_465_547_8,
            0.782_771_712_457_529_6,
            -0.808_675_754_923_077_4,
        ],
    ];
    let lms = mul3(XYZ_TO_LMS, xyz);
    let lms_cbrt = [lms[0].cbrt(), lms[1].cbrt(), lms[2].cbrt()];
    mul3(LMS_TO_OKLAB, lms_cbrt)
}

/// Converts Oklab `[L, a, b]` to CIE XYZ-D65.
///
/// Spec: W3C CSS Color Module Level 4 §9.2 & §17.
#[must_use]
pub fn oklab_to_xyz_d65(lab: [f64; 3]) -> [f64; 3] {
    const OKLAB_TO_LMS_PRIME: [[f64; 3]; 3] = [
        [1.0, 0.396_337_777_376_174_9, 0.215_803_757_309_913_6],
        [1.0, -0.105_561_345_815_658_6, -0.063_854_172_825_813_3],
        [1.0, -0.089_484_177_529_811_9, -1.291_485_548_019_409_2],
    ];
    const LMS_TO_XYZ: [[f64; 3]; 3] = [
        [
            1.226_879_875_845_924_3,
            -0.557_814_994_460_217_1,
            0.281_391_045_665_964_7,
        ],
        [
            -0.040_575_745_214_800_8,
            1.112_286_803_280_317,
            -0.071_711_058_065_516_4,
        ],
        [
            -0.076_372_936_674_660_1,
            -0.421_493_332_402_243_2,
            1.586_924_019_836_781_6,
        ],
    ];
    let lp = mul3(OKLAB_TO_LMS_PRIME, lab);
    let lms = [
        lp[0] * lp[0] * lp[0],
        lp[1] * lp[1] * lp[1],
        lp[2] * lp[2] * lp[2],
    ];
    mul3(LMS_TO_XYZ, lms)
}

const D50_WHITE: [f64; 3] = [0.3457 / 0.3585, 1.0, (1.0 - 0.3457 - 0.3585) / 0.3585];
const LAB_EPSILON: f64 = 216.0 / 24_389.0;
const LAB_KAPPA: f64 = 24_389.0 / 27.0;

fn xyz_d50_to_lab(xyz: [f64; 3]) -> [f64; 3] {
    let f = |t: f64| {
        if t > LAB_EPSILON {
            t.cbrt()
        } else {
            (LAB_KAPPA * t + 16.0) / 116.0
        }
    };
    let fx = f(xyz[0] / D50_WHITE[0]);
    let fy = f(xyz[1] / D50_WHITE[1]);
    let fz = f(xyz[2] / D50_WHITE[2]);
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

fn lab_to_xyz_d50(lab: [f64; 3]) -> [f64; 3] {
    let fy = (lab[0] + 16.0) / 116.0;
    let fx = lab[1] / 500.0 + fy;
    let fz = fy - lab[2] / 200.0;
    let xr = if fx * fx * fx > LAB_EPSILON {
        fx * fx * fx
    } else {
        (116.0 * fx - 16.0) / LAB_KAPPA
    };
    let yr = if lab[0] > LAB_KAPPA * LAB_EPSILON {
        let t = (lab[0] + 16.0) / 116.0;
        t * t * t
    } else {
        lab[0] / LAB_KAPPA
    };
    let zr = if fz * fz * fz > LAB_EPSILON {
        fz * fz * fz
    } else {
        (116.0 * fz - 16.0) / LAB_KAPPA
    };
    [xr * D50_WHITE[0], yr * D50_WHITE[1], zr * D50_WHITE[2]]
}

fn lch_to_lab(lch: [f64; 3]) -> [f64; 3] {
    if lch[1].abs() <= 0.0015 + 1e-10 {
        return [lch[0], 0.0, 0.0];
    }
    let rad = lch[2].to_radians();
    [lch[0], lch[1] * rad.cos(), lch[1] * rad.sin()]
}

fn lab_to_lch_with_powerless(lab: [f64; 3]) -> ([f64; 3], [bool; 3]) {
    let c = lab[1].hypot(lab[2]);
    if c <= 0.0015 + 1e-10 {
        ([lab[0], 0.0, 0.0], [false, false, true])
    } else {
        let h = normalize_hue(lab[2].atan2(lab[1]).to_degrees());
        ([lab[0], c, h], [false, false, false])
    }
}

fn oklch_to_oklab(lch: [f64; 3]) -> [f64; 3] {
    if lch[1].abs() <= 0.000_004 + 1e-12 {
        return [lch[0], 0.0, 0.0];
    }
    let rad = lch[2].to_radians();
    [lch[0], lch[1] * rad.cos(), lch[1] * rad.sin()]
}

fn oklab_to_oklch_with_powerless(oklab: [f64; 3]) -> ([f64; 3], [bool; 3]) {
    let c = oklab[1].hypot(oklab[2]);
    if c <= 0.000_004 + 1e-12 {
        ([oklab[0], 0.0, 0.0], [false, false, true])
    } else {
        let h = normalize_hue(oklab[2].atan2(oklab[1]).to_degrees());
        ([oklab[0], c, h], [false, false, false])
    }
}

fn xyz_to_native_with_powerless(target: NativeColorSpace, xyz: [f64; 3]) -> ([f64; 3], [bool; 3]) {
    match target {
        NativeColorSpace::Srgb => (
            xyz_d65_to_space(PredefinedColorSpace::Srgb, xyz),
            [false, false, false],
        ),
        NativeColorSpace::Predefined(sp) => (xyz_d65_to_space(sp, xyz), [false, false, false]),
        NativeColorSpace::Hsl => srgb_to_hsl_pct(xyz_d65_to_space(PredefinedColorSpace::Srgb, xyz)),
        NativeColorSpace::Hwb => srgb_to_hwb_pct(xyz_d65_to_space(PredefinedColorSpace::Srgb, xyz)),
        NativeColorSpace::Lab => (xyz_d50_to_lab(xyz_d65_to_d50(xyz)), [false, false, false]),
        NativeColorSpace::Lch => lab_to_lch_with_powerless(xyz_d50_to_lab(xyz_d65_to_d50(xyz))),
        NativeColorSpace::Oklab => (xyz_d65_to_oklab(xyz), [false, false, false]),
        NativeColorSpace::Oklch => oklab_to_oklch_with_powerless(xyz_d65_to_oklab(xyz)),
    }
}

fn space_to_xyz_d65(space: PredefinedColorSpace, c: [f64; 3]) -> [f64; 3] {
    match space {
        PredefinedColorSpace::Srgb => linear_srgb_to_xyz_d65([
            srgb_to_linear(c[0]),
            srgb_to_linear(c[1]),
            srgb_to_linear(c[2]),
        ]),
        PredefinedColorSpace::SrgbLinear => linear_srgb_to_xyz_d65(c),
        PredefinedColorSpace::DisplayP3 => linear_display_p3_to_xyz_d65([
            srgb_to_linear(c[0]),
            srgb_to_linear(c[1]),
            srgb_to_linear(c[2]),
        ]),
        PredefinedColorSpace::DisplayP3Linear => linear_display_p3_to_xyz_d65(c),
        PredefinedColorSpace::A98Rgb => linear_a98_to_xyz_d65([
            a98_to_linear(c[0]),
            a98_to_linear(c[1]),
            a98_to_linear(c[2]),
        ]),
        PredefinedColorSpace::ProphotoRgb => {
            let d50 = linear_prophoto_to_xyz_d50([
                prophoto_to_linear(c[0]),
                prophoto_to_linear(c[1]),
                prophoto_to_linear(c[2]),
            ]);
            xyz_d50_to_d65(d50)
        }
        PredefinedColorSpace::Rec2020 => linear_rec2020_to_xyz_d65([
            rec2020_to_linear(c[0]),
            rec2020_to_linear(c[1]),
            rec2020_to_linear(c[2]),
        ]),
        PredefinedColorSpace::XyzD50 => xyz_d50_to_d65(c),
        PredefinedColorSpace::XyzD65 => c,
    }
}

fn xyz_d65_to_space(space: PredefinedColorSpace, xyz: [f64; 3]) -> [f64; 3] {
    match space {
        PredefinedColorSpace::Srgb => {
            let lin = xyz_d65_to_linear_srgb(xyz);
            [
                linear_to_srgb(lin[0]),
                linear_to_srgb(lin[1]),
                linear_to_srgb(lin[2]),
            ]
        }
        PredefinedColorSpace::SrgbLinear => xyz_d65_to_linear_srgb(xyz),
        PredefinedColorSpace::DisplayP3 => {
            let lin = xyz_d65_to_linear_display_p3(xyz);
            [
                linear_to_srgb(lin[0]),
                linear_to_srgb(lin[1]),
                linear_to_srgb(lin[2]),
            ]
        }
        PredefinedColorSpace::DisplayP3Linear => xyz_d65_to_linear_display_p3(xyz),
        PredefinedColorSpace::A98Rgb => {
            let lin = xyz_d65_to_linear_a98(xyz);
            [
                linear_to_a98(lin[0]),
                linear_to_a98(lin[1]),
                linear_to_a98(lin[2]),
            ]
        }
        PredefinedColorSpace::ProphotoRgb => {
            let lin = xyz_d50_to_linear_prophoto(xyz_d65_to_d50(xyz));
            [
                linear_to_prophoto(lin[0]),
                linear_to_prophoto(lin[1]),
                linear_to_prophoto(lin[2]),
            ]
        }
        PredefinedColorSpace::Rec2020 => {
            let lin = xyz_d65_to_linear_rec2020(xyz);
            [
                linear_to_rec2020(lin[0]),
                linear_to_rec2020(lin[1]),
                linear_to_rec2020(lin[2]),
            ]
        }
        PredefinedColorSpace::XyzD50 => xyz_d65_to_d50(xyz),
        PredefinedColorSpace::XyzD65 => xyz,
    }
}

/// Converts HSL `(hue_deg, sat 0..1, light 0..1)` to sRGB `[r, g, b]`.
///
/// Spec: W3C CSS Color Module Level 4 §7.1 (with `1e-5` powerless-saturation threshold).
#[must_use]
pub fn hsl_to_srgb(hue_deg: f64, sat: f64, light: f64) -> [f64; 3] {
    if sat.abs() <= 1e-5 + 1e-11 {
        return [light, light, light];
    }
    let h = normalize_hue(hue_deg);
    let f = |n: f64| {
        let k = (n + h / 30.0) % 12.0;
        let a = sat * light.min(1.0 - light);
        light - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    };
    [f(0.0), f(8.0), f(4.0)]
}

fn srgb_raw_hue(rgb: [f64; 3]) -> Option<f64> {
    let [red, green, blue] = rgb;
    let max = red.max(green).max(blue);
    let min = red.min(green).min(blue);
    let delta = max - min;
    if delta <= 1e-12 {
        return None;
    }
    let hue = if (max - red).abs() <= 1e-12 {
        60.0 * (((green - blue) / delta) + if green < blue { 6.0 } else { 0.0 })
    } else if (max - green).abs() <= 1e-12 {
        60.0 * (((blue - red) / delta) + 2.0)
    } else {
        60.0 * (((red - green) / delta) + 4.0)
    };
    Some(normalize_hue(hue))
}

/// Converts extended sRGB `[r, g, b]` to HSL `[h_deg, s_pct, l_pct]` + missing flags.
///
/// Spec: W3C CSS Color Module Level 4 §7.2 (including out-of-gamut negative-saturation sign flip
/// and `1e-5` powerless saturation detection).
fn srgb_to_hsl_pct(rgb: [f64; 3]) -> ([f64; 3], [bool; 3]) {
    let [red, green, blue] = rgb;
    let max = red.max(green).max(blue);
    let min = red.min(green).min(blue);
    let light = f64::midpoint(max, min);
    let Some(mut hue) = srgb_raw_hue(rgb) else {
        return ([0.0, 0.0, light * 100.0], [true, false, false]);
    };
    let denom = light.min(1.0 - light);
    let mut sat = if denom.abs() <= 1e-12 {
        0.0
    } else {
        (max - light) / denom
    };
    if sat < 0.0 {
        sat = -sat;
        hue = normalize_hue(hue + 180.0);
    }
    if sat <= 1e-5 + 1e-11 {
        ([0.0, 0.0, light * 100.0], [true, false, false])
    } else {
        ([hue, sat * 100.0, light * 100.0], [false, false, false])
    }
}

/// Converts HWB `(hue_deg, whiteness 0..1, blackness 0..1)` to sRGB `[r, g, b]`.
///
/// Spec: W3C CSS Color Module Level 4 §8.1 (with `1e-5` powerless achromatic threshold).
#[must_use]
pub fn hwb_to_srgb(hue_deg: f64, white: f64, black: f64) -> [f64; 3] {
    if white + black >= 1.0 {
        let gray = white / (white + black);
        return [gray, gray, gray];
    }
    if 1.0 - white - black <= 1e-5 + 1e-11 {
        return [white, white, white];
    }
    let [r, g, b] = hsl_to_srgb(hue_deg, 1.0, 0.5);
    let factor = 1.0 - white - black;
    [r * factor + white, g * factor + white, b * factor + white]
}

/// Converts extended sRGB `[r, g, b]` to HWB `[h_deg, w_pct, b_pct]` + missing flags.
///
/// Spec: W3C CSS Color Module Level 4 §8.2 (uses unflipped RGB hue and `1e-5` `w + b >= 1` threshold).
fn srgb_to_hwb_pct(rgb: [f64; 3]) -> ([f64; 3], [bool; 3]) {
    let w = rgb[0].min(rgb[1]).min(rgb[2]);
    let bl = 1.0 - rgb[0].max(rgb[1]).max(rgb[2]);
    if w + bl >= 1.0 - (1e-5 + 1e-11) {
        ([0.0, w * 100.0, bl * 100.0], [true, false, false])
    } else if let Some(h) = srgb_raw_hue(rgb) {
        ([h, w * 100.0, bl * 100.0], [false, false, false])
    } else {
        ([0.0, w * 100.0, bl * 100.0], [true, false, false])
    }
}

/// Normalizes an angle in degrees into `[0.0, 360.0)` (censoring non-finite angles to `0.0`).
#[must_use]
pub fn normalize_hue(deg: f64) -> f64 {
    if !deg.is_finite() {
        return 0.0;
    }
    let m = deg % 360.0;
    if m < 0.0 {
        let wrapped = m + 360.0;
        if (wrapped - 360.0).abs() < 1e-12 {
            0.0
        } else {
            wrapped
        }
    } else {
        m
    }
}

/// Interpolates two angles in degrees using CSS Color 4 §12.4 hue interpolation methods,
/// carrying forward any single missing hue BEFORE applying the arc-selection method (§12.2).
#[must_use]
pub fn interpolate_hue(
    h1: Option<f64>,
    h2: Option<f64>,
    t: f64,
    method: HueInterpolationMethod,
) -> f64 {
    let (mut a, mut b) = match (h1, h2) {
        (Some(a), Some(b)) => (a, b),
        (Some(a), None) => (a, a),
        (None, Some(b)) => (b, b),
        (None, None) => return 0.0,
    };
    a = normalize_hue(a);
    b = normalize_hue(b);
    let diff = b - a;
    match method {
        HueInterpolationMethod::Shorter => {
            if diff > 180.0 {
                a += 360.0;
            } else if diff < -180.0 {
                b += 360.0;
            }
        }
        HueInterpolationMethod::Longer => {
            if diff > 0.0 && diff < 180.0 {
                a += 360.0;
            } else if diff > -180.0 && diff <= 0.0 {
                b += 360.0;
            }
        }
        HueInterpolationMethod::Increasing => {
            if b < a {
                b += 360.0;
            }
        }
        HueInterpolationMethod::Decreasing => {
            if a < b {
                a += 360.0;
            }
        }
    }
    normalize_hue(a + (b - a) * t)
}

fn mix_channel_with_missing(
    vals: &[Option<f64>],
    weights: &[f64],
    alphas: &[f64],
    interp_alpha: f64,
) -> Option<f64> {
    if vals.iter().all(Option::is_none) {
        return None;
    }
    let mut alpha_weight_sum = 0.0_f64;
    let mut weighted_alpha_total = 0.0_f64;
    let mut plain_weight_sum = 0.0_f64;
    let mut weighted_plain_total = 0.0_f64;
    let mut present_count = 0_usize;
    let mut present_sum = 0.0_f64;
    for ((v_opt, &w), &a) in vals.iter().zip(weights).zip(alphas) {
        if let Some(v) = *v_opt {
            alpha_weight_sum += a * w;
            weighted_alpha_total += v * a * w;
            plain_weight_sum += w;
            weighted_plain_total += v * w;
            present_sum += v;
            present_count += 1;
        }
    }
    #[allow(clippy::cast_precision_loss)]
    let carried = if alpha_weight_sum > 1e-12 {
        weighted_alpha_total / alpha_weight_sum
    } else if plain_weight_sum > 1e-12 {
        weighted_plain_total / plain_weight_sum
    } else if present_count > 0 {
        present_sum / (present_count as f64)
    } else {
        0.0
    };
    let filled: Vec<f64> = vals.iter().map(|v| v.unwrap_or(carried)).collect();
    let res = if interp_alpha <= 1e-9 {
        filled.iter().zip(weights).map(|(v, w)| v * w).sum()
    } else {
        let num: f64 = filled
            .iter()
            .zip(weights)
            .zip(alphas)
            .map(|((v, w), a)| v * a * w)
            .sum();
        num / interp_alpha
    };
    Some(res)
}

fn mix_variadic_hues(
    hues: &[Option<f64>],
    weights: &[f64],
    hue_method: HueInterpolationMethod,
) -> Option<f64> {
    if hues.iter().all(Option::is_none) {
        return None;
    }
    match hues.len() {
        0 => None,
        1 => hues[0],
        2 => Some(interpolate_hue(hues[0], hues[1], weights[1], hue_method)),
        _ => {
            let mut acc_h = hues[0];
            let mut acc_w = weights[0];
            for (h_opt, &w) in hues[1..].iter().zip(&weights[1..]) {
                let total = acc_w + w;
                let t = if total > 1e-12 { w / total } else { 0.5 };
                if acc_h.is_some() || h_opt.is_some() {
                    acc_h = Some(interpolate_hue(acc_h, *h_opt, t, hue_method));
                }
                acc_w = total;
            }
            acc_h
        }
    }
}

/// Evaluates CSS Color 5 variadic `color-mix()` in any rectangular or polar interpolation space,
/// preserving per-channel missing (`none`) and powerless components.
///
/// Spec: W3C CSS Color Module Level 5 §3.1–§3.5 & CSS Color Level 4 §12.2.
#[allow(clippy::too_many_lines)]
fn mix_variadic_in_space(
    space: InterpolationColorSpace,
    hue_method: HueInterpolationMethod,
    items: &[(DetailedColor, Option<f64>)],
) -> DetailedColor {
    let target_native = space.to_native();
    let n = items.len();
    if n == 0 {
        return DetailedColor {
            space: target_native,
            channels: [0.0, 0.0, 0.0],
            missing: [false, false, false],
            alpha: Some(0.0),
            legacy_srgb: false,
        };
    }

    let mut explicit_sum = 0.0_f64;
    let mut missing_count = 0_usize;
    for &(_, p_opt) in items {
        if let Some(p) = p_opt {
            explicit_sum += p;
        } else {
            missing_count += 1;
        }
    }
    #[allow(clippy::cast_precision_loss)]
    let default_pct = if missing_count > 0 {
        ((100.0 - explicit_sum) / (missing_count as f64)).max(0.0)
    } else {
        0.0
    };
    let mut pcts: Vec<f64> = items
        .iter()
        .map(|&(_, p_opt)| p_opt.unwrap_or(default_pct))
        .collect();
    let sum: f64 = pcts.iter().sum();
    let alpha_multiplier = if sum < 100.0 {
        (sum / 100.0).max(0.0)
    } else {
        1.0
    };
    if sum > 0.0 {
        for p in &mut pcts {
            *p /= sum;
        }
    } else {
        #[allow(clippy::cast_precision_loss)]
        let even = 1.0 / (n as f64);
        pcts.fill(even);
    }

    let converted: Vec<DetailedColor> = items
        .iter()
        .map(|(d, _)| d.convert_to(target_native))
        .collect();

    let all_alpha_missing = converted.iter().all(|d| d.alpha.is_none());
    let (alphas, final_alpha) = if all_alpha_missing {
        (vec![0.0; n], None)
    } else {
        let mut plain_weight_sum_sum = 0.0_f64;
        let mut plain_weight_sumeighted_alpha = 0.0_f64;
        let mut present_count = 0_usize;
        let mut present_plain_sum = 0.0_f64;
        for (d, &w) in converted.iter().zip(&pcts) {
            if let Some(a) = d.alpha {
                plain_weight_sum_sum += w;
                plain_weight_sumeighted_alpha += w * a;
                present_plain_sum += a;
                present_count += 1;
            }
        }
        #[allow(clippy::cast_precision_loss)]
        let carried = if plain_weight_sum_sum > 1e-12 {
            plain_weight_sumeighted_alpha / plain_weight_sum_sum
        } else if present_count > 0 {
            present_plain_sum / (present_count as f64)
        } else {
            0.0
        };
        let eff_alphas: Vec<f64> = converted
            .iter()
            .map(|d| d.alpha.unwrap_or(carried))
            .collect();
        let interp: f64 = pcts.iter().zip(&eff_alphas).map(|(w, a)| w * a).sum();
        (
            eff_alphas,
            Some((interp * alpha_multiplier).clamp(0.0, 1.0)),
        )
    };
    let interp_alpha: f64 = pcts.iter().zip(&alphas).map(|(w, a)| w * a).sum();

    let hue_idx = target_native.hue_index();
    let mut out_channels = [0.0; 3];
    let mut out_missing = [false; 3];

    for idx in 0..3 {
        if Some(idx) == hue_idx {
            let hues: Vec<Option<f64>> = converted
                .iter()
                .map(|d| (!d.missing[idx]).then_some(d.channels[idx]))
                .collect();
            if let Some(h) = mix_variadic_hues(&hues, &pcts, hue_method) {
                out_channels[idx] = h;
            } else {
                out_missing[idx] = true;
            }
        } else {
            let vals: Vec<Option<f64>> = converted
                .iter()
                .map(|d| (!d.missing[idx]).then_some(d.channels[idx]))
                .collect();
            if let Some(v) = mix_channel_with_missing(&vals, &pcts, &alphas, interp_alpha) {
                out_channels[idx] = v;
            } else {
                out_missing[idx] = true;
            }
        }
    }

    DetailedColor {
        space: target_native,
        channels: out_channels,
        missing: out_missing,
        alpha: final_alpha,
        legacy_srgb: false,
    }
}

fn contrast_srgb(base: Rgba) -> Rgba {
    let r = srgb_to_linear(f64::from(base.r));
    let g = srgb_to_linear(f64::from(base.g));
    let b = srgb_to_linear(f64::from(base.b));
    let lum = (0.2126 * r + 0.7152 * g + 0.0722 * b).clamp(0.0, 1.0);
    let vs_black = (lum + 0.05) / 0.05;
    let vs_white = 1.05 / (lum + 0.05);
    if vs_black >= vs_white {
        Rgba::BLACK
    } else {
        Rgba::WHITE
    }
}

fn eval_relative_color(
    space: RelativeSpace,
    origin: &CssColor,
    channels: &[RelativeChannel; 3],
    alpha: &RelativeAlpha,
    current_color: Rgba,
    is_dark: bool,
    ctx: &ValueContext,
) -> DetailedColor {
    let target_native = space.to_native();
    let orig = origin
        .eval_detailed_with_context(current_color, is_dark, ctx)
        .convert_to(target_native);
    let origin_alpha_num = orig.alpha.unwrap_or(0.0);

    // Channel values in CSS Color 5 §4.1 arithmetic scale:
    // - `rgb(from ...)`: `r, g, b` are in `0..255`!
    // - `hsl(from ...)`: `h` deg, `s, l` in `0..100` (already stored in `0..100` on `DetailedColor`!)
    // - `hwb(from ...)`: `h` deg, `w, b` in `0..100` (already stored in `0..100` on `DetailedColor`!)
    // - `lab`/`lch`/`oklab`/`oklch`/`color`: already in `DetailedColor`'s scale!
    let eff = orig.effective_channels();
    let calc_vars = |ident: &str| -> f64 {
        if ident == "alpha" {
            return origin_alpha_num;
        }
        let Some(comp) = RelativeComponent::from_ident(ident) else {
            return 0.0;
        };
        let Some(slot) = relative_component_index(space, comp) else {
            return 0.0;
        };
        let v = eff[slot];
        if space == RelativeSpace::Rgb {
            v * 255.0
        } else {
            v
        }
    };

    let mut out_channels = [0.0; 3];
    let mut out_missing = [false; 3];
    for i in 0..3 {
        match eval_one_relative_channel(space, i, &orig, &channels[i], ctx, &calc_vars) {
            Some(v) => out_channels[i] = clamp_relative_output(space, i, v),
            None => out_missing[i] = true,
        }
    }

    let out_alpha = match alpha {
        RelativeAlpha::None => None,
        RelativeAlpha::Origin | RelativeAlpha::Channel(RelativeComponent::Alpha) => orig.alpha,
        RelativeAlpha::Channel(comp) => {
            if let Some(slot) = relative_component_index(space, *comp) {
                if orig.missing[slot] {
                    None
                } else {
                    let raw = if space == RelativeSpace::Rgb {
                        orig.channels[slot] * 255.0
                    } else {
                        orig.channels[slot]
                    };
                    Some(censor_nan(raw).clamp(0.0, 1.0))
                }
            } else {
                Some(0.0)
            }
        }
        RelativeAlpha::Number(v) => Some(censor_nan(*v).clamp(0.0, 1.0)),
        RelativeAlpha::Percentage(p) => Some((censor_nan(*p) / 100.0).clamp(0.0, 1.0)),
        RelativeAlpha::Calc(expr) => {
            let raw = expr
                .resolve_number_with(ctx, &calc_vars)
                .or_else(|| {
                    expr.resolve_percentage_with(ctx, &calc_vars)
                        .map(|p| p / 100.0)
                })
                .unwrap_or(0.0);
            Some(censor_nan(raw).clamp(0.0, 1.0))
        }
    };

    DetailedColor {
        space: target_native,
        channels: out_channels,
        missing: out_missing,
        alpha: out_alpha,
        legacy_srgb: false,
    }
}

fn eval_one_relative_channel(
    space: RelativeSpace,
    index: usize,
    orig: &DetailedColor,
    channel: &RelativeChannel,
    ctx: &ValueContext,
    calc_vars: &dyn Fn(&str) -> f64,
) -> Option<f64> {
    let is_hue = matches!(
        (space, index),
        (RelativeSpace::Hsl | RelativeSpace::Hwb, 0)
            | (RelativeSpace::Lch | RelativeSpace::Oklch, 2)
    );
    match channel {
        RelativeChannel::None => None,
        RelativeChannel::Component(RelativeComponent::Alpha) => {
            let a = orig.alpha?;
            Some(scale_relative_number_to_native(space, index, a))
        }
        RelativeChannel::Component(comp) => {
            let slot = relative_component_index(space, *comp)?;
            if orig.missing[slot] {
                return None;
            }
            let val_in_calc_scale = if space == RelativeSpace::Rgb {
                orig.channels[slot] * 255.0
            } else {
                orig.channels[slot]
            };
            Some(scale_relative_number_to_native(
                space,
                index,
                val_in_calc_scale,
            ))
        }
        RelativeChannel::Number(v) => {
            let v = censor_nan(*v);
            if is_hue {
                Some(normalize_hue(v))
            } else {
                Some(scale_relative_number_to_native(space, index, v))
            }
        }
        RelativeChannel::Percentage(p) => {
            Some(scale_relative_pct_to_native(space, index, censor_nan(*p)))
        }
        RelativeChannel::Angle(deg) => Some(normalize_hue(*deg)),
        RelativeChannel::Calc(expr) => {
            if is_hue {
                let raw = expr
                    .resolve_angle_deg_with(ctx, calc_vars)
                    .or_else(|| expr.resolve_number_with(ctx, calc_vars))
                    .unwrap_or(0.0);
                Some(normalize_hue(raw))
            } else if let Some(n) = expr.resolve_number_with(ctx, calc_vars) {
                Some(scale_relative_number_to_native(space, index, censor_nan(n)))
            } else if let Some(p) = expr.resolve_percentage_with(ctx, calc_vars) {
                Some(scale_relative_pct_to_native(space, index, censor_nan(p)))
            } else {
                Some(0.0)
            }
        }
    }
}

fn scale_relative_number_to_native(space: RelativeSpace, index: usize, value: f64) -> f64 {
    let _ = index;
    match space {
        RelativeSpace::Rgb => value / 255.0,
        _ => value,
    }
}

fn scale_relative_pct_to_native(space: RelativeSpace, index: usize, pct: f64) -> f64 {
    match (space, index) {
        (RelativeSpace::Rgb | RelativeSpace::Color(_), _)
        | (RelativeSpace::Oklab | RelativeSpace::Oklch, 0) => pct / 100.0,
        (RelativeSpace::Lab, 1 | 2) => pct * 1.25,
        (RelativeSpace::Lch, 1) => pct * 1.5,
        (RelativeSpace::Oklab, 1 | 2) | (RelativeSpace::Oklch, 1) => pct * 0.004,
        _ => pct,
    }
}

fn clamp_relative_output(space: RelativeSpace, index: usize, value: f64) -> f64 {
    match (space, index) {
        (RelativeSpace::Lab | RelativeSpace::Lch, 0) => value.clamp(0.0, 100.0),
        (RelativeSpace::Oklab | RelativeSpace::Oklch, 0) => value.clamp(0.0, 1.0),
        (RelativeSpace::Lch | RelativeSpace::Oklch, 1) => value.max(0.0),
        (RelativeSpace::Lch | RelativeSpace::Oklch, 2)
        | (RelativeSpace::Hsl | RelativeSpace::Hwb, 0) => normalize_hue(value),
        _ => value,
    }
}

fn relative_component_index(space: RelativeSpace, component: RelativeComponent) -> Option<usize> {
    match component {
        RelativeComponent::R => match space {
            RelativeSpace::Rgb | RelativeSpace::Color(_) => Some(0),
            _ => None,
        },
        RelativeComponent::G => match space {
            RelativeSpace::Rgb | RelativeSpace::Color(_) => Some(1),
            _ => None,
        },
        RelativeComponent::B | RelativeComponent::Bb => match space {
            RelativeSpace::Rgb
            | RelativeSpace::Color(_)
            | RelativeSpace::Lab
            | RelativeSpace::Oklab
            | RelativeSpace::Hwb => Some(2),
            _ => None,
        },
        RelativeComponent::H => match space {
            RelativeSpace::Hsl | RelativeSpace::Hwb => Some(0),
            RelativeSpace::Lch | RelativeSpace::Oklch => Some(2),
            _ => None,
        },
        RelativeComponent::S => match space {
            RelativeSpace::Hsl => Some(1),
            _ => None,
        },
        RelativeComponent::L => match space {
            RelativeSpace::Hsl => Some(2),
            RelativeSpace::Lab
            | RelativeSpace::Oklab
            | RelativeSpace::Lch
            | RelativeSpace::Oklch => Some(0),
            _ => None,
        },
        RelativeComponent::W => match space {
            RelativeSpace::Hwb => Some(1),
            _ => None,
        },
        RelativeComponent::Bk => match space {
            RelativeSpace::Hwb => Some(2),
            _ => None,
        },
        RelativeComponent::A => match space {
            RelativeSpace::Lab | RelativeSpace::Oklab => Some(1),
            _ => None,
        },
        RelativeComponent::C => match space {
            RelativeSpace::Lch | RelativeSpace::Oklch => Some(1),
            _ => None,
        },
        RelativeComponent::X => match space {
            RelativeSpace::Color(_) => Some(0),
            _ => None,
        },
        RelativeComponent::Y => match space {
            RelativeSpace::Color(_) => Some(1),
            _ => None,
        },
        RelativeComponent::Z => match space {
            RelativeSpace::Color(_) => Some(2),
            _ => None,
        },
        RelativeComponent::Alpha => None,
    }
}

/// Looks up a CSS Color Level 4 system color by lowercase name.
///
/// Spec: W3C CSS Color Module Level 4 §6.2 & §6.3.
#[must_use]
pub fn lookup_system_color(lower_name: &str) -> Option<Rgba> {
    const CANVAS: Rgba = Rgba::new(1.0, 1.0, 1.0, 1.0);
    const CANVAS_TEXT: Rgba = Rgba::new(0.0, 0.0, 0.0, 1.0);
    let modern = match lower_name {
        "canvas" | "field" | "highlighttext" | "selecteditemtext" | "accentcolortext" => CANVAS,
        "canvastext" | "buttontext" | "fieldtext" | "marktext" => CANVAS_TEXT,
        "linktext" => Rgba::from_u8(0, 0, 238, 255),
        "visitedtext" => Rgba::from_u8(85, 26, 139, 255),
        "activetext" => Rgba::from_u8(255, 0, 0, 255),
        "buttonface" => Rgba::from_u8(239, 239, 239, 255),
        "buttonborder" | "graytext" | "greytext" => Rgba::from_u8(118, 118, 118, 255),
        "highlight" | "accentcolor" => Rgba::from_u8(26, 115, 232, 255),
        "selecteditem" => Rgba::from_u8(0, 102, 204, 255),
        "mark" => Rgba::from_u8(255, 255, 0, 255),
        _ => return None,
    };
    Some(modern)
}

pub(crate) fn deprecated_system_alias(lower_name: &str) -> Option<&'static str> {
    match lower_name {
        "activeborder" | "inactiveborder" | "threeddarkshadow" | "threedhighlight"
        | "threedlightshadow" | "threedshadow" | "windowframe" => Some("buttonborder"),
        "activecaption" | "appworkspace" | "background" | "inactivecaption" | "infobackground"
        | "menu" | "scrollbar" | "window" => Some("canvas"),
        "buttonhighlight" | "threedface" | "buttonshadow" => Some("buttonface"),
        "captiontext" | "infotext" | "menutext" | "windowtext" => Some("canvastext"),
        "inactivecaptiontext" => Some("graytext"),
        _ => None,
    }
}

/// Looks up a CSS Color Level 4 system color in either the light or dark color scheme.
#[must_use]
pub fn lookup_system_color_for_scheme(lower_name: &str, is_dark: bool) -> Option<Rgba> {
    let canonical = deprecated_system_alias(lower_name).unwrap_or(lower_name);
    if !is_dark {
        return lookup_system_color(canonical);
    }
    let dark = match canonical {
        "canvas" | "field" | "marktext" => Rgba::BLACK,
        "canvastext" | "buttontext" | "fieldtext" | "highlighttext" | "selecteditemtext"
        | "accentcolortext" => Rgba::WHITE,
        "linktext" => Rgba::from_u8(158, 158, 255, 255),
        "visitedtext" => Rgba::from_u8(208, 173, 240, 255),
        "activetext" => Rgba::from_u8(255, 110, 110, 255),
        "buttonface" => Rgba::from_u8(43, 43, 43, 255),
        "buttonborder" => Rgba::from_u8(133, 133, 133, 255),
        "highlight" => Rgba::from_u8(138, 180, 248, 255),
        "accentcolor" => Rgba::from_u8(26, 115, 232, 255),
        "selecteditem" => Rgba::from_u8(51, 153, 255, 255),
        "mark" => Rgba::from_u8(255, 255, 0, 255),
        "graytext" | "greytext" => Rgba::from_u8(166, 166, 166, 255),
        _ => return None,
    };
    Some(dark)
}

pub(crate) fn format_cssom_float(value: f64) -> String {
    if !value.is_finite() || value.abs() < 1e-7 {
        return "0".to_owned();
    }
    let rounded = (value * 1_000_000.0).round() / 1_000_000.0;
    if rounded.abs() < 1e-7 {
        return "0".to_owned();
    }
    let mut text = format!("{rounded:.6}");
    while text.contains('.') && (text.ends_with('0') || text.ends_with('.')) {
        text.pop();
    }
    text
}

/// Serializes an sRGB [`Rgba`] value per CSS Color Level 4 §15.1 (`rgb()` / `rgba()`).
#[must_use]
pub fn serialize_cssom_rgba(rgba: Rgba) -> String {
    let clamped = rgba.clamp();
    let [r, g, b, a_u8] = clamped.to_u8_rgba();
    let a = f64::from(clamped.a);
    if (a - 1.0).abs() < 1e-5 {
        return format!("rgb({r}, {g}, {b})");
    }
    if a <= 1e-6 {
        return format!("rgba({r}, {g}, {b}, 0)");
    }
    let alpha_str = if (a * 255.0 - f64::from(a_u8)).abs() < 1e-3 {
        let two_dp = (f64::from(a_u8) / 255.0 * 100.0).round() / 100.0;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let round_trip = (two_dp.clamp(0.0, 1.0) * 255.0).round() as u8;
        if round_trip == a_u8 {
            format_cssom_float(two_dp)
        } else {
            let three_dp = (f64::from(a_u8) / 255.0 * 1000.0).round() / 1000.0;
            format_cssom_float(three_dp)
        }
    } else {
        format_cssom_float(a)
    };
    format!("rgba({r}, {g}, {b}, {alpha_str})")
}

/// Serializes a post-`var()`-substitution CSS color token stream for CSS Typed OM
/// (`Element.prototype.computedStyleMap()`).
#[must_use]
pub fn serialize_typed_om_color(
    tokens: &[ComponentValue],
    current_color: Rgba,
    current_tokens: Option<&[ComponentValue]>,
    is_dark: bool,
) -> Option<String> {
    serialize_typed_om_color_with_context(
        tokens,
        current_color,
        current_tokens,
        is_dark,
        &ValueContext::default(),
    )
}

/// Context-aware CSS Typed OM color serializer.
#[must_use]
pub fn serialize_typed_om_color_with_context(
    tokens: &[ComponentValue],
    current_color: Rgba,
    current_tokens: Option<&[ComponentValue]>,
    is_dark: bool,
    ctx: &ValueContext,
) -> Option<String> {
    let trimmed = trim_whitespace_slice(tokens);
    if let [ComponentValue::PreservedToken(Token::Ident(ident))] = trimmed
        && ident.eq_ignore_ascii_case("currentcolor")
    {
        return Some("currentcolor".to_owned());
    }
    if let [ComponentValue::Function { name, value }] = trimmed {
        let lower = name.to_ascii_lowercase();
        if lower == "light-dark" {
            let parts = split_top_level_commas(value);
            if parts.len() == 2 {
                let branch = if is_dark { parts[1] } else { parts[0] };
                return serialize_typed_om_color_with_context(
                    branch,
                    current_color,
                    current_tokens,
                    is_dark,
                    ctx,
                );
            }
        }
        if let Ok(CssColor::Relative { space, origin, .. }) =
            parse_color_from_values_with_context(trimmed, ctx)
            && relative_origin_uses_currentcolor_in_scheme(&origin, is_dark)
        {
            return serialize_unresolved_relative_typed_om(&lower, space, value, is_dark);
        }
        if let Ok(CssColor::AlphaFrom { origin, .. }) =
            parse_color_from_values_with_context(trimmed, ctx)
            && relative_origin_uses_currentcolor_in_scheme(&origin, is_dark)
        {
            return serialize_unresolved_alpha_typed_om(value, is_dark);
        }
    }
    serialize_cssom_color_with_context(tokens, current_color, current_tokens, is_dark, ctx)
}

fn relative_origin_uses_currentcolor_in_scheme(color: &CssColor, is_dark: bool) -> bool {
    match color {
        CssColor::CurrentColor => true,
        CssColor::LightDark { light, dark } => {
            if is_dark {
                relative_origin_uses_currentcolor_in_scheme(dark, is_dark)
            } else {
                relative_origin_uses_currentcolor_in_scheme(light, is_dark)
            }
        }
        CssColor::ColorMix { items, .. } => items
            .iter()
            .any(|(c, _)| relative_origin_uses_currentcolor_in_scheme(c, is_dark)),
        CssColor::ColorLayers { layers, .. } => layers
            .iter()
            .any(|c| relative_origin_uses_currentcolor_in_scheme(c, is_dark)),
        CssColor::ContrastColor { base } => {
            relative_origin_uses_currentcolor_in_scheme(base, is_dark)
        }
        CssColor::Relative { origin, .. } | CssColor::AlphaFrom { origin, .. } => {
            relative_origin_uses_currentcolor_in_scheme(origin, is_dark)
        }
        CssColor::Srgb(_) | CssColor::Space { .. } | CssColor::Authored(_) => false,
    }
}

fn serialize_unresolved_alpha_typed_om(args: &[ComponentValue], is_dark: bool) -> Option<String> {
    let (items, alpha_cv) = split_space_slash_args(args).ok()?;
    if items.len() != 2 {
        return None;
    }
    let origin_str = serialize_unresolved_color_token(items[1], is_dark);
    let alpha_str = serialize_relative_arg_token(alpha_cv?, &["alpha"]);
    Some(format!("alpha(from {origin_str} / {alpha_str})"))
}

fn serialize_unresolved_relative_typed_om(
    fn_lower: &str,
    space: RelativeSpace,
    args: &[ComponentValue],
    is_dark: bool,
) -> Option<String> {
    let (items, alpha_cv) = split_space_slash_args(args).ok()?;
    let (origin_cv, space_prefix, chan_slice) = if let RelativeSpace::Color(sp) = space {
        if items.len() != 6 {
            return None;
        }
        (items[1], Some(sp.css_name()), &items[3..6])
    } else {
        if items.len() != 5 {
            return None;
        }
        (items[1], None, &items[2..5])
    };
    let vars = space.allowed_channel_vars();
    let origin_str = serialize_unresolved_color_token(origin_cv, is_dark);
    let c0 = serialize_relative_arg_token(chan_slice[0], vars);
    let c1 = serialize_relative_arg_token(chan_slice[1], vars);
    let c2 = serialize_relative_arg_token(chan_slice[2], vars);
    let canonical_fn = match fn_lower {
        "rgba" => "rgb",
        "hsla" => "hsl",
        other => other,
    };
    let mut body = if let Some(sp) = space_prefix {
        format!("from {origin_str} {sp} {c0} {c1} {c2}")
    } else {
        format!("from {origin_str} {c0} {c1} {c2}")
    };
    if let Some(acv) = alpha_cv {
        body.push_str(" / ");
        body.push_str(&serialize_relative_arg_token(acv, vars));
    }
    Some(format!("{canonical_fn}({body})"))
}

fn serialize_unresolved_color_token(cv: &ComponentValue, is_dark: bool) -> String {
    match cv {
        ComponentValue::PreservedToken(Token::Ident(ident)) => ident.to_ascii_lowercase(),
        ComponentValue::Function { name, value } if name.eq_ignore_ascii_case("light-dark") => {
            let parts = split_top_level_commas(value);
            if parts.len() == 2 {
                let branch = trim_whitespace_slice(if is_dark { parts[1] } else { parts[0] });
                if let [single] = branch {
                    return serialize_unresolved_color_token(single, is_dark);
                }
            }
            crate::parser::serialize_component_values(std::slice::from_ref(cv))
        }
        other => canonical_specified_color_value(std::slice::from_ref(other))
            .unwrap_or_else(|| crate::parser::serialize_component_values(std::slice::from_ref(cv))),
    }
}

fn serialize_relative_arg_token(cv: &ComponentValue, vars: &[&str]) -> String {
    match cv {
        ComponentValue::PreservedToken(Token::Ident(ident)) => ident.to_ascii_lowercase(),
        ComponentValue::Function { name, value } => {
            let lower = name.to_ascii_lowercase();
            if matches!(lower.as_str(), "sibling-index" | "sibling-count")
                && trim_whitespace_slice(value).is_empty()
            {
                return "1".to_owned();
            }
            if let Ok(expr) = CalcExpr::parse_function_with_vars(name, value, vars) {
                return expr.serialize_canonical();
            }
            crate::parser::serialize_component_values(std::slice::from_ref(cv))
        }
        _ => crate::parser::serialize_component_values(std::slice::from_ref(cv)),
    }
}

/// Serializes a post-`var()`-substitution CSS color token stream into its canonical
/// CSSOM computed-value string.
///
/// Spec: W3C CSS Color Module Level 4 §15 & Level 5 §3–§6.
#[must_use]
pub fn serialize_cssom_color(
    tokens: &[ComponentValue],
    current_color: Rgba,
    current_tokens: Option<&[ComponentValue]>,
    is_dark: bool,
) -> Option<String> {
    serialize_cssom_color_with_context(
        tokens,
        current_color,
        current_tokens,
        is_dark,
        &ValueContext::default(),
    )
}

/// Context-aware CSSOM computed-value color serializer (`Window.getComputedStyle`).
#[must_use]
pub fn serialize_cssom_color_with_context(
    tokens: &[ComponentValue],
    current_color: Rgba,
    current_tokens: Option<&[ComponentValue]>,
    is_dark: bool,
    ctx: &ValueContext,
) -> Option<String> {
    let trimmed = trim_whitespace_slice(tokens);
    match trimmed {
        [ComponentValue::PreservedToken(Token::Ident(ident))] => {
            let lower = ident.to_ascii_lowercase();
            if lower == "currentcolor" {
                if let Some(ct) = current_tokens {
                    let ct_trimmed = trim_whitespace_slice(ct);
                    if !matches!(
                        ct_trimmed,
                        [ComponentValue::PreservedToken(Token::Ident(i))] if i.eq_ignore_ascii_case("currentcolor")
                    ) {
                        return serialize_cssom_color_with_context(
                            ct_trimmed,
                            current_color,
                            None,
                            is_dark,
                            ctx,
                        );
                    }
                }
                return Some(serialize_cssom_rgba(current_color));
            }
            if lower == "transparent" {
                return Some("rgba(0, 0, 0, 0)".to_owned());
            }
            if let Some(sys) = lookup_system_color_for_scheme(&lower, is_dark) {
                return Some(serialize_cssom_rgba(sys));
            }
            lookup_named_color(&lower).map(serialize_cssom_rgba)
        }
        [ComponentValue::PreservedToken(Token::Hash { .. })] => {
            let parsed = parse_color_from_values_with_context(trimmed, ctx).ok()?;
            Some(serialize_cssom_rgba(parsed.resolve_with_context(
                current_color,
                is_dark,
                ctx,
            )))
        }
        [ComponentValue::Function { name, value }] => {
            if name.eq_ignore_ascii_case("light-dark") {
                let parts = split_top_level_commas(value);
                if parts.len() == 2 {
                    let branch = if is_dark { parts[1] } else { parts[0] };
                    return serialize_cssom_color_with_context(
                        branch,
                        current_color,
                        current_tokens,
                        is_dark,
                        ctx,
                    );
                }
            }
            let current_detailed = current_tokens
                .and_then(|ct| {
                    let ct_trimmed = trim_whitespace_slice(ct);
                    if matches!(
                        ct_trimmed,
                        [ComponentValue::PreservedToken(Token::Ident(i))] if i.eq_ignore_ascii_case("currentcolor")
                    ) {
                        None
                    } else {
                        eval_token_detailed(ct_trimmed, current_color, is_dark, ctx)
                    }
                })
                .unwrap_or_else(|| DetailedColor::from_rgba_legacy(current_color));
            let parsed = parse_color_from_values_with_context(trimmed, ctx).ok()?;
            let d =
                eval_with_detailed_current(&parsed, current_detailed, current_color, is_dark, ctx);
            Some(d.serialize_computed())
        }
        _ => None,
    }
}

fn eval_token_detailed(
    tokens: &[ComponentValue],
    current_color: Rgba,
    is_dark: bool,
    ctx: &ValueContext,
) -> Option<DetailedColor> {
    if let [ComponentValue::PreservedToken(Token::Ident(ident))] = tokens
        && let Some(sys) = lookup_system_color_for_scheme(&ident.to_ascii_lowercase(), is_dark)
    {
        return Some(DetailedColor::from_rgba_legacy(sys));
    }
    let parsed = parse_color_from_values_with_context(tokens, ctx).ok()?;
    Some(parsed.eval_detailed_with_context(current_color, is_dark, ctx))
}

fn eval_with_detailed_current(
    color: &CssColor,
    current_detailed: DetailedColor,
    current_rgba: Rgba,
    is_dark: bool,
    ctx: &ValueContext,
) -> DetailedColor {
    match color {
        CssColor::CurrentColor => current_detailed,
        CssColor::LightDark { light, dark } => {
            let branch = if is_dark { dark } else { light };
            eval_with_detailed_current(branch, current_detailed, current_rgba, is_dark, ctx)
        }
        CssColor::ColorMix {
            space,
            hue_method,
            items,
        } => {
            let resolved: Vec<(DetailedColor, Option<f64>)> = items
                .iter()
                .map(|(c, p)| {
                    (
                        eval_with_detailed_current(c, current_detailed, current_rgba, is_dark, ctx),
                        *p,
                    )
                })
                .collect();
            mix_variadic_in_space(*space, *hue_method, &resolved)
        }
        CssColor::AlphaFrom { origin, alpha } => {
            let inner = CssColor::Authored(eval_with_detailed_current(
                origin,
                current_detailed,
                current_rgba,
                is_dark,
                ctx,
            ));
            CssColor::AlphaFrom {
                origin: Box::new(inner),
                alpha: alpha.clone(),
            }
            .eval_detailed_with_context(current_rgba, is_dark, ctx)
        }
        CssColor::Relative {
            space,
            origin,
            channels,
            alpha,
        } => {
            let inner = CssColor::Authored(eval_with_detailed_current(
                origin,
                current_detailed,
                current_rgba,
                is_dark,
                ctx,
            ));
            eval_relative_color(*space, &inner, channels, alpha, current_rgba, is_dark, ctx)
        }
        other => other.eval_detailed_with_context(current_rgba, is_dark, ctx),
    }
}

/// Looks up one of the 148 standard W3C CSS Color Level 4 named colors (lowercase ASCII).
///
/// Spec: W3C CSS Color Module Level 4 §6.1.
#[must_use]
pub fn lookup_named_color(lower_name: &str) -> Option<Rgba> {
    NAMED_COLORS
        .binary_search_by_key(&lower_name, |&(name, _)| name)
        .ok()
        .map(|idx| {
            let [r, g, b] = NAMED_COLORS[idx].1;
            Rgba::from_u8(r, g, b, 255)
        })
}

/// Complete sorted table of all 148 W3C CSS Color Level 4 named colors.
///
/// Spec: W3C CSS Color Module Level 4 §6.1.
pub const NAMED_COLORS: [(&str, [u8; 3]); 148] = [
    ("aliceblue", [240, 248, 255]),
    ("antiquewhite", [250, 235, 215]),
    ("aqua", [0, 255, 255]),
    ("aquamarine", [127, 255, 212]),
    ("azure", [240, 255, 255]),
    ("beige", [245, 245, 220]),
    ("bisque", [255, 228, 196]),
    ("black", [0, 0, 0]),
    ("blanchedalmond", [255, 235, 205]),
    ("blue", [0, 0, 255]),
    ("blueviolet", [138, 43, 226]),
    ("brown", [165, 42, 42]),
    ("burlywood", [222, 184, 135]),
    ("cadetblue", [95, 158, 160]),
    ("chartreuse", [127, 255, 0]),
    ("chocolate", [210, 105, 30]),
    ("coral", [255, 127, 80]),
    ("cornflowerblue", [100, 149, 237]),
    ("cornsilk", [255, 248, 220]),
    ("crimson", [220, 20, 60]),
    ("cyan", [0, 255, 255]),
    ("darkblue", [0, 0, 139]),
    ("darkcyan", [0, 139, 139]),
    ("darkgoldenrod", [184, 134, 11]),
    ("darkgray", [169, 169, 169]),
    ("darkgreen", [0, 100, 0]),
    ("darkgrey", [169, 169, 169]),
    ("darkkhaki", [189, 183, 107]),
    ("darkmagenta", [139, 0, 139]),
    ("darkolivegreen", [85, 107, 47]),
    ("darkorange", [255, 140, 0]),
    ("darkorchid", [153, 50, 204]),
    ("darkred", [139, 0, 0]),
    ("darksalmon", [233, 150, 122]),
    ("darkseagreen", [143, 188, 143]),
    ("darkslateblue", [72, 61, 139]),
    ("darkslategray", [47, 79, 79]),
    ("darkslategrey", [47, 79, 79]),
    ("darkturquoise", [0, 206, 209]),
    ("darkviolet", [148, 0, 211]),
    ("deeppink", [255, 20, 147]),
    ("deepskyblue", [0, 191, 255]),
    ("dimgray", [105, 105, 105]),
    ("dimgrey", [105, 105, 105]),
    ("dodgerblue", [30, 144, 255]),
    ("firebrick", [178, 34, 34]),
    ("floralwhite", [255, 250, 240]),
    ("forestgreen", [34, 139, 34]),
    ("fuchsia", [255, 0, 255]),
    ("gainsboro", [220, 220, 220]),
    ("ghostwhite", [248, 248, 255]),
    ("gold", [255, 215, 0]),
    ("goldenrod", [218, 165, 32]),
    ("gray", [128, 128, 128]),
    ("green", [0, 128, 0]),
    ("greenyellow", [173, 255, 47]),
    ("grey", [128, 128, 128]),
    ("honeydew", [240, 255, 240]),
    ("hotpink", [255, 105, 180]),
    ("indianred", [205, 92, 92]),
    ("indigo", [75, 0, 130]),
    ("ivory", [255, 255, 240]),
    ("khaki", [240, 230, 140]),
    ("lavender", [230, 230, 250]),
    ("lavenderblush", [255, 240, 245]),
    ("lawngreen", [124, 252, 0]),
    ("lemonchiffon", [255, 250, 205]),
    ("lightblue", [173, 216, 230]),
    ("lightcoral", [240, 128, 128]),
    ("lightcyan", [224, 255, 255]),
    ("lightgoldenrodyellow", [250, 250, 210]),
    ("lightgray", [211, 211, 211]),
    ("lightgreen", [144, 238, 144]),
    ("lightgrey", [211, 211, 211]),
    ("lightpink", [255, 182, 193]),
    ("lightsalmon", [255, 160, 122]),
    ("lightseagreen", [32, 178, 170]),
    ("lightskyblue", [135, 206, 250]),
    ("lightslategray", [119, 136, 153]),
    ("lightslategrey", [119, 136, 153]),
    ("lightsteelblue", [176, 196, 222]),
    ("lightyellow", [255, 255, 224]),
    ("lime", [0, 255, 0]),
    ("limegreen", [50, 205, 50]),
    ("linen", [250, 240, 230]),
    ("magenta", [255, 0, 255]),
    ("maroon", [128, 0, 0]),
    ("mediumaquamarine", [102, 205, 170]),
    ("mediumblue", [0, 0, 205]),
    ("mediumorchid", [186, 85, 211]),
    ("mediumpurple", [147, 112, 219]),
    ("mediumseagreen", [60, 179, 113]),
    ("mediumslateblue", [123, 104, 238]),
    ("mediumspringgreen", [0, 250, 154]),
    ("mediumturquoise", [72, 209, 204]),
    ("mediumvioletred", [199, 21, 133]),
    ("midnightblue", [25, 25, 112]),
    ("mintcream", [245, 255, 250]),
    ("mistyrose", [255, 228, 225]),
    ("moccasin", [255, 228, 181]),
    ("navajowhite", [255, 222, 173]),
    ("navy", [0, 0, 128]),
    ("oldlace", [253, 245, 230]),
    ("olive", [128, 128, 0]),
    ("olivedrab", [107, 142, 35]),
    ("orange", [255, 165, 0]),
    ("orangered", [255, 69, 0]),
    ("orchid", [218, 112, 214]),
    ("palegoldenrod", [238, 232, 170]),
    ("palegreen", [152, 251, 152]),
    ("paleturquoise", [175, 238, 238]),
    ("palevioletred", [219, 112, 147]),
    ("papayawhip", [255, 239, 213]),
    ("peachpuff", [255, 218, 185]),
    ("peru", [205, 133, 63]),
    ("pink", [255, 192, 203]),
    ("plum", [221, 160, 221]),
    ("powderblue", [176, 224, 230]),
    ("purple", [128, 0, 128]),
    ("rebeccapurple", [102, 51, 153]),
    ("red", [255, 0, 0]),
    ("rosybrown", [188, 143, 143]),
    ("royalblue", [65, 105, 225]),
    ("saddlebrown", [139, 69, 19]),
    ("salmon", [250, 128, 114]),
    ("sandybrown", [244, 164, 96]),
    ("seagreen", [46, 139, 87]),
    ("seashell", [255, 245, 238]),
    ("sienna", [160, 82, 45]),
    ("silver", [192, 192, 192]),
    ("skyblue", [135, 206, 235]),
    ("slateblue", [106, 90, 205]),
    ("slategray", [112, 128, 144]),
    ("slategrey", [112, 128, 144]),
    ("snow", [255, 250, 250]),
    ("springgreen", [0, 255, 127]),
    ("steelblue", [70, 130, 180]),
    ("tan", [210, 180, 140]),
    ("teal", [0, 128, 128]),
    ("thistle", [216, 191, 216]),
    ("tomato", [255, 99, 71]),
    ("turquoise", [64, 224, 208]),
    ("violet", [238, 130, 238]),
    ("wheat", [245, 222, 179]),
    ("white", [255, 255, 255]),
    ("whitesmoke", [245, 245, 245]),
    ("yellow", [255, 255, 0]),
    ("yellowgreen", [154, 205, 50]),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn computed_str(expr: &str) -> Option<String> {
        let tokens = parse_component_values_str(expr);
        serialize_cssom_color(&tokens, Rgba::BLACK, None, false)
    }

    #[test]
    fn named_colors_table_is_sorted_and_complete() {
        assert_eq!(NAMED_COLORS.len(), 148);
        for window in NAMED_COLORS.windows(2) {
            assert!(window[0].0 < window[1].0);
        }
        assert_eq!(
            lookup_named_color("rebeccapurple").map(Rgba::to_u8_rgba),
            Some([102, 51, 153, 255])
        );
    }

    #[test]
    fn parses_hex_rgb_hsl_hwb_oklch_color_and_light_dark() -> Result<(), ColorParseError> {
        assert_eq!(
            parse_color("#f0a")?
                .resolve(Rgba::BLACK, false)
                .to_u8_rgba(),
            [255, 0, 170, 255]
        );
        assert_eq!(
            parse_color("#12345680")?
                .resolve(Rgba::BLACK, false)
                .to_u8_rgba(),
            [0x12, 0x34, 0x56, 0x80]
        );
        assert_eq!(
            parse_color("rgb(255 128 0 / 50%)")?
                .resolve(Rgba::BLACK, false)
                .to_u8_rgba(),
            [255, 128, 0, 128]
        );
        assert_eq!(
            parse_color("hsl(120deg 100% 50%)")?
                .resolve(Rgba::BLACK, false)
                .to_u8_rgba(),
            [0, 255, 0, 255]
        );
        assert_eq!(
            parse_color("hwb(0 0% 0%)")?
                .resolve(Rgba::BLACK, false)
                .to_u8_rgba(),
            [255, 0, 0, 255]
        );
        assert_eq!(
            parse_color("oklab(100% 0 0)")?
                .resolve(Rgba::BLACK, false)
                .to_u8_rgba(),
            [255, 255, 255, 255]
        );
        assert_eq!(
            parse_color("oklch(0% 0 0)")?
                .resolve(Rgba::BLACK, false)
                .to_u8_rgba(),
            [0, 0, 0, 255]
        );

        let ld = parse_color("light-dark(#ffffff, #111111)")?;
        assert_eq!(
            ld.resolve(Rgba::BLACK, false).to_u8_rgba(),
            [255, 255, 255, 255]
        );
        assert_eq!(
            ld.resolve(Rgba::BLACK, true).to_u8_rgba(),
            [0x11, 0x11, 0x11, 255]
        );

        let p3 = parse_color("color(display-p3 1 0 0)")?;
        assert_eq!(
            p3.resolve(Rgba::BLACK, false).to_u8_rgba(),
            [255, 0, 0, 255]
        );
        Ok(())
    }

    #[test]
    fn roundtrips_srgb_oklab_oklch_and_color_mix() -> Result<(), ColorParseError> {
        let orig = Rgba::from_u8(42, 130, 220, 255);
        let roundtrip = orig.to_oklch().to_oklab().to_srgb().to_u8_rgba();
        assert_eq!(roundtrip, [42, 130, 220, 255]);

        let mixed = parse_color("color-mix(in srgb, red 50%, blue 50%)")?
            .resolve(Rgba::BLACK, false)
            .to_u8_rgba();
        assert_eq!(mixed, [128, 0, 128, 255]);

        let oklch_mix = parse_color("color-mix(in oklch shorter hue, #ff0000 50%, #0000ff)")?
            .resolve(Rgba::BLACK, false);
        assert!(oklch_mix.a > 0.99);
        assert!(oklch_mix.r > 0.3 && oklch_mix.b > 0.3);
        Ok(())
    }

    #[test]
    fn xyz_d50_green_matches_the_wpt_srgb_literal() -> Result<(), ColorParseError> {
        let xyz = parse_color("color(xyz-d50 0 1 0)")?
            .resolve(Rgba::BLACK, false)
            .to_u8_rgba();
        let literal = parse_color("color(srgb -1.20716 1.3163 -0.489014)")?
            .resolve(Rgba::BLACK, false)
            .to_u8_rgba();
        assert_eq!(xyz, literal);
        assert_eq!(xyz, [0, 255, 0, 255]);
        Ok(())
    }

    #[test]
    fn lightness_endpoints_map_to_black_and_white() -> Result<(), ColorParseError> {
        for expr in ["lch(100% 110 60)", "oklch(100% 110 60)"] {
            assert_eq!(
                parse_color(expr)?.resolve(Rgba::BLACK, false).to_u8_rgba(),
                [255, 255, 255, 255],
                "{expr}"
            );
        }
        for expr in ["lch(0% 110 60)", "oklch(0% 1.1 60)"] {
            assert_eq!(
                parse_color(expr)?.resolve(Rgba::BLACK, false).to_u8_rgba(),
                [0, 0, 0, 255],
                "{expr}"
            );
        }
        Ok(())
    }

    #[test]
    fn color_mix_non_srgb_matches_the_wpt_literals() -> Result<(), ColorParseError> {
        let cases = [
            ("color-mix(in xyz, red, green)", [188, 92, 0, 255]),
            ("color-mix(in lab, red, green)", [161, 108, 0, 255]),
            ("color-mix(in lch, red, green)", [145, 116, 0, 255]),
            ("color-mix(in xyz, red, green 90%)", [89, 122, 0, 255]),
            ("color-mix(in lab, red, green 90%)", [65, 126, 0, 255]),
            ("color-mix(in lch, red, green 90%)", [49, 128, 0, 255]),
            ("color-mix(in xyz, red 90%, green)", [243, 40, 0, 255]),
            ("color-mix(in lab, red 90%, green)", [237, 55, 0, 255]),
            ("color-mix(in lch, red 90%, green)", [235, 59, 0, 255]),
        ];
        for (expr, expected) in cases {
            let got = parse_color(expr)?.resolve(Rgba::BLACK, false).to_u8_rgba();
            assert_eq!(got, expected, "{expr}");
        }
        Ok(())
    }

    #[test]
    fn resolve_quantizes_legacy_srgb_channels_to_the_8bit_grid() -> Result<(), ColorParseError> {
        let green = parse_color("hsl(120, 100%, 25%)")?.resolve(Rgba::BLACK, false);
        assert_eq!(green, Rgba::from_u8(0, 128, 0, 255));

        let cases = [
            ("hsl(120 0% 50%)", [128, 128, 128, 255]),
            ("hsl(0, 100%, 25%)", [128, 0, 0, 255]),
            ("hsl(30, 12.5%, 50%)", [143, 128, 112, 255]),
            ("rgb(50%, 50%, 50%)", [128, 128, 128, 255]),
        ];
        for (expr, expected) in cases {
            let got = parse_color(expr)?.resolve(Rgba::BLACK, false);
            assert_eq!(got.to_u8_rgba(), expected, "{expr}");
            assert_eq!(
                got,
                Rgba::from_u8(expected[0], expected[1], expected[2], expected[3]),
                "{expr} must land exactly on the 8-bit grid"
            );
        }
        Ok(())
    }

    #[test]
    fn resolve_quantization_is_identity_for_on_grid_hex_channels() -> Result<(), ColorParseError> {
        for i in 0..=255_u8 {
            let expr = format!("#{i:02x}{i:02x}{i:02x}");
            let got = parse_color(&expr)?.resolve(Rgba::BLACK, false);
            assert_eq!(got, Rgba::from_u8(i, i, i, 255), "{expr}");
        }
        Ok(())
    }

    #[test]
    fn resolve_quantization_preserves_alpha() -> Result<(), ColorParseError> {
        let got = parse_color("hsla(120, 100%, 25%, 0.5)")?.resolve(Rgba::BLACK, false);
        assert_eq!(got.r, 0.0);
        assert_eq!(got.g, Rgba::from_u8(0, 128, 0, 255).g);
        assert_eq!(got.b, 0.0);
        assert_eq!(got.a, 0.5_f32);
        Ok(())
    }

    #[test]
    fn resolve_does_not_quantize_relative_hsl_colors() -> Result<(), ColorParseError> {
        let got = parse_color("hsl(from hsl(120 100% 25%) h s l)")?.resolve(Rgba::BLACK, false);
        assert_eq!(got.to_u8_rgba(), [0, 128, 0, 255]);
        assert_ne!(got.g, Rgba::from_u8(0, 128, 0, 255).g);
        Ok(())
    }

    #[test]
    fn neutral_white_preserves_powerless_hue_after_chromatic_adaptation() {
        assert_eq!(
            computed_str("color-mix(in hsl, lch(100% 0 0), blue)").as_deref(),
            Some("color(srgb 0.625 0.625 0.875)")
        );
    }

    #[test]
    fn none_powerless_and_alpha_from_conformance() {
        assert_eq!(
            computed_str("alpha(from red / 0.5)").as_deref(),
            Some("color(srgb 1 0 0 / 0.5)")
        );
        assert_eq!(
            computed_str("alpha(from rgb(none none none / none) / alpha)").as_deref(),
            Some("color(srgb none none none / none)")
        );
        assert_eq!(
            computed_str("hsl(from hwb(180 none none) h s l)").as_deref(),
            Some("hsl(180 none none)")
        );
        assert_eq!(
            computed_str("hsl(from hwb(180 49.999% 50%) h s l)").as_deref(),
            Some("hsl(none 0% 49.999%)")
        );
        assert_eq!(
            computed_str("color-mix(in srgb, red 0%, blue 0%)").as_deref(),
            Some("color(srgb 0.5 0 0.5 / 0)")
        );
    }
}
