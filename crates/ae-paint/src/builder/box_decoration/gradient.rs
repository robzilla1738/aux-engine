//! Two-stop `linear-gradient()` backgrounds for square boxes.
//!
//! The parser lives here, next to `background_image_url`, because it consumes
//! exactly the computed token streams that helper already scans
//! (`background-image`, then `background`) and because its geometry is the
//! padding box only paint knows. Anything outside the supported slice —
//! repeating or radial/conic gradients, more or fewer than two stops,
//! `calc()` positions, multi-layer backgrounds, explicit interpolation
//! spaces other than `srgb`/`srgb-linear`, and the default `OKLab` space for
//! non-legacy colors — resolves to [`BackgroundGradient::Unsupported`] so the
//! caller counts it in `unresolved_images` and paints nothing. Approximating
//! any of those forms would be wrong paint.
//!
//! # Interpolation arbitration
//!
//! The rasterizer interpolates premultiplied by alpha (CSS Color 4 §12.2) in
//! an explicit space, so this module must pick the space the author wrote:
//!
//! * `in srgb-linear` selects linear-light sRGB (the corpus
//!   `srgb-linear-gradient.html` reference midpoint is `(187, 188, 0)`).
//! * `in srgb` selects gamma-encoded sRGB.
//! * With no `in` clause, two legacy colors (hex, named, `rgb()`/`hsl()`
//!   without a relative `from`) interpolate in encoded sRGB — the corpus
//!   `legacy-color-gradient.html` asserts exactly that and its reference
//!   midpoint is `(127, 128, 0)`. A non-legacy color instead defaults to
//!   `OKLab` (CSS Color 4; corpus
//!   `css-color-4-colors-default-to-oklab-gradient.html`, midpoint
//!   `(208, 169, 0)`), which this slice does not implement, so such a
//!   gradient is unsupported rather than painted in the wrong space.
//!
//! Spec: CSS Images 3 §3.1 (syntax), §3.1.1 (gradient line geometry), §3.2
//! (color stop fixing); CSS Color 4 §12 (interpolation defaults);
//! CSS Backgrounds 3 §3.9 (a gradient has no intrinsic size, so it is sized
//! to the padding-box positioning area).

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use ae_css::ComponentValue;
use ae_css::color::parse_color_from_values;
use ae_css::parser::{split_top_level_commas, trim_whitespace_slice};
use ae_css::tokenizer::Token;
use ae_css::values::LengthPercentage;
use ae_raster::{ColorSpace, LinearGradient};
use ae_style::ComputedStyle;
use ae_style::computed::PropertyValue;

use super::{BoxRect, linear_color, value_groups};

/// Outcome of resolving a box's background tokens as a linear gradient.
pub(super) enum BackgroundGradient {
    /// Neither `background-image` nor `background` carries an image function.
    None,
    /// An image is present but is not a supported two-stop `linear-gradient()`.
    Unsupported,
    /// A supported gradient, resolved against the padding box.
    Gradient(LinearGradient),
}

/// One parsed color stop before position fixing.
struct Stop {
    /// Stop color as straight-alpha linear-light sRGB channels.
    color: ae_raster::LinearColor,
    /// Whether the color was written in a legacy form (hex, named,
    /// `rgb()`/`rgba()`/`hsl()`/`hsla()` without a relative `from`).
    legacy: bool,
    /// Position as a fraction of the gradient line, when specified.
    position: Option<f64>,
}

/// Resolves the gradient in `background-image`, else in `background`,
/// mirroring the property precedence of `background_image_url`. Callers use
/// this only when no `url()` wins anywhere, so the URL path is untouched.
pub(super) fn resolve_background_gradient(
    computed: &ComputedStyle,
    padding: BoxRect,
) -> BackgroundGradient {
    for property in ["background-image", "background"] {
        let Some(PropertyValue::Tokens(tokens)) = computed.get(property) else {
            continue;
        };
        let layers = split_top_level_commas(tokens);
        if layers.len() > 1 {
            // A comma list is a multi-layer background. Painting only the
            // first layer would be partial paint, so any image layer makes
            // the whole value unsupported.
            if layers.iter().any(|layer| layer_has_image_function(layer)) {
                return BackgroundGradient::Unsupported;
            }
            continue;
        }
        let Some(layer) = layers.first() else {
            continue;
        };
        let images: Vec<&ComponentValue> = layer
            .iter()
            .filter(|component| is_image_component(component))
            .collect();
        if images.is_empty() {
            continue;
        }
        if images.len() > 1 {
            return BackgroundGradient::Unsupported;
        }
        let ComponentValue::Function { name, value } = images[0] else {
            return BackgroundGradient::Unsupported;
        };
        if !name.eq_ignore_ascii_case("linear-gradient") {
            return BackgroundGradient::Unsupported;
        }
        if !layer_extras_supported(layer, name, property == "background") {
            return BackgroundGradient::Unsupported;
        }
        return match parse_linear_gradient(value, padding, computed.current_color()) {
            Some(gradient) => BackgroundGradient::Gradient(gradient),
            None => BackgroundGradient::Unsupported,
        };
    }
    BackgroundGradient::None
}

/// Whether a token is a top-level image function (or a raw URL token, which
/// the caller's URL branch normally claims first).
fn is_image_component(component: &ComponentValue) -> bool {
    match component {
        ComponentValue::PreservedToken(Token::Url(_)) => true,
        ComponentValue::Function { name, .. } => is_image_function(name),
        _ => false,
    }
}

fn layer_has_image_function(layer: &[ComponentValue]) -> bool {
    layer.iter().any(is_image_component)
}

fn is_image_function(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "image"
            | "cross-fade"
            | "-webkit-cross-fade"
            | "element"
            | "image-set"
            | "-webkit-image-set"
    ) || lower.ends_with("gradient")
}

/// In the `background` shorthand a layer may also carry a background color,
/// the default `repeat` keyword, and the default `scroll` attachment; every
/// other extra component (position/size tokens, `no-repeat`, a non-default
/// origin/clip box, ...) changes the geometry this slice computes, so it is
/// unsupported. `background-image` layers must carry the image alone.
fn layer_extras_supported(layer: &[ComponentValue], gradient_name: &str, shorthand: bool) -> bool {
    if !shorthand {
        return layer.iter().all(|component| {
            matches!(component, ComponentValue::PreservedToken(Token::Whitespace))
                || is_image_component(component)
        });
    }
    for component in layer {
        match component {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::Function { name, .. } if name.eq_ignore_ascii_case(gradient_name) => {}
            ComponentValue::PreservedToken(Token::Ident(ident))
                if ident.eq_ignore_ascii_case("repeat") || ident.eq_ignore_ascii_case("scroll") =>
            {
                // `repeat` tiling of a gradient whose single tile exactly
                // fills the padding box paints identically to `no-repeat`
                // there, and our painting rect is the padding box.
            }
            ComponentValue::Function { name, .. }
                if matches!(
                    name.to_ascii_lowercase().as_str(),
                    "rgb" | "rgba" | "hsl" | "hsla"
                ) =>
            {
                // A shorthand background color; the cascade paints it from
                // `background-color` underneath the gradient.
            }
            other if parse_color_from_values(std::slice::from_ref(other)).is_ok() => {}
            _ => return false,
        }
    }
    true
}

/// Parses `linear-gradient()` arguments into a raster gradient over
/// `padding`. Returns `None` for every unsupported form.
fn parse_linear_gradient(
    args: &[ComponentValue],
    padding: BoxRect,
    current: ae_css::color::Rgba,
) -> Option<LinearGradient> {
    let segments: Vec<&[ComponentValue]> = split_top_level_commas(args)
        .iter()
        .map(|segment| trim_whitespace_slice(segment))
        .collect();
    if segments.is_empty() || segments.iter().any(|segment| segment.is_empty()) {
        return None;
    }
    let width = padding.width();
    let height = padding.height();
    if !(width > 0.0 && height > 0.0) {
        return None;
    }

    // The first segment may carry a direction and/or an interpolation
    // method, in that order; the remaining segments are color stops.
    let preamble = parse_preamble(segments[0], width, height)?;
    let direction = preamble.direction;
    let space_name = preamble.space;
    let stops_start = preamble.stops_start;

    let (dx, dy) = direction.unwrap_or((0.0, 1.0));
    let line_length = (width * dx).abs() + (height * dy).abs();
    if !line_length.is_finite() || line_length <= 0.0 {
        return None;
    }

    let mut stops = Vec::new();
    for segment in &segments[stops_start..] {
        stops.push(parse_stop(segment, line_length, current)?);
    }
    if stops.len() != 2 {
        return None;
    }

    let interpolation = match space_name.as_deref() {
        Some("srgb") => ColorSpace::Srgb,
        Some("srgb-linear") => ColorSpace::LinearSrgb,
        Some(_) => return None,
        None => {
            if stops.iter().all(|stop| stop.legacy) {
                ColorSpace::Srgb
            } else {
                return None;
            }
        }
    };

    // Stop fixing (CSS Images 3 §3.2) for the two-stop slice: an unspecified
    // first stop sits at 0%, an unspecified last stop at 100%, and a stop
    // before its predecessor is moved up to the predecessor's position.
    let start_pos = stops[0].position.unwrap_or(0.0);
    let mut end_pos = stops[1].position.unwrap_or(1.0);
    if end_pos < start_pos {
        end_pos = start_pos;
    }
    if !start_pos.is_finite() || !end_pos.is_finite() {
        return None;
    }

    // Gradient line geometry (CSS Images 3 §3.1.1): through the center, in
    // the direction, of length |W·sinθ| + |H·cosθ| = |W·dx| + |H·dy|.
    let center_x = f64::midpoint(padding.x0, padding.x1);
    let center_y = f64::midpoint(padding.y0, padding.y1);
    let half = line_length / 2.0;
    let gradient = LinearGradient {
        x0: as_f32(center_x - dx * half)?,
        y0: as_f32(center_y - dy * half)?,
        x1: as_f32(center_x + dx * half)?,
        y1: as_f32(center_y + dy * half)?,
        start_color: stops[0].color,
        end_color: stops[1].color,
        start_pos: as_f32(start_pos)?,
        end_pos: as_f32(end_pos)?,
        interpolation,
    };
    gradient.validate().ok()?;
    Some(gradient)
}

/// Converts an `f64` to a finite `f32`, rejecting overflow instead of
/// saturating through `as`.
fn as_f32(value: f64) -> Option<f32> {
    let converted = value as f32;
    if value.is_finite() && converted.is_finite() {
        Some(converted)
    } else {
        None
    }
}

/// The parsed first-segment preamble of a `linear-gradient()`.
struct Preamble {
    /// Unit direction vector, when the author specified one.
    direction: Option<(f64, f64)>,
    /// Interpolation color-space name, when specified with `in <space>`.
    space: Option<String>,
    /// Index of the first color-stop segment (1 when a preamble was present).
    stops_start: usize,
}

/// Parses the optional direction/interpolation preamble of the first
/// segment. A segment with no preamble is the first color stop, so the
/// stops start index stays 0. `None` is a malformed preamble (the whole
/// gradient is unsupported). Preamble never shares a segment with a stop:
/// a comma separates them.
fn parse_preamble(segment: &[ComponentValue], width: f64, height: f64) -> Option<Preamble> {
    let components: Vec<&ComponentValue> = segment
        .iter()
        .filter(|component| !matches!(component, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    let ident_at = |index: usize| -> Option<&str> {
        match components.get(index) {
            Some(ComponentValue::PreservedToken(Token::Ident(ident))) => Some(ident),
            _ => None,
        }
    };
    let mut index = 0_usize;
    let mut direction: Option<(f64, f64)> = None;
    if ident_at(0).is_some_and(|ident| ident.eq_ignore_ascii_case("to")) {
        index = 1;
        let mut sides: Vec<String> = Vec::new();
        while let Some(ident) = ident_at(index)
            && matches!(
                ident.to_ascii_lowercase().as_str(),
                "top" | "right" | "bottom" | "left"
            )
        {
            sides.push(ident.to_ascii_lowercase());
            index += 1;
        }
        direction = Some(parse_direction(&sides, width, height)?);
    } else if matches!(
        components.first(),
        Some(ComponentValue::PreservedToken(Token::Dimension { .. }))
    ) {
        direction = Some(parse_angle(components[0])?);
        index = 1;
    }
    let mut space_name: Option<String> = None;
    if ident_at(index).is_some_and(|ident| ident.eq_ignore_ascii_case("in")) {
        let space = ident_at(index + 1)?;
        space_name = Some(space.to_ascii_lowercase());
        index += 2;
    }
    if index == 0 {
        return Some(Preamble {
            direction: None,
            space: None,
            stops_start: 0,
        });
    }
    if index != components.len() {
        return None;
    }
    Some(Preamble {
        direction,
        space: space_name,
        stops_start: 1,
    })
}

/// Resolves `to <side>` / `to <side> <side>` keywords to a unit vector in
/// screen coordinates (x right, y down). Axis keywords are the fixed
/// directions of CSS Images 3 §3.1; a corner keyword points along `(±H, ±W)`
/// so the gradient line's perpendicular passes through the two neighboring
/// corners ("magic corners", §3.1.1).
fn parse_direction(sides: &[String], width: f64, height: f64) -> Option<(f64, f64)> {
    let side = |name: &str| sides.iter().any(|side| side == name);
    let vertical = side("top")
        .then_some(-1.0)
        .or_else(|| side("bottom").then_some(1.0));
    let horizontal = side("left")
        .then_some(-1.0)
        .or_else(|| side("right").then_some(1.0));
    match (horizontal, vertical) {
        (Some(x), None) if sides.len() == 1 => Some((x, 0.0)),
        (None, Some(y)) if sides.len() == 1 => Some((0.0, y)),
        (Some(x), Some(y)) if sides.len() == 2 => {
            let vx = x * height;
            let vy = y * width;
            let length = vx.hypot(vy);
            if length <= 0.0 || !length.is_finite() {
                return None;
            }
            Some((vx / length, vy / length))
        }
        _ => None,
    }
}

/// Parses one angle dimension token: a bare `<angle>` is the direction when
/// it is the only preamble component before the stops. Dimension tokens
/// only; unitless numbers and `calc()` are rejected by the caller.
fn parse_angle(component: &ComponentValue) -> Option<(f64, f64)> {
    let ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) = component else {
        return None;
    };
    if !value.is_finite() {
        return None;
    }
    let radians = if unit.eq_ignore_ascii_case("deg") {
        value.to_radians()
    } else if unit.eq_ignore_ascii_case("grad") {
        value * std::f64::consts::PI / 200.0
    } else if unit.eq_ignore_ascii_case("rad") {
        *value
    } else if unit.eq_ignore_ascii_case("turn") {
        value * std::f64::consts::TAU
    } else {
        return None;
    };
    // CSS angle 0deg points up and positive angles rotate clockwise.
    Some((radians.sin(), -radians.cos()))
}

/// Parses one color-stop segment: a color, then at most one position.
fn parse_stop(
    segment: &[ComponentValue],
    line_length: f64,
    current: ae_css::color::Rgba,
) -> Option<Stop> {
    let groups = value_groups(segment);
    let (color_group, position_groups) = groups.split_first()?;
    if position_groups.len() > 1 {
        // Double-position syntax packs two hard stops into one stop; the
        // two-stop slice rejects it rather than guessing.
        return None;
    }
    let parsed = parse_color_from_values(color_group).ok()?;
    let rgba = parsed.resolve(current, false);
    let color = linear_color(rgba)?;
    let position = match position_groups.first() {
        None => None,
        Some(group) => Some(parse_stop_position(group, line_length)?),
    };
    Some(Stop {
        color,
        legacy: is_legacy_color_group(color_group),
        position,
    })
}

/// Resolves a stop position to a fraction of the gradient line: percentages
/// are of the line length (CSS Images 3 §3.2); absolute lengths are measured
/// along the line from the starting point.
fn parse_stop_position(group: &[ComponentValue], line_length: f64) -> Option<f64> {
    match group {
        [ComponentValue::PreservedToken(Token::Percentage { value, .. })] => {
            if value.is_finite() {
                Some(value / 100.0)
            } else {
                None
            }
        }
        [ComponentValue::PreservedToken(Token::Number { value, .. })] if *value == 0.0 => Some(0.0),
        _ => match LengthPercentage::parse(group) {
            Ok(LengthPercentage::Length(value, unit)) => {
                let px = unit.to_px_absolute(value)?;
                if px.is_finite() {
                    Some(px / line_length)
                } else {
                    None
                }
            }
            _ => None,
        },
    }
}

/// Whether a color group uses a legacy form whose default interpolation
/// space is encoded sRGB (CSS Color 4 §12.1). Relative colors
/// (`rgb(from ...)`) and every other modern function are not legacy.
fn is_legacy_color_group(group: &[ComponentValue]) -> bool {
    match group.first() {
        Some(ComponentValue::PreservedToken(Token::Hash { .. } | Token::Ident(_))) => true,
        Some(ComponentValue::Function { name, value }) => {
            if !matches!(
                name.to_ascii_lowercase().as_str(),
                "rgb" | "rgba" | "hsl" | "hsla"
            ) {
                return false;
            }
            // A relative color starts its arguments with the `from` keyword.
            !value_group_is_from(value)
        }
        _ => false,
    }
}

fn value_group_is_from(values: &[ComponentValue]) -> bool {
    let trimmed = trim_whitespace_slice(values);
    matches!(
        trimmed.first(),
        Some(ComponentValue::PreservedToken(Token::Ident(ident)))
        if ident.eq_ignore_ascii_case("from")
    )
}
