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
use ae_css::color::parse_color_from_values_with_context;
use ae_css::parser::{split_top_level_commas, trim_whitespace_slice};
use ae_css::tokenizer::Token;
use ae_css::values::{LengthPercentage, ValueContext, parse_angle as parse_css_angle};
use ae_raster::{
    ColorSpace, GradientKind, GradientSpace, GradientStop, LinearColor, LinearGradient,
};
use ae_style::ComputedStyle;
use ae_style::computed::PropertyValue;

use super::{BoxRect, linear_color, value_groups};

/// Outcome of resolving a box's background tokens as gradient layers.
pub(super) enum BackgroundGradients {
    /// Neither `background-image` nor `background` carries a gradient, or a
    /// `url()` image takes precedence.
    None,
    /// An image function is present but unsupported or malformed.
    Unsupported,
    /// Ordered gradient layers in paint order (bottommost first, topmost last).
    Layers(Vec<ResolvedGradient>),
}

/// One resolved CSS gradient layer ready for display-list emission.
pub(super) enum ResolvedGradient {
    /// Two-stop linear gradient eligible for fast-path `LinearGradientRect`.
    TwoStopLinear(LinearGradient),
    /// General N-stop linear, radial, or conic gradient (or Oklab / repeating).
    Multi {
        kind: GradientKind,
        stops: Vec<GradientStop>,
        repeating: bool,
        space: GradientSpace,
    },
}

/// One parsed color-stop item before position resolution.
enum StopItem {
    Stop {
        color: LinearColor,
        legacy: bool,
        position: Option<f64>,
    },
    Hint(f64),
}

#[derive(Clone, Copy)]
struct ResolvedStop {
    color: LinearColor,
    legacy: bool,
    position: Option<f64>,
    hint_before: Option<f64>,
}

/// Resolves all gradient layers in `background-image`, else in `background`.
/// Returns `None` if a `url()` layer is present so the image store path keeps
/// exact precedence and diagnostics.
pub(super) fn resolve_background_gradients(
    computed: &ComputedStyle,
    padding: BoxRect,
) -> BackgroundGradients {
    resolve_gradients_for_properties(
        computed,
        padding,
        &[("background-image", false), ("background", true)],
    )
}

/// Resolves gradient layers in `mask-image`, `-webkit-mask-image`, `mask`, or
/// `-webkit-mask` when no `url()` mask reference takes precedence.
///
/// Spec: CSS Masking Module Level 1 §§5.1, 7.4.
pub(super) fn resolve_mask_gradients(
    computed: &ComputedStyle,
    mask_box: BoxRect,
) -> BackgroundGradients {
    resolve_gradients_for_properties(
        computed,
        mask_box,
        &[
            ("mask-image", false),
            ("-webkit-mask-image", false),
            ("mask", true),
            ("-webkit-mask", true),
        ],
    )
}

fn resolve_gradients_for_properties(
    computed: &ComputedStyle,
    box_rect: BoxRect,
    properties: &[(&str, bool)],
) -> BackgroundGradients {
    let ctx = gradient_value_context(computed);
    let current = computed.current_color();
    for &(property, shorthand) in properties {
        let Some(value) = computed.get(property) else {
            continue;
        };
        if let PropertyValue::Keyword(keyword) = value {
            if keyword.eq_ignore_ascii_case("none") {
                return BackgroundGradients::None;
            }
            return BackgroundGradients::Unsupported;
        }
        let PropertyValue::Tokens(tokens) = value else {
            continue;
        };
        let layers = split_top_level_commas(tokens);
        if layers.iter().any(|layer| layer_has_url(layer)) {
            return BackgroundGradients::None;
        }
        let mut resolved = Vec::new();
        // CSS Backgrounds 3 §3.2 / CSS Masking 1 §5.1: layer 0 is topmost; paint from bottom to top.
        for layer in layers.iter().rev() {
            match resolve_single_layer(layer, shorthand, box_rect, current, &ctx) {
                LayerResult::Skip => {}
                LayerResult::Unsupported => return BackgroundGradients::Unsupported,
                LayerResult::Gradient(gradient) => resolved.push(gradient),
            }
        }
        if !resolved.is_empty() {
            return BackgroundGradients::Layers(resolved);
        }
        if !shorthand {
            return BackgroundGradients::None;
        }
    }
    BackgroundGradients::None
}

enum LayerResult {
    Skip,
    Unsupported,
    Gradient(ResolvedGradient),
}

fn resolve_single_layer(
    layer: &[ComponentValue],
    shorthand: bool,
    padding: BoxRect,
    current: ae_css::color::Rgba,
    ctx: &ValueContext,
) -> LayerResult {
    let trimmed = trim_whitespace_slice(layer);
    if !shorthand
        && matches!(
            trimmed,
            [ComponentValue::PreservedToken(Token::Ident(ident))]
            if ident.eq_ignore_ascii_case("none")
        )
    {
        return LayerResult::Skip;
    }
    let images: Vec<&ComponentValue> = layer
        .iter()
        .filter(|component| is_image_component(component))
        .collect();
    if images.is_empty() {
        return if shorthand || trimmed.is_empty() {
            LayerResult::Skip
        } else {
            LayerResult::Unsupported
        };
    }
    if images.len() > 1 {
        return LayerResult::Unsupported;
    }
    let ComponentValue::Function { name, value } = images[0] else {
        return LayerResult::Unsupported;
    };
    if !layer_extras_supported(layer, name, shorthand) {
        return LayerResult::Unsupported;
    }
    let lower = name.to_ascii_lowercase();
    let parsed = match lower.as_str() {
        "linear-gradient" => parse_linear_gradient(value, padding, current, ctx, false),
        "repeating-linear-gradient" => parse_linear_gradient(value, padding, current, ctx, true),
        "radial-gradient" => parse_radial_gradient(value, padding, current, ctx, false),
        "repeating-radial-gradient" => parse_radial_gradient(value, padding, current, ctx, true),
        "conic-gradient" => parse_conic_gradient(value, padding, current, ctx, false),
        "repeating-conic-gradient" => parse_conic_gradient(value, padding, current, ctx, true),
        _ => None,
    };
    match parsed {
        Some(gradient) => LayerResult::Gradient(gradient),
        None => LayerResult::Unsupported,
    }
}

fn gradient_value_context(computed: &ComputedStyle) -> ValueContext {
    let font_size = computed.font_size_px().unwrap_or(16.0);
    let root_font_size = computed.root_font_size_px.unwrap_or(16.0);
    ValueContext {
        font_size,
        root_font_size,
        line_height: font_size * 1.2,
        root_line_height: root_font_size * 1.2,
        ..ValueContext::default()
    }
}

fn layer_has_url(layer: &[ComponentValue]) -> bool {
    layer.iter().any(|component| match component {
        ComponentValue::PreservedToken(Token::Url(_)) => true,
        ComponentValue::Function { name, value } => {
            name.eq_ignore_ascii_case("url") || layer_has_url(value)
        }
        ComponentValue::SimpleBlock { value, .. } => layer_has_url(value),
        ComponentValue::PreservedToken(_) => false,
    })
}

fn is_image_component(component: &ComponentValue) -> bool {
    match component {
        ComponentValue::PreservedToken(Token::Url(_)) => true,
        ComponentValue::Function { name, .. } => is_image_function(name),
        _ => false,
    }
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
                if matches!(
                    ident.to_ascii_lowercase().as_str(),
                    "repeat"
                        | "no-repeat"
                        | "repeat-x"
                        | "repeat-y"
                        | "scroll"
                        | "border-box"
                        | "padding-box"
                        | "content-box"
                        | "center"
                        | "top"
                        | "bottom"
                        | "left"
                        | "right"
                ) => {}
            other
                if parse_color_from_values_with_context(
                    std::slice::from_ref(other),
                    &ValueContext::default(),
                )
                .is_ok() => {}
            _ => return false,
        }
    }
    true
}

fn split_gradient_segments(args: &[ComponentValue]) -> Option<Vec<&[ComponentValue]>> {
    let segments: Vec<&[ComponentValue]> = split_top_level_commas(args)
        .iter()
        .map(|segment| trim_whitespace_slice(segment))
        .collect();
    if segments.is_empty() || segments.iter().any(|segment| segment.is_empty()) {
        return None;
    }
    Some(segments)
}

fn parse_linear_gradient(
    args: &[ComponentValue],
    padding: BoxRect,
    current: ae_css::color::Rgba,
    ctx: &ValueContext,
    repeating: bool,
) -> Option<ResolvedGradient> {
    let segments = split_gradient_segments(args)?;
    let (width, height) = (padding.width(), padding.height());
    if !(width > 0.0 && height > 0.0) {
        return None;
    }
    let preamble = parse_linear_preamble(segments[0], width, height)?;
    let (dx, dy) = preamble.direction.unwrap_or((0.0, 1.0));
    let line_length = (width * dx).abs() + (height * dy).abs();
    if !line_length.is_finite() || line_length <= 0.0 {
        return None;
    }

    let (stops, space) = parse_stop_list(
        &segments[preamble.stops_start..],
        preamble.space.as_deref(),
        current,
        ctx,
        |group| parse_linear_stop_position(group, line_length, ctx),
    )?;

    let center_x = f64::midpoint(padding.x0, padding.x1);
    let center_y = f64::midpoint(padding.y0, padding.y1);
    let half = line_length / 2.0;
    let x0 = as_f32(center_x - dx * half)?;
    let y0 = as_f32(center_y - dy * half)?;
    let x1 = as_f32(center_x + dx * half)?;
    let y1 = as_f32(center_y + dy * half)?;

    if !repeating
        && stops.len() == 2
        && let Some(interpolation) = fast_color_space(space)
    {
        let gradient = LinearGradient {
            x0,
            y0,
            x1,
            y1,
            start_color: stops[0].color,
            end_color: stops[1].color,
            start_pos: stops[0].offset,
            end_pos: stops[1].offset,
            interpolation,
        };
        if gradient.validate().is_ok() {
            return Some(ResolvedGradient::TwoStopLinear(gradient));
        }
    }

    Some(ResolvedGradient::Multi {
        kind: GradientKind::Linear { x0, y0, x1, y1 },
        stops,
        repeating,
        space,
    })
}

fn parse_radial_gradient(
    args: &[ComponentValue],
    padding: BoxRect,
    current: ae_css::color::Rgba,
    ctx: &ValueContext,
    repeating: bool,
) -> Option<ResolvedGradient> {
    let segments = split_gradient_segments(args)?;
    let (width, height) = (padding.width(), padding.height());
    if !(width > 0.0 && height > 0.0) {
        return None;
    }
    let preamble = if is_radial_preamble_candidate(segments[0]) {
        parse_radial_preamble(segments[0], width, height, ctx)?
    } else {
        RadialPreamble::default_for(width, height)
    };
    let stops_start = usize::from(preamble.consumed);
    let ray_length = preamble.rx.max(1e-6);
    let (stops, space) = parse_stop_list(
        &segments[stops_start..],
        preamble.space.as_deref(),
        current,
        ctx,
        |group| parse_linear_stop_position(group, ray_length, ctx),
    )?;
    Some(ResolvedGradient::Multi {
        kind: GradientKind::Radial {
            cx: as_f32(padding.x0 + preamble.cx)?,
            cy: as_f32(padding.y0 + preamble.cy)?,
            rx: as_f32(preamble.rx)?,
            ry: as_f32(preamble.ry)?,
        },
        stops,
        repeating,
        space,
    })
}

fn parse_conic_gradient(
    args: &[ComponentValue],
    padding: BoxRect,
    current: ae_css::color::Rgba,
    ctx: &ValueContext,
    repeating: bool,
) -> Option<ResolvedGradient> {
    let segments = split_gradient_segments(args)?;
    let (width, height) = (padding.width(), padding.height());
    if !(width > 0.0 && height > 0.0) {
        return None;
    }
    let preamble = if is_conic_preamble_candidate(segments[0]) {
        parse_conic_preamble(segments[0], width, height, ctx)?
    } else {
        ConicPreamble {
            angle_rad: 0.0,
            cx: width / 2.0,
            cy: height / 2.0,
            space: None,
            consumed: false,
        }
    };
    let stops_start = usize::from(preamble.consumed);
    let (stops, space) = parse_stop_list(
        &segments[stops_start..],
        preamble.space.as_deref(),
        current,
        ctx,
        parse_conic_stop_position,
    )?;
    Some(ResolvedGradient::Multi {
        kind: GradientKind::Conic {
            cx: as_f32(padding.x0 + preamble.cx)?,
            cy: as_f32(padding.y0 + preamble.cy)?,
            angle_rad: as_f32(preamble.angle_rad)?,
        },
        stops,
        repeating,
        space,
    })
}

fn fast_color_space(space: GradientSpace) -> Option<ColorSpace> {
    match space {
        GradientSpace::Srgb => Some(ColorSpace::Srgb),
        GradientSpace::LinearSrgb => Some(ColorSpace::LinearSrgb),
        GradientSpace::Oklab => None,
    }
}

fn parse_interpolation_space(name: Option<&str>, all_legacy: bool) -> Option<GradientSpace> {
    match name {
        Some("srgb") => Some(GradientSpace::Srgb),
        Some("srgb-linear") => Some(GradientSpace::LinearSrgb),
        Some("oklab") => Some(GradientSpace::Oklab),
        Some(_) => None,
        None => Some(if all_legacy {
            GradientSpace::Srgb
        } else {
            GradientSpace::Oklab
        }),
    }
}

fn parse_stop_list<F>(
    segments: &[&[ComponentValue]],
    explicit_space: Option<&str>,
    current: ae_css::color::Rgba,
    ctx: &ValueContext,
    parse_pos: F,
) -> Option<(Vec<GradientStop>, GradientSpace)>
where
    F: Fn(&[ComponentValue]) -> Option<f64>,
{
    let mut items: Vec<StopItem> = Vec::new();
    let mut stop_segment_count = 0_usize;
    for segment in segments {
        let groups = value_groups(segment);
        let first = groups.first()?;
        if groups.len() == 1
            && parse_color_from_values_with_context(first, ctx).is_err()
            && let Some(hint) = parse_pos(first)
        {
            items.push(StopItem::Hint(hint));
            continue;
        }
        if groups.len() > 3 {
            return None;
        }
        let parsed_color = parse_color_from_values_with_context(first, ctx).ok()?;
        let color = linear_color(parsed_color.resolve(current, false))?;
        let legacy = is_legacy_color_group(first);
        stop_segment_count += 1;
        match groups.len() {
            1 => items.push(StopItem::Stop {
                color,
                legacy,
                position: None,
            }),
            2 => items.push(StopItem::Stop {
                color,
                legacy,
                position: Some(parse_pos(groups[1])?),
            }),
            3 => {
                items.push(StopItem::Stop {
                    color,
                    legacy,
                    position: Some(parse_pos(groups[1])?),
                });
                items.push(StopItem::Stop {
                    color,
                    legacy,
                    position: Some(parse_pos(groups[2])?),
                });
            }
            _ => return None,
        }
    }
    if stop_segment_count < 2 || items.is_empty() {
        return None;
    }
    let mut resolved = resolve_stop_items(&items)?;
    let all_legacy = resolved.iter().all(|stop| stop.legacy);
    let space = parse_interpolation_space(explicit_space, all_legacy)?;
    fix_stop_positions(&mut resolved)?;
    expand_hints_and_convert(&resolved, space)
}

fn resolve_stop_items(items: &[StopItem]) -> Option<Vec<ResolvedStop>> {
    let mut out = Vec::new();
    let mut pending_hint: Option<f64> = None;
    for item in items {
        match *item {
            StopItem::Hint(pos) => {
                if out.is_empty() || pending_hint.is_some() {
                    return None;
                }
                pending_hint = Some(pos);
            }
            StopItem::Stop {
                color,
                legacy,
                position,
            } => {
                out.push(ResolvedStop {
                    color,
                    legacy,
                    position,
                    hint_before: pending_hint.take(),
                });
            }
        }
    }
    if pending_hint.is_some() || out.len() < 2 {
        return None;
    }
    Some(out)
}

fn fix_stop_positions(stops: &mut [ResolvedStop]) -> Option<()> {
    if stops[0].position.is_none() {
        stops[0].position = Some(0.0);
    }
    let last = stops.len() - 1;
    if stops[last].position.is_none() {
        stops[last].position = Some(1.0);
    }
    let mut max_so_far = f64::NEG_INFINITY;
    for stop in stops.iter_mut() {
        if let Some(pos) = stop.position {
            if !pos.is_finite() {
                return None;
            }
            let clamped = pos.max(max_so_far);
            stop.position = Some(clamped);
            max_so_far = clamped;
        }
    }
    let mut idx = 0_usize;
    while idx < stops.len() {
        if stops[idx].position.is_some() {
            idx += 1;
            continue;
        }
        let prev_idx = idx - 1;
        let mut next_idx = idx + 1;
        while next_idx < stops.len() && stops[next_idx].position.is_none() {
            next_idx += 1;
        }
        let start_p = stops[prev_idx].position?;
        let end_p = stops[next_idx].position?;
        let span = next_idx - prev_idx;
        for offset in 1..span {
            let frac = (offset as f64) / (span as f64);
            stops[prev_idx + offset].position = Some(start_p + (end_p - start_p) * frac);
        }
        idx = next_idx + 1;
    }
    Some(())
}

fn expand_hints_and_convert(
    stops: &[ResolvedStop],
    space: GradientSpace,
) -> Option<(Vec<GradientStop>, GradientSpace)> {
    const HINT_SAMPLES: usize = 7;
    let mut out = Vec::with_capacity(stops.len());
    for (idx, stop) in stops.iter().enumerate() {
        let p1 = stop.position?;
        if let Some(hint_raw) = stop.hint_before
            && idx > 0
        {
            let prev = stops[idx - 1];
            let p0 = prev.position?;
            let span = p1 - p0;
            if span > 1e-6 {
                let h_rel = ((hint_raw - p0) / span).clamp(0.001, 0.999);
                let exp = -std::f64::consts::LN_2 / h_rel.ln();
                for step in 1..=HINT_SAMPLES {
                    let frac = (step as f64) / ((HINT_SAMPLES + 1) as f64);
                    let pos = p0 + span * frac;
                    let c_weight = frac.powf(exp);
                    let color = blend_stop_color(prev.color, stop.color, c_weight as f32, space);
                    out.push(GradientStop {
                        offset: as_f32(pos)?,
                        color,
                    });
                }
            }
        }
        out.push(GradientStop {
            offset: as_f32(p1)?,
            color: stop.color,
        });
    }
    Some((out, space))
}

fn blend_stop_color(
    start: LinearColor,
    end: LinearColor,
    factor: f32,
    space: GradientSpace,
) -> LinearColor {
    let alpha = start.a + (end.a - start.a) * factor;
    if alpha <= 0.0 {
        return LinearColor::TRANSPARENT;
    }
    let encode_srgb = matches!(space, GradientSpace::Srgb);
    if matches!(space, GradientSpace::Oklab) {
        let [l0, a0, b0] = rgb_to_oklab(start.r, start.g, start.b);
        let [l1, a1, b1] = rgb_to_oklab(end.r, end.g, end.b);
        let l = (l0 * start.a + (l1 * end.a - l0 * start.a) * factor) / alpha;
        let a = (a0 * start.a + (a1 * end.a - a0 * start.a) * factor) / alpha;
        let b = (b0 * start.a + (b1 * end.a - b0 * start.a) * factor) / alpha;
        let (r, g, bl) = oklab_to_rgb(l, a, b);
        return LinearColor {
            r: r.clamp(0.0, 1.0),
            g: g.clamp(0.0, 1.0),
            b: bl.clamp(0.0, 1.0),
            a: alpha,
        };
    }
    let chan = |c0: f32, c1: f32| {
        let (e0, e1) = if encode_srgb {
            (srgb_encode(c0), srgb_encode(c1))
        } else {
            (c0, c1)
        };
        let straight = (e0 * start.a + (e1 * end.a - e0 * start.a) * factor) / alpha;
        if encode_srgb {
            srgb_decode(straight)
        } else {
            straight
        }
    };
    LinearColor {
        r: chan(start.r, end.r),
        g: chan(start.g, end.g),
        b: chan(start.b, end.b),
        a: alpha,
    }
}

#[allow(clippy::many_single_char_names)]
fn srgb_encode(linear: f32) -> f32 {
    if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

fn srgb_decode(encoded: f32) -> f32 {
    if encoded <= 0.04045 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    }
}

#[allow(clippy::many_single_char_names)]
fn rgb_to_oklab(r: f32, g: f32, b: f32) -> [f32; 3] {
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

#[allow(clippy::many_single_char_names)]
fn oklab_to_rgb(l: f32, a: f32, b: f32) -> (f32, f32, f32) {
    let lv = (l + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
    let mv = (l - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
    let sv = (l - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
    (
        4.076_741_7 * lv - 3.307_711_6 * mv + 0.230_969_94 * sv,
        -1.268_438 * lv + 2.609_757_4 * mv - 0.341_319_38 * sv,
        -0.004_196_086 * lv - 0.703_418_6 * mv + 1.707_614_7 * sv,
    )
}

fn as_f32(value: f64) -> Option<f32> {
    let converted = value as f32;
    if value.is_finite() && converted.is_finite() {
        Some(converted)
    } else {
        None
    }
}

struct LinearPreamble {
    direction: Option<(f64, f64)>,
    space: Option<String>,
    stops_start: usize,
}

fn parse_linear_preamble(
    segment: &[ComponentValue],
    width: f64,
    height: f64,
) -> Option<LinearPreamble> {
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
    } else if let Some(first) = components.first()
        && let Ok(angle) = parse_css_angle(std::slice::from_ref(*first))
    {
        let rad = angle.to_radians();
        if !rad.is_finite() {
            return None;
        }
        direction = Some((rad.sin(), -rad.cos()));
        index = 1;
    }
    let mut space_name: Option<String> = None;
    if ident_at(index).is_some_and(|ident| ident.eq_ignore_ascii_case("in")) {
        let space = ident_at(index + 1)?;
        space_name = Some(space.to_ascii_lowercase());
        index += 2;
    }
    if index == 0 {
        return Some(LinearPreamble {
            direction: None,
            space: None,
            stops_start: 0,
        });
    }
    if index != components.len() {
        return None;
    }
    Some(LinearPreamble {
        direction,
        space: space_name,
        stops_start: 1,
    })
}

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

struct RadialPreamble {
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    space: Option<String>,
    consumed: bool,
}

impl RadialPreamble {
    fn default_for(width: f64, height: f64) -> Self {
        let (rx, ry) = radial_extent_radii(
            RadialShape::Ellipse,
            RadialExtent::FarthestCorner,
            width / 2.0,
            height / 2.0,
            width,
            height,
        );
        Self {
            cx: width / 2.0,
            cy: height / 2.0,
            rx,
            ry,
            space: None,
            consumed: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RadialShape {
    Circle,
    Ellipse,
}

#[derive(Clone, Copy)]
enum RadialExtent {
    ClosestSide,
    FarthestSide,
    ClosestCorner,
    FarthestCorner,
}

fn is_radial_preamble_candidate(segment: &[ComponentValue]) -> bool {
    let comps: Vec<&ComponentValue> = segment
        .iter()
        .filter(|c| !matches!(c, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    let Some(first) = comps.first() else {
        return false;
    };
    match first {
        ComponentValue::PreservedToken(
            Token::Dimension { .. } | Token::Percentage { .. } | Token::Number { .. },
        ) => true,
        ComponentValue::PreservedToken(Token::Ident(ident)) => {
            let lower = ident.to_ascii_lowercase();
            matches!(
                lower.as_str(),
                "circle"
                    | "ellipse"
                    | "closest-side"
                    | "farthest-side"
                    | "closest-corner"
                    | "farthest-corner"
                    | "at"
                    | "in"
            )
        }
        ComponentValue::Function { name, .. } => {
            matches!(
                name.to_ascii_lowercase().as_str(),
                "calc" | "min" | "max" | "clamp"
            )
        }
        _ => false,
    }
}

fn parse_radial_preamble(
    segment: &[ComponentValue],
    width: f64,
    height: f64,
    ctx: &ValueContext,
) -> Option<RadialPreamble> {
    let comps: Vec<&ComponentValue> = segment
        .iter()
        .filter(|c| !matches!(c, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    let mut shape: Option<RadialShape> = None;
    let mut extent: Option<RadialExtent> = None;
    let mut explicit_radii: Vec<&ComponentValue> = Vec::new();
    let mut pos_tokens: Option<&[&ComponentValue]> = None;
    let mut space: Option<String> = None;

    let mut i = 0_usize;
    while i < comps.len() {
        if let ComponentValue::PreservedToken(Token::Ident(ident)) = comps[i] {
            let lower = ident.to_ascii_lowercase();
            match lower.as_str() {
                "circle" if shape.is_none() => {
                    shape = Some(RadialShape::Circle);
                    i += 1;
                    continue;
                }
                "ellipse" if shape.is_none() => {
                    shape = Some(RadialShape::Ellipse);
                    i += 1;
                    continue;
                }
                "closest-side" if extent.is_none() && explicit_radii.is_empty() => {
                    extent = Some(RadialExtent::ClosestSide);
                    i += 1;
                    continue;
                }
                "farthest-side" if extent.is_none() && explicit_radii.is_empty() => {
                    extent = Some(RadialExtent::FarthestSide);
                    i += 1;
                    continue;
                }
                "closest-corner" if extent.is_none() && explicit_radii.is_empty() => {
                    extent = Some(RadialExtent::ClosestCorner);
                    i += 1;
                    continue;
                }
                "farthest-corner" if extent.is_none() && explicit_radii.is_empty() => {
                    extent = Some(RadialExtent::FarthestCorner);
                    i += 1;
                    continue;
                }
                "at" => {
                    let rest = &comps[i + 1..];
                    let in_pos = rest.iter().position(|c| {
                        matches!(c, ComponentValue::PreservedToken(Token::Ident(k)) if k.eq_ignore_ascii_case("in"))
                    });
                    let end = in_pos.unwrap_or(rest.len());
                    if end == 0 {
                        return None;
                    }
                    pos_tokens = Some(&rest[..end]);
                    i += 1 + end;
                    continue;
                }
                "in" => {
                    let Some(ComponentValue::PreservedToken(Token::Ident(sp))) = comps.get(i + 1)
                    else {
                        return None;
                    };
                    space = Some(sp.to_ascii_lowercase());
                    i += 2;
                    continue;
                }
                _ => return None,
            }
        }
        if extent.is_some() || explicit_radii.len() >= 2 {
            return None;
        }
        explicit_radii.push(comps[i]);
        i += 1;
    }

    let (cx, cy) = match pos_tokens {
        Some(tokens) => parse_position(tokens, width, height, ctx)?,
        None => (width / 2.0, height / 2.0),
    };
    let (rx, ry) = match explicit_radii.as_slice() {
        [] => radial_extent_radii(
            shape.unwrap_or(RadialShape::Ellipse),
            extent.unwrap_or(RadialExtent::FarthestCorner),
            cx,
            cy,
            width,
            height,
        ),
        [r] => {
            if shape == Some(RadialShape::Ellipse) {
                return None;
            }
            let basis = width.hypot(height) / std::f64::consts::SQRT_2;
            let rad = resolve_len_pct(r, basis, ctx)?;
            if rad < 0.0 {
                return None;
            }
            (rad, rad)
        }
        [horiz_tok, vert_tok] => {
            if shape == Some(RadialShape::Circle) {
                return None;
            }
            let rx = resolve_len_pct(horiz_tok, width, ctx)?;
            let ry = resolve_len_pct(vert_tok, height, ctx)?;
            if rx < 0.0 || ry < 0.0 {
                return None;
            }
            (rx, ry)
        }
        _ => return None,
    };

    Some(RadialPreamble {
        cx,
        cy,
        rx,
        ry,
        space,
        consumed: true,
    })
}

fn radial_extent_radii(
    shape: RadialShape,
    extent: RadialExtent,
    cx: f64,
    cy: f64,
    width: f64,
    height: f64,
) -> (f64, f64) {
    let horiz_min = cx.abs().min((width - cx).abs());
    let horiz_max = cx.abs().max((width - cx).abs());
    let vert_min = cy.abs().min((height - cy).abs());
    let vert_max = cy.abs().max((height - cy).abs());
    match (shape, extent) {
        (RadialShape::Circle, RadialExtent::ClosestSide) => {
            let r = horiz_min.min(vert_min);
            (r, r)
        }
        (RadialShape::Circle, RadialExtent::FarthestSide) => {
            let r = horiz_max.max(vert_max);
            (r, r)
        }
        (RadialShape::Circle, RadialExtent::ClosestCorner) => {
            let r = horiz_min.hypot(vert_min);
            (r, r)
        }
        (RadialShape::Circle, RadialExtent::FarthestCorner) => {
            let r = horiz_max.hypot(vert_max);
            (r, r)
        }
        (RadialShape::Ellipse, RadialExtent::ClosestSide) => (horiz_min, vert_min),
        (RadialShape::Ellipse, RadialExtent::FarthestSide) => (horiz_max, vert_max),
        (RadialShape::Ellipse, RadialExtent::ClosestCorner) => (
            horiz_min * std::f64::consts::SQRT_2,
            vert_min * std::f64::consts::SQRT_2,
        ),
        (RadialShape::Ellipse, RadialExtent::FarthestCorner) => (
            horiz_max * std::f64::consts::SQRT_2,
            vert_max * std::f64::consts::SQRT_2,
        ),
    }
}

struct ConicPreamble {
    angle_rad: f64,
    cx: f64,
    cy: f64,
    space: Option<String>,
    consumed: bool,
}

fn is_conic_preamble_candidate(segment: &[ComponentValue]) -> bool {
    let Some(first) = segment
        .iter()
        .find(|c| !matches!(c, ComponentValue::PreservedToken(Token::Whitespace)))
    else {
        return false;
    };
    matches!(
        first,
        ComponentValue::PreservedToken(Token::Ident(ident))
        if matches!(ident.to_ascii_lowercase().as_str(), "from" | "at" | "in")
    )
}

fn parse_conic_preamble(
    segment: &[ComponentValue],
    width: f64,
    height: f64,
    ctx: &ValueContext,
) -> Option<ConicPreamble> {
    let comps: Vec<&ComponentValue> = segment
        .iter()
        .filter(|c| !matches!(c, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    let mut angle_rad = 0.0_f64;
    let mut pos: Option<(f64, f64)> = None;
    let mut space: Option<String> = None;
    let mut i = 0_usize;
    while i < comps.len() {
        let ComponentValue::PreservedToken(Token::Ident(ident)) = comps[i] else {
            return None;
        };
        let lower = ident.to_ascii_lowercase();
        match lower.as_str() {
            "from" => {
                let tok = *comps.get(i + 1)?;
                angle_rad = parse_css_angle(std::slice::from_ref(tok))
                    .ok()?
                    .to_radians();
                i += 2;
            }
            "at" => {
                let rest = &comps[i + 1..];
                let in_pos = rest.iter().position(|c| {
                    matches!(c, ComponentValue::PreservedToken(Token::Ident(k)) if k.eq_ignore_ascii_case("in"))
                });
                let end = in_pos.unwrap_or(rest.len());
                pos = Some(parse_position(&rest[..end], width, height, ctx)?);
                i += 1 + end;
            }
            "in" => {
                let Some(ComponentValue::PreservedToken(Token::Ident(sp))) = comps.get(i + 1)
                else {
                    return None;
                };
                space = Some(sp.to_ascii_lowercase());
                i += 2;
            }
            _ => return None,
        }
    }
    let (cx, cy) = pos.unwrap_or((width / 2.0, height / 2.0));
    Some(ConicPreamble {
        angle_rad,
        cx,
        cy,
        space,
        consumed: true,
    })
}

fn parse_position(
    tokens: &[&ComponentValue],
    width: f64,
    height: f64,
    ctx: &ValueContext,
) -> Option<(f64, f64)> {
    let pos_axis = |tok: &ComponentValue, basis: f64, is_x: bool| -> Option<f64> {
        if let ComponentValue::PreservedToken(Token::Ident(ident)) = tok {
            return match (ident.to_ascii_lowercase().as_str(), is_x) {
                ("center", _) => Some(basis * 0.5),
                ("left", true) | ("top", false) => Some(0.0),
                ("right", true) | ("bottom", false) => Some(basis),
                _ => None,
            };
        }
        resolve_len_pct(tok, basis, ctx)
    };
    match tokens {
        [only] => {
            if let ComponentValue::PreservedToken(Token::Ident(ident)) = only {
                match ident.to_ascii_lowercase().as_str() {
                    "center" => Some((width * 0.5, height * 0.5)),
                    "left" => Some((0.0, height * 0.5)),
                    "right" => Some((width, height * 0.5)),
                    "top" => Some((width * 0.5, 0.0)),
                    "bottom" => Some((width * 0.5, height)),
                    _ => None,
                }
            } else {
                Some((resolve_len_pct(only, width, ctx)?, height * 0.5))
            }
        }
        [first, second] => {
            let is_vert_kw = |t: &ComponentValue| matches!(t, ComponentValue::PreservedToken(Token::Ident(k)) if matches!(k.to_ascii_lowercase().as_str(), "top" | "bottom"));
            let is_horiz_kw = |t: &ComponentValue| matches!(t, ComponentValue::PreservedToken(Token::Ident(k)) if matches!(k.to_ascii_lowercase().as_str(), "left" | "right"));
            if is_vert_kw(first) || is_horiz_kw(second) {
                Some((
                    pos_axis(second, width, true)?,
                    pos_axis(first, height, false)?,
                ))
            } else {
                Some((
                    pos_axis(first, width, true)?,
                    pos_axis(second, height, false)?,
                ))
            }
        }
        _ => None,
    }
}

fn resolve_len_pct(tok: &ComponentValue, basis: f64, ctx: &ValueContext) -> Option<f64> {
    if let ComponentValue::PreservedToken(Token::Number { value, .. }) = tok
        && *value == 0.0
    {
        return Some(0.0);
    }
    let lp = LengthPercentage::parse(std::slice::from_ref(tok)).ok()?;
    let mut local_ctx = *ctx;
    local_ctx.percentage_basis = Some(basis);
    lp.resolve(&local_ctx).filter(|v| v.is_finite())
}

fn parse_linear_stop_position(
    group: &[ComponentValue],
    line_length: f64,
    ctx: &ValueContext,
) -> Option<f64> {
    match group {
        [ComponentValue::PreservedToken(Token::Percentage { value, .. })] => {
            value.is_finite().then_some(value / 100.0)
        }
        [ComponentValue::PreservedToken(Token::Number { value, .. })] if *value == 0.0 => Some(0.0),
        _ => {
            let lp = LengthPercentage::parse(group).ok()?;
            let mut local_ctx = *ctx;
            local_ctx.percentage_basis = Some(line_length);
            let px = lp.resolve(&local_ctx)?;
            px.is_finite().then_some(px / line_length)
        }
    }
}

fn parse_conic_stop_position(group: &[ComponentValue]) -> Option<f64> {
    match group {
        [ComponentValue::PreservedToken(Token::Percentage { value, .. })] => {
            value.is_finite().then_some(value / 100.0)
        }
        [ComponentValue::PreservedToken(Token::Number { value, .. })] if *value == 0.0 => Some(0.0),
        _ => {
            let angle = parse_css_angle(group).ok()?;
            let turns = angle.to_radians() / std::f64::consts::TAU;
            turns.is_finite().then_some(turns)
        }
    }
}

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
