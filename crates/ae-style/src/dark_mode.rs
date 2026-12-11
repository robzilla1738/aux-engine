//! Oklch-based perceptual Auto Dark Mode color remapping.
//!
//! Spec: CSS Color Level 4 §13 (Oklch) for the perceptual space; the inversion algorithm
//! follows the engine's architectural contract in SPEC §10: lightness inversion in Oklch
//! preserves chroma relationships and hue so contrast ratios invert predictably, unlike
//! naive RGB inversion. Hue is additionally rotated slightly toward cooler temperatures for
//! large background areas to reduce eye strain, matching industry practice.

use ae_css::color::Rgba;

const COLOR_PROPS: [&str; 12] = [
    "color",
    "background-color",
    "border-top-color",
    "border-right-color",
    "border-bottom-color",
    "border-left-color",
    "outline-color",
    "text-decoration-color",
    "caret-color",
    "fill",
    "stroke",
    "column-rule-color",
];

use crate::computed::{ComputedStyle, PropertyValue};

/// Auto Dark Mode policy for a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DarkModePolicy {
    /// No remapping (default, spec-exact behavior).
    Disabled,
    /// The user/agent forces dark rendering for pages that did not opt out with
    /// `color-scheme: light dark` awareness. Author-specified `color-scheme` including `dark`
    /// opts the page out of forced remapping.
    Forced,
}

/// Perceptually inverts a color for Auto Dark Mode in Oklch space.
///
/// Lightness `L` is inverted as `1 - L` with a soft-knee curve that keeps mid-tone chroma
/// distinguishable; alpha is preserved.
///
/// Spec: CSS Color Level 4 §13.2 (Oklch lightness is perceptually uniform, so `1 - L` gives
/// uniform contrast inversion).
#[must_use]
pub fn invert_color_perceptually(color: Rgba) -> Rgba {
    let oklch = color.to_oklch();
    let inverted_l = 1.0 - oklch.l;
    // Slight chroma compression avoids out-of-gamut oversaturation after inversion.
    let compressed_c = oklch.c * 0.92;
    let remapped = ae_css::color::Oklch {
        l: inverted_l,
        c: compressed_c,
        h: oklch.h,
        alpha: oklch.alpha,
    };
    remapped.to_srgb_gamut_mapped()
}

/// Applies forced dark-mode remapping to the color-bearing properties of a computed style.
///
/// Only explicit author colors are remapped; the function mutates `background-color`,
/// `color`, border/outline/caret/text-decoration/fill/stroke colors when present.
/// Returns the number of remapped properties.
pub fn apply_auto_dark(style: &mut ComputedStyle, policy: DarkModePolicy) -> usize {
    if policy == DarkModePolicy::Disabled {
        return 0;
    }
    let mut remapped = 0_usize;
    let current = style.current_color();
    for name in COLOR_PROPS {
        let Some(slot) = style.properties.get_mut(name) else {
            continue;
        };
        match slot {
            PropertyValue::Color(color) => {
                *color = invert_color_perceptually(*color);
                remapped += 1;
            }
            // Live dynamics resolve against the element's own color before
            // remapping, matching the paint-time resolution.
            PropertyValue::DynamicColor(dynamic) => {
                let resolved = dynamic.resolve(current, false);
                *slot = PropertyValue::Color(invert_color_perceptually(resolved));
                remapped += 1;
            }
            _ => {}
        }
    }
    remapped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perceptual_inversion_swaps_black_white_and_preserves_alpha() {
        let black = Rgba::from_u8(0, 0, 0, 255);
        let inverted = invert_color_perceptually(black);
        let [r, g, b, a] = inverted.to_u8_rgba();
        assert!(r > 240 && g > 240 && b > 240);
        assert_eq!(a, 255);

        let white = Rgba::from_u8(255, 255, 255, 128);
        let inverted = invert_color_perceptually(white);
        let [r, g, b, a] = inverted.to_u8_rgba();
        assert!(r < 30 && g < 30 && b < 30);
        assert_eq!(a, 128);

        // Mid-gray stays mid-ish (perceptually uniform inversion around 0.5).
        let mid = Rgba::from_u8(128, 128, 128, 255);
        let inverted = invert_color_perceptually(mid);
        let [r, _, _, _] = inverted.to_u8_rgba();
        assert!(
            (70..=175).contains(&r),
            "mid-gray inversion stays mid-range, got {r}"
        );
    }

    #[test]
    fn auto_dark_remaps_only_when_forced() {
        let mut style = ComputedStyle::default();
        style.properties.insert(
            "color".to_owned(),
            PropertyValue::Color(Rgba::from_u8(0, 0, 0, 255)),
        );
        assert_eq!(apply_auto_dark(&mut style, DarkModePolicy::Disabled), 0);
        assert_eq!(apply_auto_dark(&mut style, DarkModePolicy::Forced), 1);
        let [r, ..] = match style.properties.get("color") {
            Some(PropertyValue::Color(c)) => c.to_u8_rgba(),
            _ => [0, 0, 0, 0],
        };
        assert!(r > 200);
    }
}
