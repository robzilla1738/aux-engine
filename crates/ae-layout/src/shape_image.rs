#![forbid(unsafe_code)]

//! Alpha-channel shape extraction for `shape-outside: <image>`.
//!
//! Spec: CSS Shapes Module Level 1 §4 (the float area is the region where the
//! image's alpha channel is greater than `shape-image-threshold`, with the
//! image sized and positioned as a replaced element sized to the element's
//! used content box) and §6.2 (threshold comparison). Bitmap image pixels are
//! mapped into the physical content box and, for a vertical writing mode,
//! transposed into the logical layout axes. Linear and repeating-linear
//! gradients are evaluated directly at each content-box pixel so their
//! gradient geometry uses the physical content box size.

use std::collections::HashMap;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::ComponentValue;
use ae_css::color::parse_color_from_values_with_context;
use ae_css::parser::{split_top_level_commas, trim_whitespace_slice};
use ae_css::tokenizer::Token;
use ae_css::values::{LengthPercentage, ValueContext, parse_angle};
use ae_style::ComputedStyle;

use crate::used::UsedStyle;

/// Decoded straight-alpha mask for one `shape-outside` image.
#[derive(Debug, Clone)]
pub struct ShapeImage {
    /// Source width in pixels.
    pub width: u32,
    /// Source height in pixels.
    pub height: u32,
    /// Straight alpha channel, row-major, `width * height` bytes.
    pub alpha: Arc<[u8]>,
}

impl ShapeImage {
    /// Builds an alpha mask after exact size validation.
    #[must_use]
    pub fn new(width: u32, height: u32, alpha: Vec<u8>) -> Option<Self> {
        let len = usize::try_from(width)
            .ok()?
            .checked_mul(usize::try_from(height).ok()?)?;
        (len == alpha.len() && width > 0 && height > 0).then_some(Self {
            width,
            height,
            alpha: Arc::from(alpha),
        })
    }

    /// Extracts the alpha channel from straight RGBA8 pixels.
    #[must_use]
    pub fn from_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<Self> {
        let count = usize::try_from(width)
            .ok()?
            .checked_mul(usize::try_from(height).ok()?)?;
        if rgba.len() != count.checked_mul(4)? || width == 0 || height == 0 {
            return None;
        }
        let alpha: Vec<u8> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| pixel[3])
            .collect();
        Some(Self {
            width,
            height,
            alpha: Arc::from(alpha),
        })
    }
}

/// Shape images resolved for a page, keyed by the float element's DOM slot.
///
/// Spec: CSS Shapes 1 §4, §6.1. A missing entry (a failed or unsupported fetch)
/// behaves as `shape-outside: none` at the use site.
pub type ShapeImageMap = HashMap<NodeSlot, ShapeImage>;

/// Mapping from physical content-box coordinates into layout coordinates.
///
/// Spec: CSS Writing Modes 4 §6.4. Vertical writing modes lay out in a
/// transposed coordinate system: layout x follows physical y and layout y
/// follows physical x, with optional reflections from block/inline direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ShapeAxes {
    pub(crate) transposed: bool,
    pub(crate) reflect_x: bool,
    pub(crate) reflect_y: bool,
}

impl ShapeAxes {
    pub(crate) const PHYSICAL: Self = Self {
        transposed: false,
        reflect_x: false,
        reflect_y: false,
    };

    pub(crate) const fn transposed(reflect_x: bool, reflect_y: bool) -> Self {
        Self {
            transposed: true,
            reflect_x,
            reflect_y,
        }
    }
}

/// One horizontal run of included mask pixels in layout coordinates.
#[derive(Debug, Clone)]
pub(crate) struct MaskRow {
    pub(crate) y0: f64,
    pub(crate) y1: f64,
    pub(crate) spans: Vec<(f64, f64)>,
}

const MAX_GRID: u32 = 4096;

fn layout_grid_dims(grid_w: u32, grid_h: u32, transposed: bool) -> (u32, u32) {
    if transposed {
        (grid_h, grid_w)
    } else {
        (grid_w, grid_h)
    }
}

fn physical_uv(
    grid_x: u32,
    grid_y: u32,
    layout_width: u32,
    layout_height: u32,
    axes: ShapeAxes,
) -> (f64, f64) {
    let layout_u = (f64::from(grid_x) + 0.5) / f64::from(layout_width);
    let layout_v = (f64::from(grid_y) + 0.5) / f64::from(layout_height);
    if axes.transposed {
        let physical_u = if axes.reflect_x {
            1.0 - layout_v
        } else {
            layout_v
        };
        let physical_v = if axes.reflect_y {
            1.0 - layout_u
        } else {
            layout_u
        };
        (physical_u, physical_v)
    } else {
        (layout_u, layout_v)
    }
}

/// Builds merged horizontal mask runs in layout coordinates from an
/// `inside(layout_gx, layout_gy)` predicate over a layout grid.
fn build_layout_mask(
    layout_width: u32,
    layout_height: u32,
    left: f64,
    top: f64,
    width: f64,
    height: f64,
    inside: impl Fn(u32, u32) -> bool,
) -> Vec<MaskRow> {
    if width <= 0.0 || height <= 0.0 || layout_width == 0 || layout_height == 0 {
        return Vec::new();
    }
    let column_width = width / f64::from(layout_width);
    let row_height = height / f64::from(layout_height);
    let mut rows: Vec<MaskRow> = Vec::new();
    for grid_y in 0..layout_height {
        let mut spans: Vec<(f64, f64)> = Vec::new();
        let mut start: Option<u32> = None;
        for grid_x in 0..layout_width {
            let included = inside(grid_x, grid_y);
            match (included, start) {
                (true, None) => start = Some(grid_x),
                (false, Some(run_start)) => {
                    spans.push((
                        left + f64::from(run_start) * column_width,
                        left + f64::from(grid_x) * column_width,
                    ));
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(run_start) = start {
            spans.push((
                left + f64::from(run_start) * column_width,
                left + f64::from(layout_width) * column_width,
            ));
        }
        if spans.is_empty() {
            continue;
        }
        let row_y0 = top + f64::from(grid_y) * row_height;
        let row_y1 = top + f64::from(grid_y + 1) * row_height;
        if let Some(last) = rows.last_mut()
            && last.spans == spans
            && (last.y1 - row_y0).abs() <= 1e-9
        {
            last.y1 = row_y1;
        } else {
            rows.push(MaskRow {
                y0: row_y0,
                y1: row_y1,
                spans,
            });
        }
    }
    rows
}

/// Extracts a bitmap shape mask into layout-coordinate runs.
///
/// Spec: CSS Shapes 1 §4. The image is stretched to the used content box and
/// every pixel whose alpha exceeds `threshold` contributes its scaled cell.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(crate) fn bitmap_mask(
    image: &ShapeImage,
    content: (f64, f64, f64, f64),
    threshold: f64,
    axes: ShapeAxes,
) -> Vec<MaskRow> {
    let (left, top, width, height) = content;
    if image.width == 0 || image.height == 0 {
        return Vec::new();
    }
    let source_width = usize::try_from(image.width).unwrap_or(0);
    let source_height = usize::try_from(image.height).unwrap_or(0);
    let Some(expected) = source_width.checked_mul(source_height) else {
        return Vec::new();
    };
    if image.alpha.len() < expected {
        return Vec::new();
    }
    let (layout_width, layout_height) =
        layout_grid_dims(image.width, image.height, axes.transposed);
    let grid_width = layout_width.clamp(1, MAX_GRID);
    let grid_height = layout_height.clamp(1, MAX_GRID);
    let source_width_f = f64::from(image.width);
    let source_height_f = f64::from(image.height);
    build_layout_mask(
        grid_width,
        grid_height,
        left,
        top,
        width,
        height,
        |grid_x, grid_y| {
            let (unit_x, unit_y) = physical_uv(grid_x, grid_y, grid_width, grid_height, axes);
            let source_x = ((unit_x * source_width_f)
                .floor()
                .clamp(0.0, (source_width_f - 1.0).max(0.0))) as usize;
            let source_y = ((unit_y * source_height_f)
                .floor()
                .clamp(0.0, (source_height_f - 1.0).max(0.0))) as usize;
            let index = source_y * source_width + source_x;
            f64::from(image.alpha[index]) / 255.0 > threshold
        },
    )
}

/// One parsed color stop with its alpha channel and normalized position.
#[derive(Clone, Copy)]
struct AlphaStop {
    alpha: f64,
    position: Option<f64>,
}

fn value_groups(values: &[ComponentValue]) -> Vec<&[ComponentValue]> {
    values
        .iter()
        .enumerate()
        .filter_map(|(index, value)| {
            (!matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
                .then_some(&values[index..=index])
        })
        .collect()
}

fn color_value_context(style: &ComputedStyle, used: &UsedStyle) -> ValueContext {
    let mut ctx = match (style.viewport_width, style.viewport_height) {
        (Some(w), Some(h)) if w > 0.0 && h > 0.0 => ValueContext::with_viewport(w, h),
        _ => ValueContext::default(),
    };
    ctx.font_size = used.font_size;
    ctx.root_font_size = used.root_font_size;
    ctx.line_height = used.line_height.unwrap_or(used.font_size * 1.2);
    ctx.root_line_height = style
        .root_line_height_px
        .unwrap_or(used.root_font_size * 1.2);
    ctx.root_metrics = style.root_metrics().unwrap_or_default();
    ctx
}

fn parse_alpha_color(
    group: &[ComponentValue],
    style: &ComputedStyle,
    ctx: &ValueContext,
) -> Option<f64> {
    let parsed = parse_color_from_values_with_context(group, ctx).ok()?;
    let rgba = parsed.resolve(style.current_color(), false);
    Some(f64::from(rgba.to_u8_rgba()[3]) / 255.0)
}

fn parse_stop_position(
    group: &[ComponentValue],
    style: &ComputedStyle,
    used: &UsedStyle,
    line_length: f64,
) -> Option<f64> {
    match group {
        [ComponentValue::PreservedToken(Token::Percentage { value, .. })] => {
            value.is_finite().then_some(value / 100.0)
        }
        [ComponentValue::PreservedToken(Token::Number { value, .. })] if *value == 0.0 => Some(0.0),
        _ => {
            let lp = LengthPercentage::parse(group).ok()?;
            let px = crate::used::resolve_length_for(
                style,
                &lp,
                used.font_size,
                used.root_font_size,
                Some(line_length),
            )?;
            px.is_finite().then_some(px / line_length)
        }
    }
}

fn fix_stop_positions(stops: &mut [AlphaStop]) -> Option<()> {
    if stops.is_empty() {
        return None;
    }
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
        let start = stops[prev_idx].position?;
        let end = stops[next_idx].position?;
        let span = next_idx - prev_idx;
        for offset in 1..span {
            let offset_f = f64::from(u32::try_from(offset).ok()?);
            let span_f = f64::from(u32::try_from(span).ok()?);
            let fraction = offset_f / span_f;
            stops[prev_idx + offset].position = Some(start + (end - start) * fraction);
        }
        idx = next_idx + 1;
    }
    Some(())
}

fn gradient_alpha_at(t: f64, stops: &[AlphaStop], repeating: bool) -> f64 {
    if stops.is_empty() {
        return 0.0;
    }
    let first = stops[0].position.unwrap_or(0.0);
    let last = stops[stops.len() - 1].position.unwrap_or(1.0);
    let mut position = t;
    if repeating {
        let period = last - first;
        if period > 1e-9 {
            position = first + (position - first).rem_euclid(period);
        } else {
            position = first;
        }
    }
    if position <= first {
        return stops[0].alpha;
    }
    if position >= last {
        return stops[stops.len() - 1].alpha;
    }
    for pair in stops.windows(2) {
        let p0 = pair[0].position.unwrap_or(first);
        let p1 = pair[1].position.unwrap_or(last);
        if position >= p0 && position <= p1 {
            let span = p1 - p0;
            if span <= 1e-12 {
                return pair[1].alpha;
            }
            let f = (position - p0) / span;
            return pair[0].alpha + (pair[1].alpha - pair[0].alpha) * f;
        }
    }
    stops[stops.len() - 1].alpha
}

struct GradientStops {
    direction: (f64, f64),
    stops: Vec<AlphaStop>,
    repeating: bool,
}

#[allow(clippy::too_many_lines)]
fn parse_linear_gradient_args(
    value: &[ComponentValue],
    style: &ComputedStyle,
    used: &UsedStyle,
    width: f64,
    height: f64,
    repeating: bool,
) -> Option<GradientStops> {
    let segments: Vec<&[ComponentValue]> = split_top_level_commas(value)
        .into_iter()
        .map(trim_whitespace_slice)
        .collect();
    if segments.len() < 2 || segments.iter().any(|segment| segment.is_empty()) {
        return None;
    }
    let ctx = color_value_context(style, used);
    let first_groups = value_groups(segments[0]);
    let first_is_stop = first_groups
        .first()
        .is_some_and(|group| parse_alpha_color(group, style, &ctx).is_some())
        && first_groups.len() <= 3;
    let (direction, stops_start) = if first_is_stop {
        ((0.0_f64, 1.0_f64), 0)
    } else {
        let components: Vec<&ComponentValue> = segments[0]
            .iter()
            .filter(|component| {
                !matches!(component, ComponentValue::PreservedToken(Token::Whitespace))
            })
            .collect();
        let ident_at = |index: usize| -> Option<&str> {
            match components.get(index) {
                Some(ComponentValue::PreservedToken(Token::Ident(ident))) => Some(ident.as_str()),
                _ => None,
            }
        };
        let mut index = 0_usize;
        let mut direction = None;
        if ident_at(0).is_some_and(|ident| ident.eq_ignore_ascii_case("to")) {
            index = 1;
            let mut direction_x = 0.0_f64;
            let mut direction_y = 0.0_f64;
            let mut count = 0;
            while let Some(ident) = ident_at(index) {
                match ident.to_ascii_lowercase().as_str() {
                    "right" => direction_x = 1.0,
                    "left" => direction_x = -1.0,
                    "bottom" => direction_y = 1.0,
                    "top" => direction_y = -1.0,
                    _ => break,
                }
                count += 1;
                index += 1;
            }
            if count == 0 || count > 2 {
                return None;
            }
            if direction_x != 0.0 && direction_y != 0.0 {
                let vector_x = direction_x * width;
                let vector_y = direction_y * height;
                let length = vector_x.hypot(vector_y);
                if !(length > 0.0 && length.is_finite()) {
                    return None;
                }
                direction = Some((vector_x / length, vector_y / length));
            } else {
                direction = Some((direction_x, direction_y));
            }
        } else if let Some(first) = components.first()
            && let Ok(angle) = parse_angle(std::slice::from_ref(*first))
        {
            let radians = angle.to_radians();
            if !radians.is_finite() {
                return None;
            }
            direction = Some((radians.sin(), -radians.cos()));
            index = 1;
        }
        let direction = direction?;
        if ident_at(index).is_some_and(|ident| ident.eq_ignore_ascii_case("in")) {
            index += 2;
        }
        if index != components.len() {
            return None;
        }
        (direction, 1)
    };
    let line_length = (width * direction.0).abs() + (height * direction.1).abs();
    if !(line_length > 0.0 && line_length.is_finite()) {
        return None;
    }
    let mut stops = Vec::new();
    for segment in segments.iter().skip(stops_start) {
        let groups = value_groups(segment);
        if groups.is_empty() {
            return None;
        }
        let Some(alpha) = parse_alpha_color(groups[0], style, &ctx) else {
            // A lone position is a color hint; it does not change the alpha
            // interpolation stops used for threshold extraction.
            if groups.len() == 1
                && parse_stop_position(groups[0], style, used, line_length).is_some()
            {
                continue;
            }
            return None;
        };
        if groups.len() > 3 {
            return None;
        }
        if groups.len() == 1 {
            stops.push(AlphaStop {
                alpha,
                position: None,
            });
        } else {
            for group in &groups[1..] {
                stops.push(AlphaStop {
                    alpha,
                    position: Some(parse_stop_position(group, style, used, line_length)?),
                });
            }
        }
    }
    fix_stop_positions(&mut stops)?;
    Some(GradientStops {
        direction,
        stops,
        repeating,
    })
}

/// Extracts a linear or repeating-linear gradient shape into layout runs.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(crate) fn gradient_mask(
    tokens: &[ComponentValue],
    style: &ComputedStyle,
    used: &UsedStyle,
    content: (f64, f64, f64, f64),
    threshold: f64,
    axes: ShapeAxes,
) -> Option<Vec<MaskRow>> {
    let items: Vec<&ComponentValue> = tokens
        .iter()
        .filter(|component| !matches!(component, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    let [ComponentValue::Function { name, value }] = items.as_slice() else {
        return None;
    };
    let lower = name.to_ascii_lowercase();
    let repeating = match lower.as_str() {
        "linear-gradient" => false,
        "repeating-linear-gradient" => true,
        _ => return None,
    };
    let (left, top, width, height) = content;
    let (physical_width, physical_height) = if axes.transposed {
        (height, width)
    } else {
        (width, height)
    };
    if !(physical_width > 0.0
        && physical_height > 0.0
        && physical_width.is_finite()
        && physical_height.is_finite())
    {
        return None;
    }
    let gradient = parse_linear_gradient_args(
        value,
        style,
        used,
        physical_width,
        physical_height,
        repeating,
    )?;
    let grid_physical_width = physical_width.round().clamp(1.0, f64::from(MAX_GRID)) as u32;
    let grid_physical_height = physical_height.round().clamp(1.0, f64::from(MAX_GRID)) as u32;
    let (layout_width, layout_height) =
        layout_grid_dims(grid_physical_width, grid_physical_height, axes.transposed);
    let center_x = physical_width / 2.0;
    let center_y = physical_height / 2.0;
    let line_length = (physical_width * gradient.direction.0).abs()
        + (physical_height * gradient.direction.1).abs();
    let rows = build_layout_mask(
        layout_width,
        layout_height,
        left,
        top,
        width,
        height,
        |grid_x, grid_y| {
            let (unit_x, unit_y) = physical_uv(grid_x, grid_y, layout_width, layout_height, axes);
            let pixel_x = unit_x * physical_width;
            let pixel_y = unit_y * physical_height;
            let dot = (pixel_x - center_x) * gradient.direction.0
                + (pixel_y - center_y) * gradient.direction.1;
            let t = dot / line_length + 0.5;
            gradient_alpha_at(t, &gradient.stops, gradient.repeating) > threshold
        },
    );
    Some(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_image_validates_dimensions_and_extracts_alpha() {
        assert!(ShapeImage::new(0, 1, Vec::new()).is_none());
        assert!(ShapeImage::new(2, 1, vec![0]).is_none());
        let from_rgba = ShapeImage::from_rgba(2, 1, &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(
            from_rgba.as_ref().map(|image| image.alpha.as_ref()),
            Some(&[4_u8, 8][..])
        );
        assert!(ShapeImage::from_rgba(2, 1, &[1, 2, 3]).is_none());
        assert_eq!(
            ShapeImage::from_rgba(1, 1, &[1, 2, 3, 9]).map(|image| image.alpha[0]),
            Some(9)
        );
    }

    #[test]
    fn bitmap_mask_merges_rows_and_uses_a_strict_threshold() -> Result<(), String> {
        let image = ShapeImage::new(2, 1, vec![255, 0]).ok_or("valid mask")?;
        let rows = bitmap_mask(&image, (0.0, 0.0, 100.0, 100.0), 0.0, ShapeAxes::PHYSICAL);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].y0, 0.0);
        assert_eq!(rows[0].y1, 100.0);
        assert_eq!(rows[0].spans, vec![(0.0, 50.0)]);

        let equal_to_threshold = ShapeImage::new(2, 1, vec![100, 200]).ok_or("valid mask")?;
        let threshold = 100.0 / 255.0;
        let rows = bitmap_mask(
            &equal_to_threshold,
            (10.0, 20.0, 40.0, 30.0),
            threshold,
            ShapeAxes::PHYSICAL,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].y0, 20.0);
        assert_eq!(rows[0].y1, 50.0);
        assert_eq!(rows[0].spans, vec![(30.0, 50.0)]);
        Ok(())
    }

    #[test]
    fn bitmap_mask_transposes_and_reflects_layout_axes() -> Result<(), String> {
        let horizontal = ShapeImage::new(2, 1, vec![255, 0]).ok_or("valid mask")?;
        let rows = bitmap_mask(
            &horizontal,
            (0.0, 0.0, 100.0, 60.0),
            0.0,
            ShapeAxes::transposed(false, false),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].y0, rows[0].y1), (0.0, 30.0));
        assert_eq!(rows[0].spans, vec![(0.0, 100.0)]);

        let reflected = bitmap_mask(
            &horizontal,
            (0.0, 0.0, 100.0, 60.0),
            0.0,
            ShapeAxes::transposed(true, false),
        );
        assert_eq!(reflected.len(), 1);
        assert_eq!((reflected[0].y0, reflected[0].y1), (30.0, 60.0));

        let vertical = ShapeImage::new(1, 2, vec![255, 0]).ok_or("valid mask")?;
        let rows = bitmap_mask(
            &vertical,
            (0.0, 0.0, 80.0, 40.0),
            0.0,
            ShapeAxes::transposed(false, false),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].spans, vec![(0.0, 40.0)]);
        let flipped = bitmap_mask(
            &vertical,
            (0.0, 0.0, 80.0, 40.0),
            0.0,
            ShapeAxes::transposed(false, true),
        );
        assert_eq!(flipped.len(), 1);
        assert_eq!(flipped[0].spans, vec![(40.0, 80.0)]);
        Ok(())
    }

    #[test]
    fn gradient_alpha_interpolates_and_repeats() {
        let stops = [
            AlphaStop {
                alpha: 0.0,
                position: Some(0.25),
            },
            AlphaStop {
                alpha: 1.0,
                position: Some(0.75),
            },
        ];
        assert!((gradient_alpha_at(0.5, &stops, false) - 0.5).abs() < 1e-9);
        assert_eq!(gradient_alpha_at(0.1, &stops, false), 0.0);
        assert_eq!(gradient_alpha_at(0.9, &stops, false), 1.0);
        let repeating = [
            AlphaStop {
                alpha: 0.0,
                position: Some(0.0),
            },
            AlphaStop {
                alpha: 1.0,
                position: Some(0.5),
            },
        ];
        assert!((gradient_alpha_at(1.25, &repeating, true) - 0.5).abs() < 1e-9);
    }
}
