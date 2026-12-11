//! CSS Color Level 6 `color-layers()`: parse a blend mode plus color layers and
//! composite them with source-over.
//!
//! Spec: W3C CSS Color Module Level 6 §3 (`color-layers()`) and Compositing and
//! Blending Level 1 §9 (blend modes) and §5.1 (source-over). The first color is
//! the top layer. The blend is applied in gamma-encoded sRGB, which is the
//! compositing color space this engine already uses for stacked backgrounds.

use crate::color::{ColorParseError, CssColor, Rgba};
use crate::parser::{ComponentValue, split_top_level_commas, trim_whitespace_slice};
use crate::tokenizer::Token;

/// Blend mode applied between each `color-layers()` layer and the backdrop beneath it.
///
/// Spec: W3C Compositing and Blending Level 1 §9. An omitted mode is [`Self::Normal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LayerBlend {
    /// `normal`. Source replaces the backdrop in proportion to its alpha.
    #[default]
    Normal,
    /// `multiply`.
    Multiply,
    /// `screen`.
    Screen,
    /// `overlay`.
    Overlay,
    /// `darken`.
    Darken,
    /// `lighten`.
    Lighten,
    /// `color-dodge`.
    ColorDodge,
    /// `color-burn`.
    ColorBurn,
    /// `hard-light`.
    HardLight,
    /// `soft-light`.
    SoftLight,
    /// `difference`.
    Difference,
    /// `exclusion`.
    Exclusion,
    /// `hue`.
    Hue,
    /// `saturation`.
    Saturation,
    /// `color`.
    Color,
    /// `luminosity`.
    Luminosity,
}

impl LayerBlend {
    /// Parses a `<blend-mode>` keyword.
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        Some(match ident.to_ascii_lowercase().as_str() {
            "normal" => Self::Normal,
            "multiply" => Self::Multiply,
            "screen" => Self::Screen,
            "overlay" => Self::Overlay,
            "darken" => Self::Darken,
            "lighten" => Self::Lighten,
            "color-dodge" => Self::ColorDodge,
            "color-burn" => Self::ColorBurn,
            "hard-light" => Self::HardLight,
            "soft-light" => Self::SoftLight,
            "difference" => Self::Difference,
            "exclusion" => Self::Exclusion,
            "hue" => Self::Hue,
            "saturation" => Self::Saturation,
            "color" => Self::Color,
            "luminosity" => Self::Luminosity,
            _ => return None,
        })
    }
}

/// Parses `color-layers([<blend-mode>,]? <color>#)`.
///
/// # Errors
/// Returns [`ColorParseError::InvalidSyntax`] for an empty list, a blend mode
/// with no color, a trailing comma, or a layer that is not a color. An unknown
/// blend-mode keyword is not a color, so it fails the same way.
pub(crate) fn parse_color_layers(args: &[ComponentValue]) -> Result<CssColor, ColorParseError> {
    let parts = split_layers(args)?;
    let (blend, colors) = take_blend(&parts);
    if colors.is_empty() {
        return Err(ColorParseError::InvalidSyntax);
    }
    let mut layers = Vec::with_capacity(colors.len());
    for part in colors {
        layers.push(crate::color::parse_color_from_values(part)?);
    }
    Ok(CssColor::ColorLayers { blend, layers })
}

/// Composites `layers` top-first. One layer is that color; the blend mode then
/// has no backdrop inside the function.
pub(crate) fn composite_layers(
    blend: LayerBlend,
    layers: &[CssColor],
    current: Rgba,
    is_dark: bool,
) -> Rgba {
    let mut stacked = layers.iter().rev();
    let Some(bottom) = stacked.next() else {
        return Rgba::TRANSPARENT;
    };
    let mut backdrop = bottom.resolve(current, is_dark);
    for source in stacked {
        backdrop = composite_over(blend, source.resolve(current, is_dark), backdrop);
    }
    backdrop
}

fn split_layers(args: &[ComponentValue]) -> Result<Vec<&[ComponentValue]>, ColorParseError> {
    let parts = split_top_level_commas(args);
    let mut trimmed = Vec::with_capacity(parts.len());
    for part in parts {
        let item = trim_whitespace_slice(part);
        if item.is_empty() {
            return Err(ColorParseError::InvalidSyntax);
        }
        trimmed.push(item);
    }
    if trimmed.is_empty() {
        return Err(ColorParseError::InvalidSyntax);
    }
    Ok(trimmed)
}

fn take_blend<'a>(parts: &'a [&'a [ComponentValue]]) -> (LayerBlend, &'a [&'a [ComponentValue]]) {
    match parts.split_first() {
        Some((first, rest)) if !rest.is_empty() => {
            if let Some(blend) = lone_blend(first) {
                return (blend, rest);
            }
        }
        _ => {}
    }
    (LayerBlend::Normal, parts)
}

fn lone_blend(part: &[ComponentValue]) -> Option<LayerBlend> {
    match part {
        [ComponentValue::PreservedToken(Token::Ident(name))] => LayerBlend::from_ident(name),
        _ => None,
    }
}

/// General blending formula, stored the way the CPU rasterizer stores source-over.
///
/// Spec: Compositing 1 §9.1. `Cm = B(Cb, Cs)` in gamma-encoded sRGB, then
/// `αr = αs + αb (1 − αs)` and
/// `Cr = (αs (1 − αb) Cs + αs αb Cm + (1 − αs) αb Cb) / αr`.
///
/// The rasterizer keeps that result as premultiplied linear light and reads it
/// back through the binary32 sRGB transfer. A flattened stack takes the same
/// round trip, so a channel on an 8-bit boundary matches stacked backgrounds.
fn composite_over(blend: LayerBlend, source: Rgba, backdrop: Rgba) -> Rgba {
    let src = to_premul(source);
    let dst = to_premul(backdrop);
    let src_a = src[3];
    if src_a <= 0.0 {
        return backdrop;
    }
    let dst_a = dst[3];
    let out_a = src_a + dst_a * (1.0 - src_a);
    if out_a <= f32::EPSILON {
        return Rgba::TRANSPARENT;
    }
    let src_straight = straight_encoded(src);
    let dst_straight = straight_encoded(dst);
    let mixed = blend_channels(blend, dst_straight, src_straight);
    let encoded = |index: usize| {
        (src_a * (1.0 - dst_a) * src_straight[index]
            + src_a * dst_a * mixed[index]
            + (1.0 - src_a) * dst_a * dst_straight[index])
            / out_a
    };
    from_premul([
        raster_srgb_decode(encoded(0)) * out_a,
        raster_srgb_decode(encoded(1)) * out_a,
        raster_srgb_decode(encoded(2)) * out_a,
        out_a,
    ])
}

fn to_premul(color: Rgba) -> [f32; 4] {
    let alpha = color.a.clamp(0.0, 1.0);
    [
        raster_srgb_decode(color.r) * alpha,
        raster_srgb_decode(color.g) * alpha,
        raster_srgb_decode(color.b) * alpha,
        alpha,
    ]
}

fn straight_encoded(premul: [f32; 4]) -> [f32; 3] {
    let alpha = premul[3];
    if alpha <= 0.0 {
        return [0.0, 0.0, 0.0];
    }
    [
        raster_srgb_encode(premul[0] / alpha),
        raster_srgb_encode(premul[1] / alpha),
        raster_srgb_encode(premul[2] / alpha),
    ]
}

fn from_premul(premul: [f32; 4]) -> Rgba {
    let alpha = premul[3];
    if alpha <= f32::EPSILON {
        return Rgba::TRANSPARENT;
    }
    let straight = straight_encoded(premul);
    Rgba::new(
        straight[0].clamp(0.0, 1.0),
        straight[1].clamp(0.0, 1.0),
        straight[2].clamp(0.0, 1.0),
        alpha.clamp(0.0, 1.0),
    )
}

/// Binary32 sRGB transfer shared with `ae_raster::color::srgb_decode`.
fn raster_srgb_decode(value: f32) -> f32 {
    let sign = if value < 0.0 { -1.0 } else { 1.0 };
    let abs = value.abs();
    if abs <= 0.04045 {
        return value / 12.92;
    }
    sign * ((abs + 0.055) / 1.055).powf(2.4)
}

/// Binary32 sRGB transfer shared with `ae_raster::color::srgb_encode`.
fn raster_srgb_encode(value: f32) -> f32 {
    let sign = if value < 0.0 { -1.0 } else { 1.0 };
    let abs = value.abs();
    if abs <= 0.003_130_8 {
        return value * 12.92;
    }
    sign * ((1.055 * abs.powf(1.0 / 2.4)) - 0.055)
}

fn blend_channels(blend: LayerBlend, backdrop: [f32; 3], source: [f32; 3]) -> [f32; 3] {
    let cb = backdrop;
    let cs = source;
    match blend {
        LayerBlend::Hue => set_lum(set_sat(cs, sat(cb)), lum(cb)),
        LayerBlend::Saturation => set_lum(set_sat(cb, sat(cs)), lum(cb)),
        LayerBlend::Color => set_lum(cs, lum(cb)),
        LayerBlend::Luminosity => set_lum(cb, lum(cs)),
        separable => [
            separable_channel(separable, cb[0], cs[0]),
            separable_channel(separable, cb[1], cs[1]),
            separable_channel(separable, cb[2], cs[2]),
        ],
    }
}

fn separable_channel(blend: LayerBlend, backdrop: f32, source: f32) -> f32 {
    match blend {
        LayerBlend::Normal
        | LayerBlend::Hue
        | LayerBlend::Saturation
        | LayerBlend::Color
        | LayerBlend::Luminosity => source,
        LayerBlend::Multiply => backdrop * source,
        LayerBlend::Screen => backdrop + source - backdrop * source,
        LayerBlend::Overlay => hard_light(source, backdrop),
        LayerBlend::Darken => backdrop.min(source),
        LayerBlend::Lighten => backdrop.max(source),
        LayerBlend::ColorDodge => color_dodge(backdrop, source),
        LayerBlend::ColorBurn => color_burn(backdrop, source),
        LayerBlend::HardLight => hard_light(backdrop, source),
        LayerBlend::SoftLight => soft_light(backdrop, source),
        LayerBlend::Difference => (backdrop - source).abs(),
        LayerBlend::Exclusion => backdrop + source - 2.0 * backdrop * source,
    }
}

/// `hard-light` with the spec's source/backdrop order. `overlay` swaps them.
fn hard_light(backdrop: f32, source: f32) -> f32 {
    if source <= 0.5 {
        2.0 * source * backdrop
    } else {
        1.0 - 2.0 * (1.0 - source) * (1.0 - backdrop)
    }
}

fn color_dodge(backdrop: f32, source: f32) -> f32 {
    if backdrop <= 0.0 {
        0.0
    } else if source >= 1.0 {
        1.0
    } else {
        (backdrop / (1.0 - source)).min(1.0)
    }
}

fn color_burn(backdrop: f32, source: f32) -> f32 {
    if backdrop >= 1.0 {
        1.0
    } else if source <= 0.0 {
        0.0
    } else {
        1.0 - ((1.0 - backdrop) / source).min(1.0)
    }
}

fn soft_light(backdrop: f32, source: f32) -> f32 {
    if 2.0 * source <= 1.0 {
        backdrop - (1.0 - 2.0 * source) * backdrop * (1.0 - backdrop)
    } else {
        let d = if backdrop <= 0.25 {
            ((16.0 * backdrop - 12.0) * backdrop + 4.0) * backdrop
        } else {
            backdrop.sqrt()
        };
        backdrop + (2.0 * source - 1.0) * (d - backdrop)
    }
}

fn lum(color: [f32; 3]) -> f32 {
    0.3 * color[0] + 0.59 * color[1] + 0.11 * color[2]
}

fn sat(color: [f32; 3]) -> f32 {
    color[0].max(color[1]).max(color[2]) - color[0].min(color[1]).min(color[2])
}

fn clip_color(color: [f32; 3]) -> [f32; 3] {
    let lightness = lum(color);
    let low = color[0].min(color[1]).min(color[2]);
    let high = color[0].max(color[1]).max(color[2]);
    let mut clipped = color;
    if low < 0.0 {
        let denom = lightness - low;
        if denom.abs() > f32::EPSILON {
            clipped = clipped.map(|channel| lightness + (channel - lightness) * lightness / denom);
        }
    }
    if high > 1.0 {
        let denom = high - lightness;
        if denom.abs() > f32::EPSILON {
            clipped = clipped
                .map(|channel| lightness + (channel - lightness) * (1.0 - lightness) / denom);
        }
    }
    clipped
}

fn set_lum(color: [f32; 3], lightness: f32) -> [f32; 3] {
    let shift = lightness - lum(color);
    clip_color(color.map(|channel| channel + shift))
}

fn set_sat(color: [f32; 3], saturation: f32) -> [f32; 3] {
    let mut order = [0, 1, 2];
    order.sort_by(|&left, &right| {
        color[left]
            .partial_cmp(&color[right])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut out = [0.0; 3];
    let min = color[order[0]];
    let mid = color[order[1]];
    let max = color[order[2]];
    if max > min {
        out[order[1]] = (mid - min) * saturation / (max - min);
        out[order[2]] = saturation;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{LayerBlend, composite_layers, parse_color_layers};
    use crate::color::{ColorParseError, CssColor, Rgba, parse_color};
    use crate::parser::{ComponentValue, parse_component_values_str};

    fn bytes(input: &str) -> Result<[u8; 4], ColorParseError> {
        Ok(parse_color(input)?.resolve(Rgba::BLACK, false).to_u8_rgba())
    }

    fn args_of(input: &str) -> Result<Vec<ComponentValue>, ColorParseError> {
        let values = parse_component_values_str(input);
        match values.as_slice() {
            [ComponentValue::Function { value, .. }] => Ok(value.clone()),
            _ => Err(ColorParseError::InvalidSyntax),
        }
    }

    #[test]
    fn opaque_top_layer_replaces_the_layers_beneath() -> Result<(), ColorParseError> {
        assert_eq!(bytes("color-layers(red, blue)")?, [255, 0, 0, 255]);
        assert_eq!(bytes("color-layers(blue, red)")?, [0, 0, 255, 255]);
        assert_eq!(bytes("color-layers(normal, red, blue)")?, [255, 0, 0, 255]);
        assert_eq!(bytes("color-layers(red)")?, [255, 0, 0, 255]);
        assert_eq!(
            bytes("color-layers(color-layers(red, blue), green)")?,
            [255, 0, 0, 255]
        );
        Ok(())
    }

    #[test]
    fn translucent_red_over_blue_uses_srgb_source_over() -> Result<(), ColorParseError> {
        // 50% red over opaque blue is exactly 127.5 in straight sRGB. The
        // rasterizer's binary32 transfer lands just below that boundary, so
        // the byte is 127, matching a stacked pair of backgrounds.
        assert_eq!(
            bytes("color-layers(rgba(255, 0, 0, 0.5), blue)")?,
            [127, 0, 127, 255]
        );
        Ok(())
    }

    #[test]
    fn two_translucent_layers_keep_their_alpha() -> Result<(), ColorParseError> {
        // src red 0.5 over dst blue 0.5: α = 0.75, R = 0.5/0.75, B = 0.25/0.75.
        assert_eq!(
            bytes("color-layers(rgba(255, 0, 0, 0.5), rgba(0, 0, 255, 0.5))")?,
            [170, 0, 85, 191]
        );
        Ok(())
    }

    #[test]
    fn multiply_of_opaque_red_and_blue_is_black() -> Result<(), ColorParseError> {
        assert_eq!(bytes("color-layers(multiply, red, blue)")?, [0, 0, 0, 255]);
        assert_eq!(
            bytes("color-layers(multiply, white, red)")?,
            [255, 0, 0, 255]
        );
        assert_eq!(bytes("color-layers(multiply, red)")?, [255, 0, 0, 255]);
        Ok(())
    }

    #[test]
    fn currentcolor_stays_dynamic_until_the_element_color_is_known() -> Result<(), ColorParseError>
    {
        let color = parse_color("color-layers(currentcolor, blue)")?;
        assert!(color.uses_currentcolor());
        let resolved = color.resolve(Rgba::from_u8(0, 128, 0, 255), false);
        assert_eq!(resolved.to_u8_rgba(), [0, 128, 0, 255]);
        Ok(())
    }

    #[test]
    fn invalid_layer_lists_fail() {
        for input in [
            "color-layers()",
            "color-layers(normal)",
            "color-layers(multiply)",
            "color-layers(red blue)",
            "color-layers(red, blue, )",
            "color-layers(plus-lighter, red, blue)",
            "color-layers(foo-bar, red)",
            "color-layers(normal, normal, red)",
        ] {
            assert!(parse_color(input).is_err(), "{input} parsed");
        }
    }

    #[test]
    fn blend_keyword_is_taken_only_when_a_color_follows() -> Result<(), ColorParseError> {
        let parsed = parse_color_layers(&args_of("color-layers(screen, red, blue)")?)?;
        assert!(matches!(
            parsed,
            CssColor::ColorLayers {
                blend: LayerBlend::Screen,
                layers,
            } if layers.len() == 2
        ));
        Ok(())
    }

    #[test]
    fn compositing_an_empty_list_is_transparent() {
        assert_eq!(
            composite_layers(LayerBlend::Normal, &[], Rgba::BLACK, false),
            Rgba::TRANSPARENT
        );
    }
}
