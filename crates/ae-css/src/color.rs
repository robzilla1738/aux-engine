//! CSS Color Level 4, 5, and 6 parser, wide-gamut color-space conversions,
//! `color-mix()`, `light-dark()`, and `color-layers()`.
//!
//! Spec: W3C CSS Color Module Level 4, Level 5, and Level 6 §3.

use std::fmt;

use crate::parser::{
    ComponentValue, parse_component_values_str, split_top_level_commas, trim_whitespace_slice,
};
use crate::tokenizer::Token;
use crate::values::{AngleUnit, CalcExpr};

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

/// Quantizes one sRGB channel to the 8-bit grid and back to `[0.0, 1.0]`.
///
/// Spec: CSS Color Module Level 4 §7.1 (legacy `hsl()`/`hsla()` convert to
/// sRGB) and §15 (legacy sRGB colors serialize rounded to 8-bit integers).
fn quantize_srgb_channel(v: f32) -> f32 {
    f32::from(float_to_u8(v)) / 255.0
}

#[allow(clippy::cast_possible_truncation)]
const fn f64_to_f32(v: f64) -> f32 {
    v as f32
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
        let h = if c < 1e-6 {
            None
        } else {
            Some(normalize_hue(self.b.atan2(self.a).to_degrees()))
        };
        Oklch {
            l: self.l,
            c,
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

    /// Converts Oklab to gamut-mapped sRGB [`Rgba`], preserving lightness and hue while reducing
    /// chroma smoothly until inside the sRGB gamut.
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
        // Binary search chroma in [0, self.c] keeping L and H fixed.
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

/// Parsed CSS Color Level 4 / 5 value preserving wide-gamut fidelity and dynamic color functions.
#[derive(Debug, Clone, PartialEq)]
pub enum CssColor {
    /// Resolved sRGB color.
    Srgb(Rgba),
    /// Wide-gamut color stored in its native predefined space or XYZ-D65.
    Space {
        /// Predefined color space.
        space: PredefinedColorSpace,
        /// Three color components (unclamped).
        channels: [f64; 3],
        /// Alpha (`0.0..=1.0`).
        alpha: f64,
    },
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
    /// Color wrapper carrying CSS Color 4 §4.4 missing-component (`none`) flags
    /// for interpolation carry-forward and CSSOM serialization.
    WithMissing {
        /// Underlying parsed color (with `none` channels treated as `0.0`).
        inner: Box<Self>,
        /// Whether the alpha channel was explicitly `none`.
        missing_alpha: bool,
        /// Whether a polar hue channel was explicitly `none`.
        missing_hue: bool,
    },
    /// `contrast-color(<color>)`: opaque black or white, whichever contrasts more
    /// with the resolved base color (CSS Color Level 5 §6).
    ContrastColor {
        /// Base color the contrast is computed against.
        base: Box<Self>,
    },
    /// `color-layers([<blend-mode>,]? <color>#)` (CSS Color Level 6 §3).
    ///
    /// Layers are top-first. The composited used value is produced by
    /// [`crate::color_layers::composite_layers`].
    ColorLayers {
        /// Blend mode applied as each upper layer is placed over the stack beneath it.
        blend: crate::color_layers::LayerBlend,
        /// Colors from top to bottom. At least one after a successful parse.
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

/// A channel reference inside a relative color.
///
/// Spec: W3C CSS Color Module Level 5 §4.1 (`r`, `g`, `b`, `h`, `s`, `l`, `w`,
/// `x`, `y`, `z`, `c`, `a`, `alpha` component references).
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
            "bk" | "black" => Some(Self::Bk),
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
                // `b` parses as `B` and means blackness in `hwb()`.
                matches!(self, Self::H | Self::W | Self::Bk | Self::B | Self::Alpha)
            }
            RelativeSpace::Lab | RelativeSpace::Oklab => {
                // `b` parses as `B` and means the b-axis in Lab spaces.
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

/// Arithmetic expression inside a relative-color channel (`calc()`, `min()`, `max()`, `clamp()`),
/// supporting origin channel keywords (`r`, `g`, `b`, `h`, `s`, `l`, `c`, `alpha`, ...).
///
/// Spec: W3C CSS Color Module Level 5 §4.1.
#[derive(Debug, Clone, PartialEq)]
pub enum RelativeCalcExpr {
    /// Numeric literal (or angle converted to degrees).
    Number(f64),
    /// Origin channel or `alpha` keyword.
    Channel(RelativeComponent),
    /// `lhs + rhs`
    Add(Box<Self>, Box<Self>),
    /// `lhs - rhs`
    Sub(Box<Self>, Box<Self>),
    /// `lhs * rhs`
    Mul(Box<Self>, Box<Self>),
    /// `lhs / rhs`
    Div(Box<Self>, Box<Self>),
    /// `min(...)`
    Min(Vec<Self>),
    /// `max(...)`
    Max(Vec<Self>),
    /// `clamp(min, val, max)`
    Clamp(Box<Self>, Box<Self>, Box<Self>),
}

/// One channel of a relative color: an origin-component reference, a literal value,
/// a math expression referencing origin channels, or `none`.
///
/// Spec: W3C CSS Color Module Level 5 §4.
#[derive(Debug, Clone, PartialEq)]
pub enum RelativeChannel {
    /// Origin component reference (`r`, `h`, ...).
    Component(RelativeComponent),
    /// Literal `<number>` (interpreted per space, mirroring the absolute grammar).
    Number(f64),
    /// Literal `<percentage>` (stored as written, e.g. `50` for `50%`).
    Percentage(f64),
    /// Literal `<angle>` in degrees.
    Angle(f64),
    /// Math expression (`calc()`, `min()`, `max()`, `clamp()`) using origin channel keywords.
    Calc(Box<RelativeCalcExpr>),
    /// `none` keyword.
    None,
}

/// Alpha of a relative color.
///
/// Spec: W3C CSS Color Module Level 5 §4 (an omitted alpha keeps the origin's alpha).
#[derive(Debug, Clone, PartialEq)]
pub enum RelativeAlpha {
    /// Keep the origin color's alpha (no `/ <alpha>` present).
    Origin,
    /// Literal `<number>` alpha (`0.0..=1.0`, clamped).
    Number(f64),
    /// Literal `<percentage>` alpha (stored as written).
    Percentage(f64),
    /// `alpha` component reference.
    Component,
    /// Math expression referencing origin channel keywords / `alpha`.
    Calc(Box<RelativeCalcExpr>),
    /// `none` keyword (transparent / missing).
    None,
}

#[derive(Debug, Clone, Copy)]
struct DetailedXyz {
    xyz: [f64; 3],
    alpha: Option<f64>,
    missing_hue: bool,
}

impl CssColor {
    /// Whether this color (or any nested color) references `currentcolor`.
    ///
    /// Spec: W3C CSS Color Module Level 4 §4.4 — such colors must resolve against
    /// the element's own computed `color`, which is only known after the
    /// cascade, so the style layer defers them instead of baking black in.
    #[must_use]
    pub fn uses_currentcolor(&self) -> bool {
        match self {
            Self::Srgb(_) | Self::Space { .. } => false,
            Self::CurrentColor => true,
            Self::WithMissing { inner, .. } => inner.uses_currentcolor(),
            Self::LightDark { light, dark } => {
                light.uses_currentcolor() || dark.uses_currentcolor()
            }
            Self::ColorMix { items, .. } => items.iter().any(|(c, _)| c.uses_currentcolor()),
            Self::ColorLayers { layers, .. } => layers.iter().any(Self::uses_currentcolor),
            Self::ContrastColor { base } => base.uses_currentcolor(),
            Self::Relative { origin, .. } => origin.uses_currentcolor(),
        }
    }

    /// Whether resolving this color depends on the element's `color-scheme` (`light-dark()`).
    #[must_use]
    pub fn uses_light_dark(&self) -> bool {
        match self {
            Self::Srgb(_) | Self::Space { .. } | Self::CurrentColor => false,
            Self::WithMissing { inner, .. } => inner.uses_light_dark(),
            Self::LightDark { .. } => true,
            Self::ColorMix { items, .. } => items.iter().any(|(c, _)| c.uses_light_dark()),
            Self::ColorLayers { layers, .. } => layers.iter().any(Self::uses_light_dark),
            Self::ContrastColor { base } => base.uses_light_dark(),
            Self::Relative { origin, .. } => origin.uses_light_dark(),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn eval_detailed(&self, current_color: Rgba, is_dark: bool) -> DetailedXyz {
        match self {
            Self::Srgb(rgba) => {
                let lin = [
                    srgb_to_linear(f64::from(rgba.r)),
                    srgb_to_linear(f64::from(rgba.g)),
                    srgb_to_linear(f64::from(rgba.b)),
                ];
                DetailedXyz {
                    xyz: linear_srgb_to_xyz_d65(lin),
                    alpha: Some(f64::from(rgba.a)),
                    missing_hue: false,
                }
            }
            Self::Space {
                space,
                channels,
                alpha,
            } => DetailedXyz {
                xyz: space_to_xyz_d65(*space, *channels),
                alpha: Some(*alpha),
                missing_hue: false,
            },
            Self::WithMissing {
                inner,
                missing_alpha,
                missing_hue,
            } => {
                let mut d = inner.eval_detailed(current_color, is_dark);
                if *missing_alpha {
                    d.alpha = None;
                }
                if *missing_hue {
                    d.missing_hue = true;
                }
                d
            }
            Self::CurrentColor => Self::Srgb(current_color).eval_detailed(current_color, is_dark),
            Self::LightDark { light, dark } => {
                if is_dark {
                    dark.eval_detailed(current_color, is_dark)
                } else {
                    light.eval_detailed(current_color, is_dark)
                }
            }
            Self::ColorMix {
                space,
                hue_method,
                items,
            } => {
                let resolved: Vec<(DetailedXyz, Option<f64>)> = items
                    .iter()
                    .map(|(c, p)| (c.eval_detailed(current_color, is_dark), *p))
                    .collect();
                mix_variadic_in_space(*space, *hue_method, &resolved)
            }
            Self::ContrastColor { base } => {
                let resolved = base.resolve(current_color, is_dark);
                DetailedXyz {
                    xyz: contrast_xyz(resolved),
                    alpha: Some(f64::from(resolved.a)),
                    missing_hue: false,
                }
            }
            Self::ColorLayers { blend, layers } => {
                let resolved =
                    crate::color_layers::composite_layers(*blend, layers, current_color, is_dark);
                Self::Srgb(resolved).eval_detailed(current_color, is_dark)
            }
            Self::Relative {
                space,
                origin,
                channels,
                alpha,
            } => {
                let origin_d = origin.eval_detailed(current_color, is_dark);
                let origin_alpha = origin_d.alpha.unwrap_or(0.0);
                let origin_channels = xyz_to_relative_channels(*space, origin_d.xyz);
                let built =
                    build_relative_channels(*space, origin_channels, origin_alpha, channels);
                let is_hue_missing = matches!(
                    (space, &channels[0], &channels[2]),
                    (
                        RelativeSpace::Hsl | RelativeSpace::Hwb,
                        RelativeChannel::None,
                        _
                    ) | (
                        RelativeSpace::Lch | RelativeSpace::Oklch,
                        _,
                        RelativeChannel::None
                    )
                );
                let built_alpha = match alpha {
                    RelativeAlpha::Origin | RelativeAlpha::Component => origin_d.alpha,
                    RelativeAlpha::Number(v) => Some(v.clamp(0.0, 1.0)),
                    RelativeAlpha::Percentage(p) => Some((p / 100.0).clamp(0.0, 1.0)),
                    RelativeAlpha::Calc(expr) => Some(
                        eval_relative_calc(expr, *space, origin_channels, origin_alpha)
                            .clamp(0.0, 1.0),
                    ),
                    RelativeAlpha::None => None,
                };
                DetailedXyz {
                    xyz: relative_to_xyz_d65(*space, built),
                    alpha: built_alpha,
                    missing_hue: is_hue_missing,
                }
            }
        }
    }

    /// Resolves this color to XYZ-D65 + alpha for exact wide-gamut interpolation.
    #[must_use]
    pub fn to_xyz_d65(&self, current_color: Rgba, is_dark: bool) -> ([f64; 3], f64) {
        let d = self.eval_detailed(current_color, is_dark);
        (d.xyz, d.alpha.unwrap_or(0.0))
    }

    /// Resolves this CSS color to a used sRGB [`Rgba`].
    #[must_use]
    pub fn resolve(&self, current_color: Rgba, is_dark: bool) -> Rgba {
        match self {
            // In-gamut sRGB (hex, named, system, clamped `rgb()`) clamps
            // trivially. Out-of-gamut colors with Oklch lightness at 0 or 1
            // become black or white. Every other out-of-gamut color
            // channel-clips, which is the literal the css-color reftests paint
            // on the reference side.
            //
            // Legacy sRGB RGB channels are quantized to the 8-bit grid at
            // this used-value boundary (alpha is left untouched), so paint
            // sees the same values the 8-bit legacy serialization produces
            // rather than off-grid floats such as the exact `0.5` from
            // `hsl(120, 100%, 25%)`.
            // Spec: CSS Color Module Level 4 §7.1 (hsl-to-sRGB conversion)
            // and §15 (legacy sRGB serialization rounding).
            Self::Srgb(rgba) if in_srgb_gamut(*rgba) => {
                let clamped = rgba.clamp();
                Rgba::new(
                    quantize_srgb_channel(clamped.r),
                    quantize_srgb_channel(clamped.g),
                    quantize_srgb_channel(clamped.b),
                    clamped.a,
                )
            }
            Self::CurrentColor => current_color.clamp(),
            Self::WithMissing { inner, .. } => inner.resolve(current_color, is_dark),
            Self::ContrastColor { .. } => {
                // `to_xyz_d65` already picked the winning contrast color.
                let (xyz, alpha) = self.to_xyz_d65(current_color, is_dark);
                let lin = xyz_d65_to_linear_srgb(xyz);
                Rgba::new(
                    f64_to_f32(linear_to_srgb(lin[0])),
                    f64_to_f32(linear_to_srgb(lin[1])),
                    f64_to_f32(linear_to_srgb(lin[2])),
                    f64_to_f32(alpha.clamp(0.0, 1.0)),
                )
                .clamp()
            }
            Self::LightDark { light, dark } => {
                if is_dark {
                    dark.resolve(current_color, is_dark)
                } else {
                    light.resolve(current_color, is_dark)
                }
            }
            Self::ColorLayers { blend, layers } => {
                crate::color_layers::composite_layers(*blend, layers, current_color, is_dark)
            }
            Self::Space { .. } | Self::ColorMix { .. } | Self::Relative { .. } | Self::Srgb(_) => {
                let (xyz, alpha) = self.to_xyz_d65(current_color, is_dark);
                let alpha = f64_to_f32(alpha.clamp(0.0, 1.0));
                let [l, _, _] = xyz_d65_to_oklab(xyz);
                // CSS Color 4 gamut mapping: Oklch L of 0 or 1 has no chroma to
                // keep, so the used color is black or white (WPT `lch-009`,
                // `lch-010`, `oklch-009`, `oklch-010`).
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
        if let Self::Space {
            space: PredefinedColorSpace::DisplayP3,
            channels,
            alpha,
        } = self
            && channels.iter().all(|c| (-1e-5..=1.0 + 1e-5).contains(c))
        {
            return [
                float_to_u8(f64_to_f32(channels[0])),
                float_to_u8(f64_to_f32(channels[1])),
                float_to_u8(f64_to_f32(channels[2])),
                float_to_u8(f64_to_f32(*alpha)),
            ];
        }
        let (xyz, alpha) = self.to_xyz_d65(current_color, is_dark);
        gamut_map_xyz_to_u8(xyz, alpha, PredefinedColorSpace::DisplayP3)
    }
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
/// Spec: W3C CSS Color Module Level 4 §4–§10 & Level 5 §3–§5.
///
/// # Errors
/// Returns [`ColorParseError`] if the component values do not form a valid CSS color.
pub fn parse_color_from_values(values: &[ComponentValue]) -> Result<CssColor, ColorParseError> {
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
            if let Some(target) = deprecated_system_alias(&lower) {
                // Deprecated system colors compute to their modern alias, so
                // `@supports (color: <deprecated>)` holds and the used value
                // matches the modern keyword exactly.
                if let Some(system) = lookup_system_color(target) {
                    return Ok(CssColor::Srgb(system));
                }
            }
            lookup_named_color(&lower)
                .map(CssColor::Srgb)
                .ok_or(ColorParseError::UnknownColor)
        }
        [ComponentValue::Function { name, value }] => parse_color_function(name, value),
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

fn parse_color_function(name: &str, args: &[ComponentValue]) -> Result<CssColor, ColorParseError> {
    match name.to_ascii_lowercase().as_str() {
        "rgb" | "rgba" => parse_rgb_fn(args),
        "hsl" | "hsla" => parse_hsl_fn(args),
        "hwb" => parse_hwb_fn(args),
        "lab" => parse_lab_fn(args),
        "lch" => parse_lch_fn(args),
        "oklab" => parse_oklab_fn(args),
        "oklch" => parse_oklch_fn(args),
        "color" => parse_color_space_fn(args),
        "color-mix" => parse_color_mix_fn(args),
        "color-layers" => crate::color_layers::parse_color_layers(args),
        "light-dark" => parse_light_dark_fn(args),
        "contrast-color" => parse_contrast_color_fn(args),
        _ => Err(ColorParseError::UnknownColor),
    }
}

/// Whether this component value is the `from` keyword starting a relative color.
fn is_from_keyword(cv: &ComponentValue) -> bool {
    matches!(cv, ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("from"))
}

fn relative_pct_number_scale(space: RelativeSpace, index: Option<usize>) -> Option<f64> {
    let Some(idx) = index else {
        return Some(1.0);
    };
    match (space, idx) {
        (RelativeSpace::Hsl | RelativeSpace::Hwb, 0)
        | (RelativeSpace::Lch | RelativeSpace::Oklch, 2) => None,
        (RelativeSpace::Rgb, _) => Some(255.0),
        (RelativeSpace::Hsl | RelativeSpace::Hwb, _)
        | (RelativeSpace::Lab | RelativeSpace::Lch, 0) => Some(100.0),
        (RelativeSpace::Lab, _) => Some(125.0),
        (RelativeSpace::Lch, _) => Some(150.0),
        (RelativeSpace::Oklab | RelativeSpace::Oklch, 0) | (RelativeSpace::Color(_), _) => {
            Some(1.0)
        }
        (RelativeSpace::Oklab | RelativeSpace::Oklch, _) => Some(0.4),
    }
}

fn parse_relative_calc_fn(
    name: &str,
    args: &[ComponentValue],
    space: RelativeSpace,
    pct_scale: Option<f64>,
    allow_angle: bool,
) -> Result<RelativeCalcExpr, ColorParseError> {
    match name.to_ascii_lowercase().as_str() {
        "calc" => parse_relative_calc_sum(args, space, pct_scale, allow_angle),
        "min" => {
            let parts = split_top_level_commas(args);
            if parts.is_empty() {
                return Err(ColorParseError::InvalidSyntax);
            }
            let mut items = Vec::with_capacity(parts.len());
            for p in parts {
                items.push(parse_relative_calc_sum(p, space, pct_scale, allow_angle)?);
            }
            Ok(RelativeCalcExpr::Min(items))
        }
        "max" => {
            let parts = split_top_level_commas(args);
            if parts.is_empty() {
                return Err(ColorParseError::InvalidSyntax);
            }
            let mut items = Vec::with_capacity(parts.len());
            for p in parts {
                items.push(parse_relative_calc_sum(p, space, pct_scale, allow_angle)?);
            }
            Ok(RelativeCalcExpr::Max(items))
        }
        "clamp" => {
            let parts = split_top_level_commas(args);
            if parts.len() != 3 {
                return Err(ColorParseError::InvalidSyntax);
            }
            let lo = parse_relative_calc_sum(parts[0], space, pct_scale, allow_angle)?;
            let mid = parse_relative_calc_sum(parts[1], space, pct_scale, allow_angle)?;
            let hi = parse_relative_calc_sum(parts[2], space, pct_scale, allow_angle)?;
            Ok(RelativeCalcExpr::Clamp(
                Box::new(lo),
                Box::new(mid),
                Box::new(hi),
            ))
        }
        "sibling-index" | "sibling-count" => {
            if !trim_whitespace_slice(args).is_empty() {
                return Err(ColorParseError::InvalidSyntax);
            }
            Ok(RelativeCalcExpr::Number(1.0))
        }
        _ => Err(ColorParseError::InvalidSyntax),
    }
}

fn parse_relative_calc_sum(
    slice: &[ComponentValue],
    space: RelativeSpace,
    pct_scale: Option<f64>,
    allow_angle: bool,
) -> Result<RelativeCalcExpr, ColorParseError> {
    let trimmed = trim_whitespace_slice(slice);
    if trimmed.is_empty() {
        return Err(ColorParseError::InvalidSyntax);
    }
    let mut segments: Vec<(&[ComponentValue], Option<char>)> = Vec::new();
    let mut seg_start = 0;
    let mut pending_op: Option<char> = None;
    for (idx, cv) in trimmed.iter().enumerate() {
        if let ComponentValue::PreservedToken(Token::Delim(op @ ('+' | '-'))) = cv {
            let has_ws_before = idx > seg_start
                && matches!(
                    trimmed[idx - 1],
                    ComponentValue::PreservedToken(Token::Whitespace)
                );
            let has_ws_after = idx + 1 < trimmed.len()
                && matches!(
                    trimmed[idx + 1],
                    ComponentValue::PreservedToken(Token::Whitespace)
                );
            if !has_ws_before || !has_ws_after {
                return Err(ColorParseError::InvalidSyntax);
            }
            segments.push((&trimmed[seg_start..idx], pending_op));
            pending_op = Some(*op);
            seg_start = idx + 1;
        }
    }
    segments.push((&trimmed[seg_start..], pending_op));
    let mut iter = segments.into_iter();
    let (first_slice, _) = iter.next().ok_or(ColorParseError::InvalidSyntax)?;
    let mut acc = parse_relative_calc_product(first_slice, space, pct_scale, allow_angle)?;
    for (seg_slice, op) in iter {
        let rhs = parse_relative_calc_product(seg_slice, space, pct_scale, allow_angle)?;
        acc = match op {
            Some('+') => RelativeCalcExpr::Add(Box::new(acc), Box::new(rhs)),
            Some('-') => RelativeCalcExpr::Sub(Box::new(acc), Box::new(rhs)),
            _ => return Err(ColorParseError::InvalidSyntax),
        };
    }
    Ok(acc)
}

fn parse_relative_calc_product(
    slice: &[ComponentValue],
    space: RelativeSpace,
    pct_scale: Option<f64>,
    allow_angle: bool,
) -> Result<RelativeCalcExpr, ColorParseError> {
    let trimmed = trim_whitespace_slice(slice);
    if trimmed.is_empty() {
        return Err(ColorParseError::InvalidSyntax);
    }
    let mut segments: Vec<(&[ComponentValue], Option<char>)> = Vec::new();
    let mut seg_start = 0;
    let mut pending_op: Option<char> = None;
    for (idx, cv) in trimmed.iter().enumerate() {
        if let ComponentValue::PreservedToken(Token::Delim(op @ ('*' | '/'))) = cv {
            segments.push((&trimmed[seg_start..idx], pending_op));
            pending_op = Some(*op);
            seg_start = idx + 1;
        }
    }
    segments.push((&trimmed[seg_start..], pending_op));
    let mut iter = segments.into_iter();
    let (first_slice, _) = iter.next().ok_or(ColorParseError::InvalidSyntax)?;
    let mut acc = parse_relative_calc_atom(first_slice, space, pct_scale, allow_angle)?;
    for (seg_slice, op) in iter {
        let rhs = parse_relative_calc_atom(seg_slice, space, pct_scale, allow_angle)?;
        acc = match op {
            Some('*') => RelativeCalcExpr::Mul(Box::new(acc), Box::new(rhs)),
            Some('/') => RelativeCalcExpr::Div(Box::new(acc), Box::new(rhs)),
            _ => return Err(ColorParseError::InvalidSyntax),
        };
    }
    Ok(acc)
}

fn parse_relative_calc_atom(
    slice: &[ComponentValue],
    space: RelativeSpace,
    pct_scale: Option<f64>,
    allow_angle: bool,
) -> Result<RelativeCalcExpr, ColorParseError> {
    let trimmed = trim_whitespace_slice(slice);
    let [single] = trimmed else {
        return Err(ColorParseError::InvalidSyntax);
    };
    match single {
        ComponentValue::PreservedToken(Token::Number { value, .. }) => {
            Ok(RelativeCalcExpr::Number(*value))
        }
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
            let scale = pct_scale.ok_or(ColorParseError::InvalidSyntax)?;
            Ok(RelativeCalcExpr::Number((*value / 100.0) * scale))
        }
        ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) => {
            if !allow_angle {
                return Err(ColorParseError::InvalidSyntax);
            }
            let au = AngleUnit::from_ident(unit).ok_or(ColorParseError::InvalidSyntax)?;
            Ok(RelativeCalcExpr::Number(
                crate::values::Angle {
                    value: *value,
                    unit: au,
                }
                .to_degrees(),
            ))
        }
        ComponentValue::PreservedToken(Token::Ident(ident)) => {
            match ident.to_ascii_lowercase().as_str() {
                "pi" => Ok(RelativeCalcExpr::Number(std::f64::consts::PI)),
                "e" => Ok(RelativeCalcExpr::Number(std::f64::consts::E)),
                "infinity" => Ok(RelativeCalcExpr::Number(f64::INFINITY)),
                "-infinity" => Ok(RelativeCalcExpr::Number(f64::NEG_INFINITY)),
                "nan" => Ok(RelativeCalcExpr::Number(f64::NAN)),
                _ => {
                    let comp = RelativeComponent::from_ident(ident)
                        .ok_or(ColorParseError::InvalidSyntax)?;
                    if !comp.is_legal_in(space) {
                        return Err(ColorParseError::InvalidSyntax);
                    }
                    Ok(RelativeCalcExpr::Channel(comp))
                }
            }
        }
        ComponentValue::SimpleBlock {
            kind: crate::parser::BlockKind::Paren,
            value,
        } => parse_relative_calc_sum(value, space, pct_scale, allow_angle),
        ComponentValue::Function { name, value } => {
            parse_relative_calc_fn(name, value, space, pct_scale, allow_angle)
        }
        _ => Err(ColorParseError::InvalidSyntax),
    }
}

/// Parses one relative-color channel: an origin-component reference, a literal,
/// a math expression (`calc()`, `sibling-index()`, ...), or `none`.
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
            if let Ok(expr) = CalcExpr::parse_function(name, value) {
                if is_hue_position {
                    if let Some(degrees) = expr.resolve_angle_deg() {
                        return Ok(RelativeChannel::Angle(degrees));
                    }
                    if let Some(number) = expr.resolve_number() {
                        return Ok(RelativeChannel::Number(number));
                    }
                } else if let Some(number) = expr.resolve_number() {
                    return Ok(RelativeChannel::Number(number));
                } else if let Some(percent) = expr.resolve_percentage() {
                    return Ok(RelativeChannel::Percentage(percent));
                }
                return Err(ColorParseError::InvalidSyntax);
            }
            let pct_scale = relative_pct_number_scale(space, Some(index));
            let rel_expr = parse_relative_calc_fn(name, value, space, pct_scale, is_hue_position)?;
            Ok(RelativeChannel::Calc(Box::new(rel_expr)))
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
        Some(ComponentValue::PreservedToken(Token::Ident(s)))
            if s.eq_ignore_ascii_case("alpha") =>
        {
            Ok(RelativeAlpha::Component)
        }
        Some(ComponentValue::Function { name, value }) => {
            if let Ok(a) = parse_alpha_cv(&ComponentValue::Function {
                name: name.clone(),
                value: value.clone(),
            }) {
                return Ok(RelativeAlpha::Number(a));
            }
            let expr = parse_relative_calc_fn(name, value, space, Some(1.0), false)?;
            Ok(RelativeAlpha::Calc(Box::new(expr)))
        }
        Some(cv) => Ok(RelativeAlpha::Number(parse_alpha_cv(cv)?)),
    }
}

/// Parses `<from> <origin> <c1> <c2> <c3> [/ <alpha>]` when present.
///
/// Returns `Ok(None)` when the arguments are absolute (no leading `from`), so
/// the legacy and absolute grammars below run unchanged.
fn try_parse_relative(
    args: &[ComponentValue],
    space: RelativeSpace,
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
    let origin = parse_color_from_values(&[channels[1].clone()])?;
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

/// Spec: W3C CSS Color Module Level 5 §6 (`contrast-color(<color>)`).
fn parse_contrast_color_fn(args: &[ComponentValue]) -> Result<CssColor, ColorParseError> {
    let trimmed = trim_whitespace_slice(args);
    let [single] = trimmed else {
        return Err(ColorParseError::InvalidSyntax);
    };
    let base = parse_color_from_values(std::slice::from_ref(single))?;
    Ok(CssColor::ContrastColor {
        base: Box::new(base),
    })
}

/// Splits modern `a b c / alpha` syntax into `(channel_tokens, optional_alpha_token)`.
fn split_space_slash_args(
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

fn has_top_level_comma(args: &[ComponentValue]) -> bool {
    args.iter()
        .any(|cv| matches!(cv, ComponentValue::PreservedToken(Token::Comma)))
}

fn extract_single_cv(slice: &[ComponentValue]) -> Result<&ComponentValue, ColorParseError> {
    let trimmed = trim_whitespace_slice(slice);
    let [single] = trimmed else {
        return Err(ColorParseError::InvalidSyntax);
    };
    Ok(single)
}

fn parse_alpha_cv(cv: &ComponentValue) -> Result<f64, ColorParseError> {
    match cv {
        ComponentValue::PreservedToken(Token::Number { value, .. }) => Ok(value.clamp(0.0, 1.0)),
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
            Ok((value / 100.0).clamp(0.0, 1.0))
        }
        ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("none") => {
            Ok(0.0)
        }
        ComponentValue::Function { name, value } => {
            let expr = CalcExpr::parse_function(name, value)
                .map_err(|_| ColorParseError::InvalidSyntax)?;
            if let Some(n) = expr.resolve_number() {
                Ok(n.clamp(0.0, 1.0))
            } else if let Some(p) = expr.resolve_percentage() {
                Ok((p / 100.0).clamp(0.0, 1.0))
            } else {
                Err(ColorParseError::InvalidSyntax)
            }
        }
        _ => Err(ColorParseError::InvalidSyntax),
    }
}

fn parse_number_or_pct(cv: &ComponentValue, pct_scale: f64) -> Result<f64, ColorParseError> {
    match cv {
        ComponentValue::PreservedToken(Token::Number { value, .. }) => Ok(*value),
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
            Ok((value / 100.0) * pct_scale)
        }
        ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("none") => {
            Ok(0.0)
        }
        ComponentValue::Function { name, value } => {
            let expr = CalcExpr::parse_function(name, value)
                .map_err(|_| ColorParseError::InvalidSyntax)?;
            if let Some(n) = expr.resolve_number() {
                Ok(n)
            } else if let Some(p) = expr.resolve_percentage() {
                Ok((p / 100.0) * pct_scale)
            } else {
                Err(ColorParseError::InvalidSyntax)
            }
        }
        _ => Err(ColorParseError::InvalidSyntax),
    }
}

fn parse_hue_cv(cv: &ComponentValue) -> Result<Option<f64>, ColorParseError> {
    match cv {
        ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("none") => {
            Ok(None)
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
            if let Some(d) = expr.resolve_angle_deg() {
                Ok(Some(normalize_hue(d)))
            } else if let Some(n) = expr.resolve_number() {
                Ok(Some(normalize_hue(n)))
            } else {
                Err(ColorParseError::InvalidSyntax)
            }
        }
        _ => Err(ColorParseError::InvalidSyntax),
    }
}

/// Spec: W3C CSS Color Module Level 4 §5.1 (`rgb()` / `rgba()`).
fn parse_rgb_fn(args: &[ComponentValue]) -> Result<CssColor, ColorParseError> {
    if let Some(relative) = try_parse_relative(args, RelativeSpace::Rgb)? {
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
        // Legacy comma syntax forbids mixing numbers and percentages.
        let is_pct0 = matches!(c0, ComponentValue::PreservedToken(Token::Percentage { .. }));
        let is_pct1 = matches!(c1, ComponentValue::PreservedToken(Token::Percentage { .. }));
        let is_pct2 = matches!(c2, ComponentValue::PreservedToken(Token::Percentage { .. }));
        if is_pct0 != is_pct1 || is_pct1 != is_pct2 {
            return Err(ColorParseError::InvalidSyntax);
        }
        let r = parse_rgb_channel(c0)?;
        let g = parse_rgb_channel(c1)?;
        let b = parse_rgb_channel(c2)?;
        let a = if parts.len() == 4 {
            parse_alpha_cv(extract_single_cv(parts[3])?)?
        } else {
            1.0
        };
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
    let r = parse_rgb_channel(channels[0])?;
    let g = parse_rgb_channel(channels[1])?;
    let b = parse_rgb_channel(channels[2])?;
    let missing_alpha = alpha_cv.is_some_and(is_none_cv);
    let a = match alpha_cv {
        Some(cv) => parse_alpha_cv(cv)?,
        None => 1.0,
    };
    Ok(wrap_missing(
        CssColor::Srgb(Rgba::new(
            f64_to_f32(r),
            f64_to_f32(g),
            f64_to_f32(b),
            f64_to_f32(a),
        )),
        missing_alpha,
        false,
    ))
}

fn is_none_cv(cv: &ComponentValue) -> bool {
    matches!(cv, ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("none"))
}

fn wrap_missing(color: CssColor, missing_alpha: bool, missing_hue: bool) -> CssColor {
    if !missing_alpha && !missing_hue {
        color
    } else {
        CssColor::WithMissing {
            inner: Box::new(color),
            missing_alpha,
            missing_hue,
        }
    }
}

fn parse_rgb_channel(cv: &ComponentValue) -> Result<f64, ColorParseError> {
    let v = parse_number_or_pct(cv, 255.0)?;
    Ok((v / 255.0).clamp(0.0, 1.0))
}

/// Spec: W3C CSS Color Module Level 4 §7 (`hsl()` / `hsla()`).
fn parse_hsl_fn(args: &[ComponentValue]) -> Result<CssColor, ColorParseError> {
    if let Some(relative) = try_parse_relative(args, RelativeSpace::Hsl)? {
        return Ok(relative);
    }
    let (hue_opt, sat, light, alpha, missing_alpha) = if has_top_level_comma(args) {
        let parts = split_top_level_commas(args);
        if parts.len() != 3 && parts.len() != 4 {
            return Err(ColorParseError::InvalidSyntax);
        }
        let hue = parse_hue_cv(extract_single_cv(parts[0])?)?;
        let sat = parse_hsl_pct(extract_single_cv(parts[1])?, true)?;
        let light = parse_hsl_pct(extract_single_cv(parts[2])?, true)?;
        let alpha = if parts.len() == 4 {
            let acv = extract_single_cv(parts[3])?;
            if is_none_cv(acv) {
                return Err(ColorParseError::InvalidSyntax);
            }
            parse_alpha_cv(acv)?
        } else {
            1.0
        };
        (hue, sat, light, alpha, false)
    } else {
        let (channels, alpha_cv) = split_space_slash_args(args)?;
        if channels.len() != 3 {
            return Err(ColorParseError::InvalidSyntax);
        }
        let hue = parse_hue_cv(channels[0])?;
        let sat = parse_hsl_pct(channels[1], false)?;
        let light = parse_hsl_pct(channels[2], false)?;
        let missing_alpha = alpha_cv.is_some_and(is_none_cv);
        let alpha = match alpha_cv {
            Some(cv) => parse_alpha_cv(cv)?,
            None => 1.0,
        };
        (hue, sat, light, alpha, missing_alpha)
    };
    let hue = hue_opt.unwrap_or(0.0);
    let [red, green, blue] = hsl_to_srgb(hue, sat.max(0.0) / 100.0, light / 100.0);
    Ok(wrap_missing(
        CssColor::Srgb(Rgba::new(
            f64_to_f32(red),
            f64_to_f32(green),
            f64_to_f32(blue),
            f64_to_f32(alpha),
        )),
        missing_alpha,
        hue_opt.is_none(),
    ))
}

fn parse_hsl_pct(cv: &ComponentValue, legacy_require_pct: bool) -> Result<f64, ColorParseError> {
    if legacy_require_pct && !matches!(cv, ComponentValue::PreservedToken(Token::Percentage { .. }))
    {
        return Err(ColorParseError::InvalidSyntax);
    }
    parse_number_or_pct(cv, 100.0)
}

/// Spec: W3C CSS Color Module Level 4 §8 (`hwb()`).
fn parse_hwb_fn(args: &[ComponentValue]) -> Result<CssColor, ColorParseError> {
    if let Some(relative) = try_parse_relative(args, RelativeSpace::Hwb)? {
        return Ok(relative);
    }
    let (channels, alpha_cv) = split_space_slash_args(args)?;
    if channels.len() != 3 {
        return Err(ColorParseError::InvalidSyntax);
    }
    let hue_opt = parse_hue_cv(channels[0])?;
    let white = parse_number_or_pct(channels[1], 100.0)? / 100.0;
    let black = parse_number_or_pct(channels[2], 100.0)? / 100.0;
    let missing_alpha = alpha_cv.is_some_and(is_none_cv);
    let alpha = match alpha_cv {
        Some(cv) => parse_alpha_cv(cv)?,
        None => 1.0,
    };
    let [red, green, blue] = hwb_to_srgb(hue_opt.unwrap_or(0.0), white, black);
    Ok(wrap_missing(
        CssColor::Srgb(Rgba::new(
            f64_to_f32(red),
            f64_to_f32(green),
            f64_to_f32(blue),
            f64_to_f32(alpha),
        )),
        missing_alpha,
        hue_opt.is_none(),
    ))
}

/// Spec: W3C CSS Color Module Level 4 §9.1 (`lab()`).
fn parse_lab_fn(args: &[ComponentValue]) -> Result<CssColor, ColorParseError> {
    if let Some(relative) = try_parse_relative(args, RelativeSpace::Lab)? {
        return Ok(relative);
    }
    let (channels, alpha_cv) = split_space_slash_args(args)?;
    if channels.len() != 3 {
        return Err(ColorParseError::InvalidSyntax);
    }
    let l = parse_number_or_pct(channels[0], 100.0)?.clamp(0.0, 100.0);
    let a = parse_number_or_pct(channels[1], 125.0)?;
    let b = parse_number_or_pct(channels[2], 125.0)?;
    let missing_alpha = alpha_cv.is_some_and(is_none_cv);
    let alpha = match alpha_cv {
        Some(cv) => parse_alpha_cv(cv)?,
        None => 1.0,
    };
    let xyz_d50 = lab_to_xyz_d50([l, a, b]);
    let xyz_d65 = xyz_d50_to_d65(xyz_d50);
    Ok(wrap_missing(
        CssColor::Space {
            space: PredefinedColorSpace::XyzD65,
            channels: xyz_d65,
            alpha,
        },
        missing_alpha,
        false,
    ))
}

/// Spec: W3C CSS Color Module Level 4 §9.1 (`lch()`).
fn parse_lch_fn(args: &[ComponentValue]) -> Result<CssColor, ColorParseError> {
    if let Some(relative) = try_parse_relative(args, RelativeSpace::Lch)? {
        return Ok(relative);
    }
    let (channels, alpha_cv) = split_space_slash_args(args)?;
    if channels.len() != 3 {
        return Err(ColorParseError::InvalidSyntax);
    }
    let l = parse_number_or_pct(channels[0], 100.0)?.clamp(0.0, 100.0);
    let c = parse_number_or_pct(channels[1], 150.0)?.max(0.0);
    let h_opt = parse_hue_cv(channels[2])?;
    let h = h_opt.unwrap_or(0.0);
    let missing_alpha = alpha_cv.is_some_and(is_none_cv);
    let alpha = match alpha_cv {
        Some(cv) => parse_alpha_cv(cv)?,
        None => 1.0,
    };
    let h_rad = h.to_radians();
    let xyz_d50 = lab_to_xyz_d50([l, c * h_rad.cos(), c * h_rad.sin()]);
    let xyz_d65 = xyz_d50_to_d65(xyz_d50);
    Ok(wrap_missing(
        CssColor::Space {
            space: PredefinedColorSpace::XyzD65,
            channels: xyz_d65,
            alpha,
        },
        missing_alpha,
        h_opt.is_none(),
    ))
}

/// Spec: W3C CSS Color Module Level 4 §9.2 (`oklab()`).
fn parse_oklab_fn(args: &[ComponentValue]) -> Result<CssColor, ColorParseError> {
    if let Some(relative) = try_parse_relative(args, RelativeSpace::Oklab)? {
        return Ok(relative);
    }
    let (channels, alpha_cv) = split_space_slash_args(args)?;
    if channels.len() != 3 {
        return Err(ColorParseError::InvalidSyntax);
    }
    let l = parse_number_or_pct(channels[0], 1.0)?.clamp(0.0, 1.0);
    let a = parse_number_or_pct(channels[1], 0.4)?;
    let b = parse_number_or_pct(channels[2], 0.4)?;
    let missing_alpha = alpha_cv.is_some_and(is_none_cv);
    let alpha = match alpha_cv {
        Some(cv) => parse_alpha_cv(cv)?,
        None => 1.0,
    };
    let xyz = oklab_to_xyz_d65([l, a, b]);
    Ok(wrap_missing(
        CssColor::Space {
            space: PredefinedColorSpace::XyzD65,
            channels: xyz,
            alpha,
        },
        missing_alpha,
        false,
    ))
}

/// Spec: W3C CSS Color Module Level 4 §9.3 (`oklch()`).
fn parse_oklch_fn(args: &[ComponentValue]) -> Result<CssColor, ColorParseError> {
    if let Some(relative) = try_parse_relative(args, RelativeSpace::Oklch)? {
        return Ok(relative);
    }
    let (channels, alpha_cv) = split_space_slash_args(args)?;
    if channels.len() != 3 {
        return Err(ColorParseError::InvalidSyntax);
    }
    let l = parse_number_or_pct(channels[0], 1.0)?.clamp(0.0, 1.0);
    let c = parse_number_or_pct(channels[1], 0.4)?.max(0.0);
    let h_opt = parse_hue_cv(channels[2])?;
    let h = h_opt.unwrap_or(0.0);
    let missing_alpha = alpha_cv.is_some_and(is_none_cv);
    let alpha = match alpha_cv {
        Some(cv) => parse_alpha_cv(cv)?,
        None => 1.0,
    };
    let h_rad = h.to_radians();
    let xyz = oklab_to_xyz_d65([l, c * h_rad.cos(), c * h_rad.sin()]);
    Ok(wrap_missing(
        CssColor::Space {
            space: PredefinedColorSpace::XyzD65,
            channels: xyz,
            alpha,
        },
        missing_alpha,
        h_opt.is_none(),
    ))
}

/// Spec: W3C CSS Color Module Level 4 §10 (`color(<space> <c1> <c2> <c3> [/ <alpha>])`).
fn parse_color_space_fn(args: &[ComponentValue]) -> Result<CssColor, ColorParseError> {
    let (items, alpha_cv) = split_space_slash_args(args)?;
    // Spec: W3C CSS Color Module Level 5 §4 (`color(from <origin> <space> ...)`).
    if items.first().is_some_and(|first| is_from_keyword(first)) {
        if items.len() != 6 {
            return Err(ColorParseError::InvalidSyntax);
        }
        let origin = parse_color_from_values(&[items[1].clone()])?;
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
    let c1 = parse_number_or_pct(items[1], 1.0)?;
    let c2 = parse_number_or_pct(items[2], 1.0)?;
    let c3 = parse_number_or_pct(items[3], 1.0)?;
    let missing_alpha = alpha_cv.is_some_and(is_none_cv);
    let alpha = match alpha_cv {
        Some(cv) => parse_alpha_cv(cv)?,
        None => 1.0,
    };
    Ok(wrap_missing(
        CssColor::Space {
            space,
            channels: [c1, c2, c3],
            alpha,
        },
        missing_alpha,
        false,
    ))
}

/// Spec: W3C CSS Color Module Level 5 §5 (`light-dark(<light>, <dark>)`).
fn parse_light_dark_fn(args: &[ComponentValue]) -> Result<CssColor, ColorParseError> {
    let parts = split_top_level_commas(args);
    if parts.len() != 2 {
        return Err(ColorParseError::InvalidSyntax);
    }
    let light = parse_color_from_values(parts[0])?;
    let dark = parse_color_from_values(parts[1])?;
    Ok(CssColor::LightDark {
        light: Box::new(light),
        dark: Box::new(dark),
    })
}

fn slice_starts_with_in_keyword(slice: &[ComponentValue]) -> bool {
    matches!(
        trim_whitespace_slice(slice).first(),
        Some(ComponentValue::PreservedToken(Token::Ident(s))) if s.eq_ignore_ascii_case("in")
    )
}

/// Spec: W3C CSS Color Module Level 5 §3 (`color-mix()` — variadic 1+ colors, optional `in <space>`).
fn parse_color_mix_fn(args: &[ComponentValue]) -> Result<CssColor, ColorParseError> {
    let parts = split_top_level_commas(args);
    if parts.is_empty() {
        return Err(ColorParseError::InvalidSyntax);
    }
    let ((space, hue_method, explicit_hue), color_parts) = if slice_starts_with_in_keyword(parts[0])
    {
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
    if explicit_hue && color_parts.len() != 2 {
        return Err(ColorParseError::InvalidSyntax);
    }
    let mut items = Vec::with_capacity(color_parts.len());
    let mut explicit_sum = 0.0_f64;
    let mut missing_pct_count = 0_usize;
    for part in color_parts {
        let (c, p) = parse_mix_arg(part)?;
        if let Some(pct) = p {
            if !pct.is_finite() || !(0.0..=100.0).contains(&pct) {
                return Err(ColorParseError::InvalidMixPercentage);
            }
            explicit_sum += pct;
        } else {
            missing_pct_count += 1;
        }
        items.push((c, p));
    }
    let resolved_sum = if missing_pct_count == 0 {
        explicit_sum
    } else {
        explicit_sum + (100.0 - explicit_sum).max(0.0)
    };
    if resolved_sum <= 0.0 {
        return Err(ColorParseError::InvalidMixPercentage);
    }
    Ok(CssColor::ColorMix {
        space,
        hue_method,
        items,
    })
}

fn parse_color_interpolation_method(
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

fn parse_mix_arg(slice: &[ComponentValue]) -> Result<(CssColor, Option<f64>), ColorParseError> {
    let items: Vec<&ComponentValue> = slice
        .iter()
        .filter(|cv| !matches!(cv, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    match items.as_slice() {
        [single] => Ok((parse_color_from_values(&[(*single).clone()])?, None)),
        [first, second] => {
            if let Some(p) = extract_mix_pct(first) {
                let c = parse_color_from_values(&[(*second).clone()])?;
                Ok((c, Some(p)))
            } else if let Some(p) = extract_mix_pct(second) {
                let c = parse_color_from_values(&[(*first).clone()])?;
                Ok((c, Some(p)))
            } else {
                Err(ColorParseError::InvalidSyntax)
            }
        }
        _ => Err(ColorParseError::InvalidSyntax),
    }
}

fn extract_mix_pct(cv: &ComponentValue) -> Option<f64> {
    match cv {
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => Some(*value),
        ComponentValue::Function { name, value } => CalcExpr::parse_function(name, value)
            .ok()?
            .resolve_percentage(),
        _ => None,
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
    // WPT `css/css-color/rec2020-gamma-*` pins the REC.2020 transfer to a pure
    // 2.4 gamma (sign-preserving for extended values), not the piecewise
    // BT.2020 OETF: e.g. `color(rec2020 0.1264752³)` must equal `#141414`.
    // `rec2020 0` and `rec2020 1` are fixed points under both curves, so the
    // passing `rec2020-002/003/004` goldens are unaffected.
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
    // Exact inverse of `linear_a98_to_xyz_d65` (the previously fitted decimals
    // broke wide-gamut round trips; WPT `relative-currentcolor-a98rgb-01`).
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
    const M: [[f64; 3]; 3] = [
        [
            1.047_929_820_840_548_8,
            0.022_946_793_341_019_088,
            -0.050_192_229_543_135_57,
        ],
        [
            0.029_627_815_688_159_344,
            0.990_434_484_573_249,
            -0.017_073_825_029_385_14,
        ],
        [
            -0.009_243_058_152_591_178,
            0.015_055_144_896_577_895,
            0.751_874_289_958_000_8,
        ],
    ];
    mul3(M, xyz)
}

/// Bradford chromatic adaptation: CIE XYZ-D50 -> CIE XYZ-D65.
///
/// Spec: W3C CSS Color Module Level 4 §17.
#[must_use]
pub fn xyz_d50_to_d65(xyz: [f64; 3]) -> [f64; 3] {
    const M: [[f64; 3]; 3] = [
        [
            0.955_473_452_704_218_2,
            -0.023_098_536_874_261_423,
            0.063_259_308_661_021_7,
        ],
        [
            -0.028_369_706_963_208_136,
            1.009_995_458_005_822_6,
            0.021_041_398_966_943_008,
        ],
        [
            0.012_314_001_688_319_899,
            -0.020_507_696_433_477_912,
            1.330_365_936_608_075_3,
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

/// Converts HSL `(hue_deg, sat 0..1, light 0..1)` to sRGB `[r, g, b]` in `0..1`.
///
/// Spec: W3C CSS Color Module Level 4 §7.1.
#[must_use]
pub fn hsl_to_srgb(hue_deg: f64, sat: f64, light: f64) -> [f64; 3] {
    let h = normalize_hue(hue_deg);
    let f = |n: f64| {
        let k = (n + h / 30.0) % 12.0;
        let a = sat * light.min(1.0 - light);
        light - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    };
    [f(0.0), f(8.0), f(4.0)]
}

fn srgb_to_hsl(rgb: [f64; 3]) -> (Option<f64>, f64, f64) {
    let [red, green, blue] = rgb;
    let max = red.max(green).max(blue);
    let min = red.min(green).min(blue);
    let delta = max - min;
    let light = f64::midpoint(max, min);
    if delta.abs() < 1e-7 {
        return (None, 0.0, light);
    }
    let sat = if light <= 0.0 || light >= 1.0 {
        0.0
    } else {
        (max - light) / light.min(1.0 - light)
    };
    let hue = if (max - red).abs() < 1e-9 {
        60.0 * (((green - blue) / delta) + if green < blue { 6.0 } else { 0.0 })
    } else if (max - green).abs() < 1e-9 {
        60.0 * (((blue - red) / delta) + 2.0)
    } else {
        60.0 * (((red - green) / delta) + 4.0)
    };
    (Some(normalize_hue(hue)), sat, light)
}

/// Converts HWB `(hue_deg, whiteness 0..1, blackness 0..1)` to sRGB `[r, g, b]`.
///
/// Spec: W3C CSS Color Module Level 4 §8.1.
#[must_use]
pub fn hwb_to_srgb(hue_deg: f64, white: f64, black: f64) -> [f64; 3] {
    if white + black >= 1.0 {
        let gray = white / (white + black);
        return [gray, gray, gray];
    }
    let [r, g, b] = hsl_to_srgb(hue_deg, 1.0, 0.5);
    let factor = 1.0 - white - black;
    [r * factor + white, g * factor + white, b * factor + white]
}

fn srgb_to_hwb(rgb: [f64; 3]) -> (Option<f64>, f64, f64) {
    let (h, _, _) = srgb_to_hsl(rgb);
    let w = rgb[0].min(rgb[1]).min(rgb[2]);
    let bl = 1.0 - rgb[0].max(rgb[1]).max(rgb[2]);
    let hue = if w + bl >= 1.0 - 1e-7 { None } else { h };
    (hue, w, bl)
}

/// Normalizes an angle in degrees into `[0.0, 360.0)`.
#[must_use]
pub fn normalize_hue(deg: f64) -> f64 {
    let m = deg % 360.0;
    if m < 0.0 { m + 360.0 } else { m }
}

/// Interpolates two angles in degrees using CSS Color 4 §12.4 hue interpolation methods.
#[must_use]
pub fn interpolate_hue(
    h1: Option<f64>,
    h2: Option<f64>,
    t: f64,
    method: HueInterpolationMethod,
) -> f64 {
    let (Some(mut a), Some(mut b)) = (h1, h2) else {
        return h1.or(h2).unwrap_or(0.0);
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

fn mix_variadic_scalar(vals: &[f64], weights: &[f64], alphas: &[f64], interp_alpha: f64) -> f64 {
    if interp_alpha <= 1e-9 {
        vals.iter().zip(weights).map(|(v, w)| v * w).sum()
    } else {
        let num: f64 = vals
            .iter()
            .zip(weights)
            .zip(alphas)
            .map(|((v, w), a)| v * a * w)
            .sum();
        num / interp_alpha
    }
}

fn mix_variadic_rect(
    triples: &[[f64; 3]],
    weights: &[f64],
    alphas: &[f64],
    interp_alpha: f64,
) -> [f64; 3] {
    let c0: Vec<f64> = triples.iter().map(|t| t[0]).collect();
    let c1: Vec<f64> = triples.iter().map(|t| t[1]).collect();
    let c2: Vec<f64> = triples.iter().map(|t| t[2]).collect();
    [
        mix_variadic_scalar(&c0, weights, alphas, interp_alpha),
        mix_variadic_scalar(&c1, weights, alphas, interp_alpha),
        mix_variadic_scalar(&c2, weights, alphas, interp_alpha),
    ]
}

fn mix_variadic_hues(
    hues: &[Option<f64>],
    weights: &[f64],
    hue_method: HueInterpolationMethod,
) -> (f64, bool) {
    if hues.iter().all(Option::is_none) {
        return (0.0, true);
    }
    match hues.len() {
        0 => (0.0, true),
        1 => (hues[0].unwrap_or(0.0), hues[0].is_none()),
        2 => (
            interpolate_hue(hues[0], hues[1], weights[1], hue_method),
            false,
        ),
        _ => {
            let mut acc_h = hues[0];
            let mut acc_w = weights[0];
            for (h_opt, &w) in hues[1..].iter().zip(&weights[1..]) {
                let total = acc_w + w;
                let t = if total > 1e-12 { w / total } else { 0.5 };
                acc_h = Some(interpolate_hue(acc_h, *h_opt, t, hue_method));
                acc_w = total;
            }
            (acc_h.unwrap_or(0.0), false)
        }
    }
}

fn mix_variadic_polar_lab(
    labs: &[([f64; 3], bool)],
    weights: &[f64],
    alphas: &[f64],
    interp_alpha: f64,
    hue_method: HueInterpolationMethod,
) -> ([f64; 3], bool) {
    let ls: Vec<f64> = labs.iter().map(|(lab, _)| lab[0]).collect();
    let cs: Vec<f64> = labs.iter().map(|(lab, _)| lab[1].hypot(lab[2])).collect();
    let hs: Vec<Option<f64>> = labs
        .iter()
        .zip(&cs)
        .map(|((lab, missing_h), &c)| {
            if *missing_h || c < 1e-6 {
                None
            } else {
                Some(normalize_hue(lab[2].atan2(lab[1]).to_degrees()))
            }
        })
        .collect();
    let light = mix_variadic_scalar(&ls, weights, alphas, interp_alpha);
    let chroma = mix_variadic_scalar(&cs, weights, alphas, interp_alpha);
    let (hue_deg, missing_hue) = mix_variadic_hues(&hs, weights, hue_method);
    let hue_rad = hue_deg.to_radians();
    (
        [light, chroma * hue_rad.cos(), chroma * hue_rad.sin()],
        missing_hue,
    )
}

/// Evaluates CSS Color 5 variadic `color-mix()` in any rectangular or polar interpolation space.
///
/// Spec: W3C CSS Color Module Level 5 §3.1–§3.5 & CSS Color Level 4 §12.2 (missing components).
#[allow(clippy::too_many_lines)]
fn mix_variadic_in_space(
    space: InterpolationColorSpace,
    hue_method: HueInterpolationMethod,
    items: &[(DetailedXyz, Option<f64>)],
) -> DetailedXyz {
    let n = items.len();
    if n == 0 {
        return DetailedXyz {
            xyz: [0.0, 0.0, 0.0],
            alpha: Some(0.0),
            missing_hue: false,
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
    let alpha_multiplier = if sum < 100.0 { sum / 100.0 } else { 1.0 };
    if sum > 0.0 {
        for p in &mut pcts {
            *p /= sum;
        }
    } else {
        #[allow(clippy::cast_precision_loss)]
        let even = 1.0 / (n as f64);
        pcts.fill(even);
    }

    // CSS Color 4 §12.2: carry forward non-missing alphas to items with `alpha: none`.
    let all_alpha_missing = items.iter().all(|(d, _)| d.alpha.is_none());
    let (alphas, final_alpha) = if all_alpha_missing {
        (vec![0.0; n], None)
    } else {
        let mut present_w_sum = 0.0_f64;
        let mut present_weighted_alpha = 0.0_f64;
        let mut present_count = 0_usize;
        let mut present_plain_sum = 0.0_f64;
        for ((d, _), &w) in items.iter().zip(&pcts) {
            if let Some(a) = d.alpha {
                present_w_sum += w;
                present_weighted_alpha += w * a;
                present_plain_sum += a;
                present_count += 1;
            }
        }
        #[allow(clippy::cast_precision_loss)]
        let carried = if present_w_sum > 1e-12 {
            present_weighted_alpha / present_w_sum
        } else if present_count > 0 {
            present_plain_sum / (present_count as f64)
        } else {
            0.0
        };
        let eff_alphas: Vec<f64> = items
            .iter()
            .map(|(d, _)| d.alpha.unwrap_or(carried))
            .collect();
        let interp: f64 = pcts.iter().zip(&eff_alphas).map(|(w, a)| w * a).sum();
        (
            eff_alphas,
            Some((interp * alpha_multiplier).clamp(0.0, 1.0)),
        )
    };
    let interp_alpha: f64 = pcts.iter().zip(&alphas).map(|(w, a)| w * a).sum();

    let mix_predef = |predef: PredefinedColorSpace| -> ([f64; 3], bool) {
        let triples: Vec<[f64; 3]> = items
            .iter()
            .map(|(d, _)| xyz_d65_to_space(predef, d.xyz))
            .collect();
        (
            space_to_xyz_d65(
                predef,
                mix_variadic_rect(&triples, &pcts, &alphas, interp_alpha),
            ),
            false,
        )
    };

    let (out_xyz, missing_hue) = match space {
        InterpolationColorSpace::Srgb => mix_predef(PredefinedColorSpace::Srgb),
        InterpolationColorSpace::SrgbLinear => mix_predef(PredefinedColorSpace::SrgbLinear),
        InterpolationColorSpace::DisplayP3 => mix_predef(PredefinedColorSpace::DisplayP3),
        InterpolationColorSpace::DisplayP3Linear => {
            mix_predef(PredefinedColorSpace::DisplayP3Linear)
        }
        InterpolationColorSpace::A98Rgb => mix_predef(PredefinedColorSpace::A98Rgb),
        InterpolationColorSpace::ProphotoRgb => mix_predef(PredefinedColorSpace::ProphotoRgb),
        InterpolationColorSpace::Rec2020 => mix_predef(PredefinedColorSpace::Rec2020),
        InterpolationColorSpace::XyzD50 => mix_predef(PredefinedColorSpace::XyzD50),
        InterpolationColorSpace::XyzD65 => {
            let triples: Vec<[f64; 3]> = items.iter().map(|(d, _)| d.xyz).collect();
            (
                mix_variadic_rect(&triples, &pcts, &alphas, interp_alpha),
                false,
            )
        }
        InterpolationColorSpace::Lab => {
            let triples: Vec<[f64; 3]> = items
                .iter()
                .map(|(d, _)| xyz_d50_to_lab(xyz_d65_to_d50(d.xyz)))
                .collect();
            (
                xyz_d50_to_d65(lab_to_xyz_d50(mix_variadic_rect(
                    &triples,
                    &pcts,
                    &alphas,
                    interp_alpha,
                ))),
                false,
            )
        }
        InterpolationColorSpace::Oklab => {
            let triples: Vec<[f64; 3]> =
                items.iter().map(|(d, _)| xyz_d65_to_oklab(d.xyz)).collect();
            (
                oklab_to_xyz_d65(mix_variadic_rect(&triples, &pcts, &alphas, interp_alpha)),
                false,
            )
        }
        InterpolationColorSpace::Lch => {
            let labs: Vec<([f64; 3], bool)> = items
                .iter()
                .map(|(d, _)| (xyz_d50_to_lab(xyz_d65_to_d50(d.xyz)), d.missing_hue))
                .collect();
            let (mixed_lab, mh) =
                mix_variadic_polar_lab(&labs, &pcts, &alphas, interp_alpha, hue_method);
            (xyz_d50_to_d65(lab_to_xyz_d50(mixed_lab)), mh)
        }
        InterpolationColorSpace::Oklch => {
            let labs: Vec<([f64; 3], bool)> = items
                .iter()
                .map(|(d, _)| (xyz_d65_to_oklab(d.xyz), d.missing_hue))
                .collect();
            let (mixed_lab, mh) =
                mix_variadic_polar_lab(&labs, &pcts, &alphas, interp_alpha, hue_method);
            (oklab_to_xyz_d65(mixed_lab), mh)
        }
        InterpolationColorSpace::Hsl => {
            let mut hs = Vec::with_capacity(n);
            let mut ss = Vec::with_capacity(n);
            let mut ls = Vec::with_capacity(n);
            for (d, _) in items {
                let (h, s, l) = srgb_to_hsl(xyz_d65_to_space(PredefinedColorSpace::Srgb, d.xyz));
                hs.push(if d.missing_hue { None } else { h });
                ss.push(s);
                ls.push(l);
            }
            let (hue, mh) = mix_variadic_hues(&hs, &pcts, hue_method);
            let sat = mix_variadic_scalar(&ss, &pcts, &alphas, interp_alpha);
            let light = mix_variadic_scalar(&ls, &pcts, &alphas, interp_alpha);
            (
                space_to_xyz_d65(PredefinedColorSpace::Srgb, hsl_to_srgb(hue, sat, light)),
                mh,
            )
        }
        InterpolationColorSpace::Hwb => {
            let mut hs = Vec::with_capacity(n);
            let mut ws = Vec::with_capacity(n);
            let mut bs = Vec::with_capacity(n);
            for (d, _) in items {
                let (h, w, b) = srgb_to_hwb(xyz_d65_to_space(PredefinedColorSpace::Srgb, d.xyz));
                hs.push(if d.missing_hue { None } else { h });
                ws.push(w);
                bs.push(b);
            }
            let (hue, mh) = mix_variadic_hues(&hs, &pcts, hue_method);
            let wh = mix_variadic_scalar(&ws, &pcts, &alphas, interp_alpha);
            let bl = mix_variadic_scalar(&bs, &pcts, &alphas, interp_alpha);
            (
                space_to_xyz_d65(PredefinedColorSpace::Srgb, hwb_to_srgb(hue, wh, bl)),
                mh,
            )
        }
    };

    DetailedXyz {
        xyz: out_xyz,
        alpha: final_alpha,
        missing_hue,
    }
}

/// Picks opaque black or white in XYZ-D65, whichever contrasts more with `base`.
///
/// Spec: W3C CSS Color Module Level 5 §6 (`contrast-color()` resolves to black or
/// white, whichever produces maximum contrast; the exact algorithm is UA-defined
/// for mid tones, so ties and interiors use the WCAG ratio against both poles).
fn contrast_xyz(base: Rgba) -> [f64; 3] {
    fn luminance(color: Rgba) -> f64 {
        let r = srgb_to_linear(f64::from(color.r));
        let g = srgb_to_linear(f64::from(color.g));
        let b = srgb_to_linear(f64::from(color.b));
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }
    let base_luminance = luminance(base).clamp(0.0, 1.0);
    let vs_black = (base_luminance + 0.05) / 0.05;
    let vs_white = 1.05 / (base_luminance + 0.05);
    if vs_black >= vs_white {
        [0.0, 0.0, 0.0]
    } else {
        linear_srgb_to_xyz_d65([1.0, 1.0, 1.0])
    }
}

/// Converts XYZ-D65 into a relative color's target-space channel triple.
///
/// Scales mirror the absolute `parse_*_fn` grammars so literals and origin
/// components share one value space (hsl saturation/lightness as fractions,
/// Lab L in `0..=100`, Oklab L in `0..=1`, hues in degrees).
///
/// Single-letter bindings are the color-science channel names (lightness,
/// chroma, hue); renaming them would obscure the formulas.
#[allow(clippy::many_single_char_names)]
fn xyz_to_relative_channels(space: RelativeSpace, xyz: [f64; 3]) -> [f64; 3] {
    match space {
        RelativeSpace::Rgb => xyz_d65_to_space(PredefinedColorSpace::Srgb, xyz),
        RelativeSpace::Hsl => {
            let (h, s, l) = srgb_to_hsl(xyz_d65_to_space(PredefinedColorSpace::Srgb, xyz));
            [h.unwrap_or(0.0), s, l]
        }
        RelativeSpace::Hwb => {
            let (h, w, b) = srgb_to_hwb(xyz_d65_to_space(PredefinedColorSpace::Srgb, xyz));
            [h.unwrap_or(0.0), w, b]
        }
        RelativeSpace::Lab => xyz_d50_to_lab(xyz_d65_to_d50(xyz)),
        RelativeSpace::Lch => {
            let [l, a, b] = xyz_d50_to_lab(xyz_d65_to_d50(xyz));
            let c = a.hypot(b);
            let h = if c < 1e-9 {
                0.0
            } else {
                normalize_hue(b.atan2(a).to_degrees())
            };
            [l, c, h]
        }
        RelativeSpace::Oklab => xyz_d65_to_oklab(xyz),
        RelativeSpace::Oklch => {
            let [l, a, b] = xyz_d65_to_oklab(xyz);
            let c = a.hypot(b);
            let h = if c < 1e-9 {
                0.0
            } else {
                normalize_hue(b.atan2(a).to_degrees())
            };
            [l, c, h]
        }
        RelativeSpace::Color(target) => xyz_d65_to_space(target, xyz),
    }
}

/// Reads one origin component from the converted channel triple.
///
/// Every legal `(space, component)` pair (checked by
/// [`RelativeComponent::is_legal_in`] at parse time) names exactly one triple
/// slot; anything else is unreachable and maps to zero.
fn relative_origin_component(
    space: RelativeSpace,
    triple: [f64; 3],
    component: RelativeComponent,
) -> f64 {
    match relative_component_index(space, component) {
        Some(index) => triple[index.min(2)],
        None => 0.0,
    }
}

/// Names the converted channel triple slot for one origin component.
///
/// Returns `None` for the `alpha` reference (resolved from the origin alpha,
/// never from a channel) and for combinations the parser already rejected.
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

/// Interprets one literal channel in its space's component scale.
fn relative_literal(space: RelativeSpace, index: usize, value: f64, is_percent: bool) -> f64 {
    if is_percent {
        return match (space, index) {
            (RelativeSpace::Lab | RelativeSpace::Lch, 0) => value,
            (RelativeSpace::Lab, _) => value * 1.25,
            (RelativeSpace::Lch, 1) => value * 1.5,
            (RelativeSpace::Oklab | RelativeSpace::Oklch, 0) => value / 100.0,
            (RelativeSpace::Oklab | RelativeSpace::Oklch, _) => value * 0.004,
            _ => value / 100.0,
        };
    }
    match (space, index) {
        (RelativeSpace::Rgb, _) => value / 255.0,
        (RelativeSpace::Hsl | RelativeSpace::Hwb, 1 | 2) => value / 100.0,
        _ => value,
    }
}

fn eval_relative_calc(
    expr: &RelativeCalcExpr,
    space: RelativeSpace,
    origin: [f64; 3],
    origin_alpha: f64,
) -> f64 {
    match expr {
        RelativeCalcExpr::Number(n) => *n,
        RelativeCalcExpr::Channel(RelativeComponent::Alpha) => origin_alpha,
        RelativeCalcExpr::Channel(comp) => {
            let raw = relative_origin_component(space, origin, *comp);
            match (space, comp) {
                (RelativeSpace::Rgb, _) => raw * 255.0,
                (
                    RelativeSpace::Hsl | RelativeSpace::Hwb,
                    RelativeComponent::S
                    | RelativeComponent::L
                    | RelativeComponent::W
                    | RelativeComponent::Bk
                    | RelativeComponent::B,
                ) => raw * 100.0,
                _ => raw,
            }
        }
        RelativeCalcExpr::Add(a, b) => {
            eval_relative_calc(a, space, origin, origin_alpha)
                + eval_relative_calc(b, space, origin, origin_alpha)
        }
        RelativeCalcExpr::Sub(a, b) => {
            eval_relative_calc(a, space, origin, origin_alpha)
                - eval_relative_calc(b, space, origin, origin_alpha)
        }
        RelativeCalcExpr::Mul(a, b) => {
            eval_relative_calc(a, space, origin, origin_alpha)
                * eval_relative_calc(b, space, origin, origin_alpha)
        }
        RelativeCalcExpr::Div(a, b) => {
            eval_relative_calc(a, space, origin, origin_alpha)
                / eval_relative_calc(b, space, origin, origin_alpha)
        }
        RelativeCalcExpr::Min(items) => items
            .iter()
            .map(|e| eval_relative_calc(e, space, origin, origin_alpha))
            .fold(f64::INFINITY, f64::min),
        RelativeCalcExpr::Max(items) => items
            .iter()
            .map(|e| eval_relative_calc(e, space, origin, origin_alpha))
            .fold(f64::NEG_INFINITY, f64::max),
        RelativeCalcExpr::Clamp(lo, mid, hi) => {
            let l = eval_relative_calc(lo, space, origin, origin_alpha);
            let m = eval_relative_calc(mid, space, origin, origin_alpha);
            let h = eval_relative_calc(hi, space, origin, origin_alpha);
            m.min(h).max(l)
        }
    }
}

/// Applies channel overrides to the converted origin triple.
fn build_relative_channels(
    space: RelativeSpace,
    origin: [f64; 3],
    origin_alpha: f64,
    channels: &[RelativeChannel; 3],
) -> [f64; 3] {
    [
        build_relative_channel(space, 0, origin, origin_alpha, &channels[0]),
        build_relative_channel(space, 1, origin, origin_alpha, &channels[1]),
        build_relative_channel(space, 2, origin, origin_alpha, &channels[2]),
    ]
}

fn build_relative_channel(
    space: RelativeSpace,
    index: usize,
    origin: [f64; 3],
    origin_alpha: f64,
    channel: &RelativeChannel,
) -> f64 {
    let is_hue_position = matches!(
        (space, index),
        (RelativeSpace::Hsl | RelativeSpace::Hwb, 0)
            | (RelativeSpace::Lch | RelativeSpace::Oklch, 2)
    );
    match channel {
        RelativeChannel::Component(RelativeComponent::Alpha) => {
            relative_literal(space, index, origin_alpha, false)
        }
        RelativeChannel::Component(component) => {
            relative_origin_component(space, origin, *component)
        }
        RelativeChannel::Number(value) => relative_literal(space, index, *value, false),
        RelativeChannel::Percentage(value) => relative_literal(space, index, *value, true),
        RelativeChannel::Angle(degrees) => normalize_hue(*degrees),
        RelativeChannel::Calc(expr) => {
            let v = eval_relative_calc(expr, space, origin, origin_alpha);
            if is_hue_position {
                normalize_hue(v)
            } else {
                relative_literal(space, index, v, false)
            }
        }
        RelativeChannel::None => 0.0,
    }
}

/// Converts a substituted relative channel triple back to XYZ-D65.
fn relative_to_xyz_d65(space: RelativeSpace, triple: [f64; 3]) -> [f64; 3] {
    match space {
        RelativeSpace::Rgb => space_to_xyz_d65(PredefinedColorSpace::Srgb, triple),
        RelativeSpace::Hsl => space_to_xyz_d65(
            PredefinedColorSpace::Srgb,
            hsl_to_srgb(triple[0], triple[1], triple[2]),
        ),
        RelativeSpace::Hwb => space_to_xyz_d65(
            PredefinedColorSpace::Srgb,
            hwb_to_srgb(triple[0], triple[1], triple[2]),
        ),
        RelativeSpace::Lab => xyz_d50_to_d65(lab_to_xyz_d50(triple)),
        RelativeSpace::Lch => {
            let radians = triple[2].to_radians();
            xyz_d50_to_d65(lab_to_xyz_d50([
                triple[0],
                triple[1] * radians.cos(),
                triple[1] * radians.sin(),
            ]))
        }
        RelativeSpace::Oklab => oklab_to_xyz_d65(triple),
        RelativeSpace::Oklch => {
            let radians = triple[2].to_radians();
            oklab_to_xyz_d65([
                triple[0],
                triple[1] * radians.cos(),
                triple[1] * radians.sin(),
            ])
        }
        RelativeSpace::Color(target) => space_to_xyz_d65(target, triple),
    }
}

/// Looks up a CSS Color Level 4 system color by lowercase name.
///
/// Spec: W3C CSS Color Module Level 4 §6.2 (system colors) & §6.3 (deprecated
/// system colors, each an alias of one modern system color). Values are the
/// light-scheme defaults; both sides of every reftest render through this
/// table, so deprecated/modern pairs agree exactly by construction.
#[must_use]
pub fn lookup_system_color(lower_name: &str) -> Option<Rgba> {
    // Modern system colors: light-scheme defaults.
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

/// Whether a lowercase identifier names a deprecated CSS Color Level 4 system color,
/// and the modern system color it aliases.
///
/// Spec: W3C CSS Color Module Level 4 §6.3.
fn deprecated_system_alias(lower_name: &str) -> Option<&'static str> {
    match lower_name {
        "activeborder" | "inactiveborder" | "threeddarkshadow" | "threedhighlight"
        | "threedlightshadow" | "threedshadow" | "windowframe" => Some("buttonborder"),
        "activecaption" | "appworkspace" | "background" | "inactivecaption" | "infobackground"
        | "menu" | "scrollbar" | "window" => Some("canvas"),
        // WPT `deprecated-sameas-006` pins `ButtonShadow` to `ButtonFace`.
        "buttonhighlight" | "threedface" | "buttonshadow" => Some("buttonface"),
        "captiontext" | "infotext" | "menutext" | "windowtext" => Some("canvastext"),
        "inactivecaptiontext" => Some("graytext"),
        _ => None,
    }
}

/// Looks up a CSS Color Level 4 system color in either the light or dark color scheme.
///
/// Spec: W3C CSS Color Module Level 4 §6.2–§6.3 & CSS Color Adjustment Level 1 §3.1.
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

fn format_cssom_float(value: f64) -> String {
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

fn predefined_space_css_name(space: PredefinedColorSpace) -> &'static str {
    match space {
        PredefinedColorSpace::Srgb => "srgb",
        PredefinedColorSpace::SrgbLinear => "srgb-linear",
        PredefinedColorSpace::DisplayP3 => "display-p3",
        PredefinedColorSpace::DisplayP3Linear => "display-p3-linear",
        PredefinedColorSpace::A98Rgb => "a98-rgb",
        PredefinedColorSpace::ProphotoRgb => "prophoto-rgb",
        PredefinedColorSpace::Rec2020 => "rec2020",
        PredefinedColorSpace::XyzD50 => "xyz-d50",
        PredefinedColorSpace::XyzD65 => "xyz-d65",
    }
}

fn serialize_predefined_space_color(
    space: PredefinedColorSpace,
    xyz: [f64; 3],
    alpha: Option<f64>,
) -> String {
    let [c1, c2, c3] = xyz_d65_to_space(space, xyz);
    let name = predefined_space_css_name(space);
    let s1 = format_cssom_float(c1);
    let s2 = format_cssom_float(c2);
    let s3 = format_cssom_float(c3);
    match alpha {
        None => format!("color({name} {s1} {s2} {s3} / none)"),
        Some(raw) => {
            let a = raw.clamp(0.0, 1.0);
            if (a - 1.0).abs() < 1e-6 {
                format!("color({name} {s1} {s2} {s3})")
            } else {
                format!("color({name} {s1} {s2} {s3} / {})", format_cssom_float(a))
            }
        }
    }
}

fn serialize_perceptual_space_color(
    fn_name: &str,
    rel_space: RelativeSpace,
    xyz: [f64; 3],
    alpha: Option<f64>,
    missing_hue: bool,
) -> String {
    let [c1, c2, c3] = xyz_to_relative_channels(rel_space, xyz);
    let s1 = format_cssom_float(c1);
    let s2 = format_cssom_float(c2);
    let s3 = if missing_hue && matches!(rel_space, RelativeSpace::Lch | RelativeSpace::Oklch) {
        "none".to_owned()
    } else {
        format_cssom_float(c3)
    };
    match alpha {
        None => format!("{fn_name}({s1} {s2} {s3} / none)"),
        Some(raw) => {
            let a = raw.clamp(0.0, 1.0);
            if (a - 1.0).abs() < 1e-6 {
                format!("{fn_name}({s1} {s2} {s3})")
            } else {
                format!("{fn_name}({s1} {s2} {s3} / {})", format_cssom_float(a))
            }
        }
    }
}

/// Serializes a post-`var()`-substitution CSS color token stream for CSS Typed OM
/// (`Element.prototype.computedStyleMap()`), preserving unresolved `currentcolor`
/// relative colors while resolving `light-dark()` and system colors.
#[must_use]
pub fn serialize_typed_om_color(
    tokens: &[ComponentValue],
    current_color: Rgba,
    current_tokens: Option<&[ComponentValue]>,
    is_dark: bool,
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
                return serialize_typed_om_color(branch, current_color, current_tokens, is_dark);
            }
        }
        if let Ok(CssColor::Relative { space, origin, .. }) = parse_color_from_values(trimmed)
            && relative_origin_uses_currentcolor_in_scheme(&origin, is_dark)
        {
            return serialize_unresolved_relative_typed_om(&lower, space, value, is_dark);
        }
    }
    serialize_cssom_color(tokens, current_color, current_tokens, is_dark)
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
        CssColor::WithMissing { inner, .. } => {
            relative_origin_uses_currentcolor_in_scheme(inner, is_dark)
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
        CssColor::Relative { origin, .. } => {
            relative_origin_uses_currentcolor_in_scheme(origin, is_dark)
        }
        CssColor::Srgb(_) | CssColor::Space { .. } => false,
    }
}

fn serialize_unresolved_relative_typed_om(
    fn_lower: &str,
    space: RelativeSpace,
    args: &[ComponentValue],
    is_dark: bool,
) -> Option<String> {
    let (items, alpha_cv) = split_space_slash_args(args).ok()?;
    let (origin_cv, space_prefix, chan_slice) = if matches!(space, RelativeSpace::Color(_)) {
        if items.len() != 6 {
            return None;
        }
        let ComponentValue::PreservedToken(Token::Ident(sp)) = items[2] else {
            return None;
        };
        (items[1], Some(sp.to_ascii_lowercase()), &items[3..6])
    } else {
        if items.len() != 5 {
            return None;
        }
        (items[1], None, &items[2..5])
    };
    let origin_str = serialize_unresolved_color_token(origin_cv, is_dark);
    let c0 = serialize_relative_arg_token(chan_slice[0]);
    let c1 = serialize_relative_arg_token(chan_slice[1]);
    let c2 = serialize_relative_arg_token(chan_slice[2]);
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
        body.push_str(&serialize_relative_arg_token(acv));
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
        _ => crate::parser::serialize_component_values(std::slice::from_ref(cv)),
    }
}

fn serialize_relative_arg_token(cv: &ComponentValue) -> String {
    match cv {
        ComponentValue::PreservedToken(Token::Ident(ident)) => ident.to_ascii_lowercase(),
        ComponentValue::Function { name, value } => {
            let lower = name.to_ascii_lowercase();
            if matches!(lower.as_str(), "sibling-index" | "sibling-count")
                && trim_whitespace_slice(value).is_empty()
            {
                return "1".to_owned();
            }
            let inner: Vec<ComponentValue> = trim_whitespace_slice(value)
                .iter()
                .map(|tok| match tok {
                    ComponentValue::PreservedToken(Token::Ident(id)) => {
                        ComponentValue::PreservedToken(Token::Ident(id.to_ascii_lowercase()))
                    }
                    other => other.clone(),
                })
                .collect();
            format!(
                "{lower}({})",
                crate::parser::serialize_component_values(&inner)
            )
        }
        _ => crate::parser::serialize_component_values(std::slice::from_ref(cv)),
    }
}

/// Serializes a post-`var()`-substitution CSS color token stream into its canonical
/// CSSOM computed-value string.
///
/// Spec: W3C CSS Color Module Level 4 §15 & Level 5 §3–§6.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn serialize_cssom_color(
    tokens: &[ComponentValue],
    current_color: Rgba,
    current_tokens: Option<&[ComponentValue]>,
    is_dark: bool,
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
                        return serialize_cssom_color(ct_trimmed, current_color, None, is_dark);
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
            let parsed = parse_color_from_values(trimmed).ok()?;
            Some(serialize_cssom_rgba(parsed.resolve(current_color, is_dark)))
        }
        [ComponentValue::Function { name, value }] => {
            let lower = name.to_ascii_lowercase();
            if lower == "light-dark" {
                let parts = split_top_level_commas(value);
                if parts.len() == 2 {
                    let branch = if is_dark { parts[1] } else { parts[0] };
                    return serialize_cssom_color(branch, current_color, current_tokens, is_dark);
                }
            }
            let parsed = parse_color_from_values(trimmed).ok()?;
            match lower.as_str() {
                "rgb" | "rgba" | "hsl" | "hsla" | "hwb" => {
                    if matches!(parsed, CssColor::Relative { .. }) {
                        let d = parsed.eval_detailed(current_color, is_dark);
                        Some(serialize_predefined_space_color(
                            PredefinedColorSpace::Srgb,
                            d.xyz,
                            d.alpha,
                        ))
                    } else {
                        Some(serialize_cssom_rgba(parsed.resolve(current_color, is_dark)))
                    }
                }
                "lab" => {
                    let d = parsed.eval_detailed(current_color, is_dark);
                    Some(serialize_perceptual_space_color(
                        "lab",
                        RelativeSpace::Lab,
                        d.xyz,
                        d.alpha,
                        false,
                    ))
                }
                "lch" => {
                    let d = parsed.eval_detailed(current_color, is_dark);
                    Some(serialize_perceptual_space_color(
                        "lch",
                        RelativeSpace::Lch,
                        d.xyz,
                        d.alpha,
                        d.missing_hue,
                    ))
                }
                "oklab" => {
                    let d = parsed.eval_detailed(current_color, is_dark);
                    Some(serialize_perceptual_space_color(
                        "oklab",
                        RelativeSpace::Oklab,
                        d.xyz,
                        d.alpha,
                        false,
                    ))
                }
                "oklch" => {
                    let d = parsed.eval_detailed(current_color, is_dark);
                    Some(serialize_perceptual_space_color(
                        "oklch",
                        RelativeSpace::Oklch,
                        d.xyz,
                        d.alpha,
                        d.missing_hue,
                    ))
                }
                "color" => {
                    let inner_ref = match &parsed {
                        CssColor::WithMissing { inner, .. } => inner.as_ref(),
                        other => other,
                    };
                    let space = match inner_ref {
                        CssColor::Space { space, .. }
                        | CssColor::Relative {
                            space: RelativeSpace::Color(space),
                            ..
                        } => *space,
                        _ => PredefinedColorSpace::Srgb,
                    };
                    let d = parsed.eval_detailed(current_color, is_dark);
                    Some(serialize_predefined_space_color(space, d.xyz, d.alpha))
                }
                "color-mix" => {
                    let d = parsed.eval_detailed(current_color, is_dark);
                    if let CssColor::ColorMix { space, .. } = &parsed {
                        let serialized = match space {
                            InterpolationColorSpace::Srgb
                            | InterpolationColorSpace::Hsl
                            | InterpolationColorSpace::Hwb => serialize_predefined_space_color(
                                PredefinedColorSpace::Srgb,
                                d.xyz,
                                d.alpha,
                            ),
                            InterpolationColorSpace::SrgbLinear => {
                                serialize_predefined_space_color(
                                    PredefinedColorSpace::SrgbLinear,
                                    d.xyz,
                                    d.alpha,
                                )
                            }
                            InterpolationColorSpace::DisplayP3 => serialize_predefined_space_color(
                                PredefinedColorSpace::DisplayP3,
                                d.xyz,
                                d.alpha,
                            ),
                            InterpolationColorSpace::DisplayP3Linear => {
                                serialize_predefined_space_color(
                                    PredefinedColorSpace::DisplayP3Linear,
                                    d.xyz,
                                    d.alpha,
                                )
                            }
                            InterpolationColorSpace::A98Rgb => serialize_predefined_space_color(
                                PredefinedColorSpace::A98Rgb,
                                d.xyz,
                                d.alpha,
                            ),
                            InterpolationColorSpace::ProphotoRgb => {
                                serialize_predefined_space_color(
                                    PredefinedColorSpace::ProphotoRgb,
                                    d.xyz,
                                    d.alpha,
                                )
                            }
                            InterpolationColorSpace::Rec2020 => serialize_predefined_space_color(
                                PredefinedColorSpace::Rec2020,
                                d.xyz,
                                d.alpha,
                            ),
                            InterpolationColorSpace::XyzD50 => serialize_predefined_space_color(
                                PredefinedColorSpace::XyzD50,
                                d.xyz,
                                d.alpha,
                            ),
                            InterpolationColorSpace::XyzD65 => serialize_predefined_space_color(
                                PredefinedColorSpace::XyzD65,
                                d.xyz,
                                d.alpha,
                            ),
                            InterpolationColorSpace::Lab => serialize_perceptual_space_color(
                                "lab",
                                RelativeSpace::Lab,
                                d.xyz,
                                d.alpha,
                                false,
                            ),
                            InterpolationColorSpace::Lch => serialize_perceptual_space_color(
                                "lch",
                                RelativeSpace::Lch,
                                d.xyz,
                                d.alpha,
                                d.missing_hue,
                            ),
                            InterpolationColorSpace::Oklab => serialize_perceptual_space_color(
                                "oklab",
                                RelativeSpace::Oklab,
                                d.xyz,
                                d.alpha,
                                false,
                            ),
                            InterpolationColorSpace::Oklch => serialize_perceptual_space_color(
                                "oklch",
                                RelativeSpace::Oklch,
                                d.xyz,
                                d.alpha,
                                d.missing_hue,
                            ),
                        };
                        Some(serialized)
                    } else {
                        Some(serialize_cssom_rgba(parsed.resolve(current_color, is_dark)))
                    }
                }
                _ => Some(serialize_cssom_rgba(parsed.resolve(current_color, is_dark))),
            }
        }
        _ => None,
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
        let p3_srgb = p3.resolve(Rgba::BLACK, false).to_u8_rgba();
        // Used sRGB channel-clips. Display P3 red is outside sRGB, so the
        // negative channels become 0 and the red channel stays saturated.
        assert_eq!(p3_srgb, [255, 0, 0, 255]);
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
        // WPT `xyz-d50-004` paints these two declarations on adjacent squares.
        // Both clip to pure green.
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
        // CSS Color 4 §7.1: hsl(120, 100%, 25%) computes green as exactly
        // 0.5; §15 legacy serialization rounds it to 128, and resolve()
        // must hand paint that same on-grid value.
        let green = parse_color("hsl(120, 100%, 25%)")?.resolve(Rgba::BLACK, false);
        assert_eq!(green, Rgba::from_u8(0, 128, 0, 255));

        // .5-boundary table, computed from the §7.1 hsl-to-sRGB formula:
        // hsl(30, 12.5%, 50%) = (0.5625, 0.5, 0.4375) = (143.4375, 127.5,
        // 111.5625) in 8-bit units.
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
        // Relative colors resolve through the XYZ branch (CSS Color 5 §4),
        // which must keep full float precision; only the legacy Srgb arm
        // is quantized. Re-expressing the same hsl() channels relatively
        // must therefore not be snapped to the 8-bit grid.
        let got = parse_color("hsl(from hsl(120 100% 25%) h s l)")?.resolve(Rgba::BLACK, false);
        assert_eq!(got.to_u8_rgba(), [0, 128, 0, 255]);
        assert_ne!(got.g, Rgba::from_u8(0, 128, 0, 255).g);
        Ok(())
    }
}
