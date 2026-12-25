//! Lowers `COLR` v0/v1, `sbix`/`CBDT`/`EBDT`, and OpenType `SVG ` glyphs into
//! `ae-raster` display commands.
//!
//! Spec: OpenType `COLR`, `CPAL`, `sbix`, `CBDT`/`CBLC`, `SVG `; CSS Fonts 4 §9.

use std::sync::Arc;

use ae_css::Rgba;
use ae_paint::{FontPaletteMode, PaintError};
use ae_raster::{
    AffineTransform, BlendMode, Color, DisplayCommand, FillRule, GradientKind, GradientSpace,
    GradientStop, Image, LayerFilter, LinearColor, Path, Point, Rect,
};
use ae_runtime::dom::svg::{SvgGlyphRegion, svg_glyph_draws};
use ae_text::{
    BitmapGlyphData, ColorCompositeMode, ColorExtend, ColorGlyphCommand, Face,
    FontPaletteSelection, OutlineCommand, ResolvedColorStop, Variation,
};

const MAX_SVG_BYTES: usize = 8 * 1024 * 1024;
const MAX_BITMAP_BYTES: usize = 16 * 1024 * 1024;

/// One parsed `@font-palette-values` rule (CSS Fonts 4 §9.2).
#[derive(Debug, Clone, PartialEq)]
struct PaletteValuesRule {
    /// Case-sensitive `<dashed-ident>` name including the `--`.
    name: String,
    /// Parsed descriptors.
    values: ae_css::font_face::FontPaletteValues,
}

/// Every `@font-palette-values` rule of a document in source order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PaletteRules(Vec<PaletteValuesRule>);

impl PaletteRules {
    /// Collects the rules `sheets` declare.
    #[must_use]
    pub fn collect(sheets: &[Arc<ae_css::stylesheet::Stylesheet>]) -> Self {
        Self(
            sheets
                .iter()
                .flat_map(|sheet| &sheet.font_palette_values)
                .map(|rule| PaletteValuesRule {
                    name: rule.name.clone(),
                    values: ae_css::font_face::parse_font_palette_values(&rule.descriptors),
                })
                .collect(),
        )
    }

    /// The `CPAL` selection `mode` means for `face`.
    pub(crate) fn resolve(&self, mode: &FontPaletteMode, face: &Face) -> FontPaletteSelection {
        resolve_palette_mode(mode, face, &self.0)
    }
}

/// Resolves a computed `font-palette` value to `ae-text`'s `CPAL` selector
/// against the matched `face` and the document's `@font-palette-values`
/// rules.
///
/// Spec: CSS Fonts 4 §9.1–§9.2. A `<dashed-ident>` that names no rule for
/// the face's family, and a `palette-mix()` whose face has no palettes,
/// behave as `normal`.
fn resolve_palette_mode(
    mode: &FontPaletteMode,
    face: &Face,
    rules: &[PaletteValuesRule],
) -> FontPaletteSelection {
    match mode {
        FontPaletteMode::Normal => FontPaletteSelection::Normal,
        FontPaletteMode::Light => FontPaletteSelection::Light,
        FontPaletteMode::Dark => FontPaletteSelection::Dark,
        FontPaletteMode::Named(name) => {
            named_palette_selection(name, face, rules).unwrap_or(FontPaletteSelection::Normal)
        }
        FontPaletteMode::Mix {
            first,
            second,
            second_permille,
        } => {
            let palettes = face.color_palettes();
            if palettes.is_empty() {
                return FontPaletteSelection::Normal;
            }
            let first = ae_text::resolve_palette_colors(
                &palettes,
                &resolve_palette_mode(first, face, rules),
            );
            let second = ae_text::resolve_palette_colors(
                &palettes,
                &resolve_palette_mode(second, face, rules),
            );
            let weight = f64::from(*second_permille).clamp(0.0, 1000.0) / 1000.0;
            let entries = first.len().max(second.len());
            let mut overrides = Vec::with_capacity(entries);
            for index in 0..entries {
                let a = first.get(index).copied().unwrap_or([0, 0, 0, 255]);
                let b = second.get(index).copied().unwrap_or([0, 0, 0, 255]);
                let Ok(entry) = u16::try_from(index) else {
                    break;
                };
                overrides.push((entry, mix_srgba(a, b, weight)));
            }
            FontPaletteSelection::Custom {
                base: ae_text::BasePalette::Index(0),
                overrides,
            }
        }
    }
}

/// `@font-palette-values` lookup: among the rules declared under `name`
/// whose `font-family` descriptor names the face's family (ASCII
/// case-insensitively), the last declared wins (CSS Fonts 4 §9.2).
fn named_palette_selection(
    name: &str,
    face: &Face,
    rules: &[PaletteValuesRule],
) -> Option<FontPaletteSelection> {
    let family = face.family();
    let rule = rules.iter().rev().find(|rule| {
        rule.name == name
            && rule
                .values
                .families
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(family))
    })?;
    let base = match rule.values.base_palette {
        ae_css::font_face::PaletteBase::Light => ae_text::BasePalette::Light,
        ae_css::font_face::PaletteBase::Dark => ae_text::BasePalette::Dark,
        ae_css::font_face::PaletteBase::Index0 => ae_text::BasePalette::Index(0),
        ae_css::font_face::PaletteBase::Index(index) => ae_text::BasePalette::Index(index),
    };
    let overrides = rule
        .values
        .override_colors
        .iter()
        .filter_map(|(entry, color)| {
            // An index past `u16` cannot name a `CPAL` entry; it overrides
            // nothing rather than invalidating its siblings.
            u16::try_from(*entry)
                .ok()
                .map(|idx| (idx, color.to_u8_rgba()))
        })
        .collect();
    Some(FontPaletteSelection::Custom { base, overrides })
}

/// Mixes two sRGBA entries with alpha-premultiplied interpolation
/// (CSS Color 5 §3; `weight` is the second entry's share in `0..=1`).
fn mix_srgba(a: [u8; 4], b: [u8; 4], weight: f64) -> [u8; 4] {
    let alpha_a = f64::from(a[3]) / 255.0;
    let alpha_b = f64::from(b[3]) / 255.0;
    let alpha = alpha_a * (1.0 - weight) + alpha_b * weight;
    let mut out = [0_u8; 4];
    for channel in 0..3 {
        let pre_a = f64::from(a[channel]) * alpha_a;
        let pre_b = f64::from(b[channel]) * alpha_b;
        let pre = pre_a * (1.0 - weight) + pre_b * weight;
        let value = if alpha > 0.0 { pre / alpha } else { 0.0 };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            out[channel] = value.round().clamp(0.0, 255.0) as u8;
        }
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        out[3] = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    out
}

/// Lowers one glyph if the face carries `COLR`, `sbix`/`CBDT`/`EBDT`, or `SVG ` data.
///
/// Returns `Ok(true)` when color commands were appended to `out`, or `Ok(false)`
/// when the caller should fall back to monochrome outline rasterization.
#[allow(clippy::too_many_arguments)]
pub(crate) fn lower_color_glyph(
    face: &Face,
    glyph_id: u32,
    size_px: f32,
    variations: &[Variation],
    palette: &FontPaletteSelection,
    origin: Point,
    transform: AffineTransform,
    foreground: LinearColor,
    clip: Option<Rect>,
    out: &mut Vec<DisplayCommand>,
) -> Result<bool, PaintError> {
    let fg_srgba = linear_to_srgba8(foreground);
    let scale = transform.a.hypot(transform.b).max(1.0e-6);

    // 1. OpenType SVG glyph (uses the engine's existing SVG layout + rasterizer).
    if let Some((rect, image)) =
        svg_glyph(face, glyph_id, size_px * scale, origin, fg_srgba, palette)?
    {
        out.push(DisplayCommand::Image {
            rect,
            image: Arc::new(image),
            opacity: 1.0,
            clip,
        });
        return Ok(true);
    }

    // 2. COLRv1 / COLRv0 vector color glyphs with CPAL palettes & variation deltas.
    let mut colr_cmds = Vec::new();
    if face.paint_color_glyph(
        glyph_id,
        f64::from(size_px),
        variations,
        fg_srgba,
        palette,
        &mut colr_cmds,
    ) && !colr_cmds.is_empty()
    {
        lower_colr_commands(&colr_cmds, origin, transform, clip, out)?;
        return Ok(true);
    }

    // 3. Embedded bitmap strikes (sbix, CBDT/CBLC, EBDT/EBLC).
    if let Some(bitmap) = face.bitmap_glyph(glyph_id, f64::from(size_px))
        && let Some(image) = decode_bitmap_glyph(bitmap.data, fg_srgba)
    {
        let left = origin.x + narrow(bitmap.left_px) * scale;
        let top = origin.y + narrow(bitmap.top_px) * scale;
        let right = left + narrow(bitmap.width_px) * scale;
        let bottom = top + narrow(bitmap.height_px) * scale;
        if right > left
            && bottom > top
            && let Ok(rect) = Rect::new(left, top, right, bottom)
        {
            out.push(DisplayCommand::Image {
                rect,
                image: Arc::new(image),
                opacity: 1.0,
                clip,
            });
            return Ok(true);
        }
    }

    Ok(false)
}

/// The image of `glyph_id` from the face's `SVG ` table and where it goes, for
/// an em of `em_px` device pixels at `origin`.
///
/// The raster covers the font's bounding box and at least the em square above
/// the baseline, on whole pixels of the destination.
fn svg_glyph(
    face: &Face,
    glyph_id: u32,
    em_px: f32,
    origin: Point,
    current_color: [u8; 4],
    palette: &FontPaletteSelection,
) -> Result<Option<(Rect, Image)>, PaintError> {
    let Ok(Some(document)) = face.resolve_svg_glyph_with(glyph_id, |gz| {
        ae_codec::inflate_gzip(gz, MAX_SVG_BYTES).map_err(|_| ae_text::TextError::InvalidFont)
    }) else {
        return Ok(None);
    };
    let em = f64::from(face.units_per_em().max(1));
    let px_per_unit = f64::from(em_px) / em;
    if !(px_per_unit.is_finite() && px_per_unit > 0.0) {
        return Ok(None);
    }
    let (x_min, y_min, x_max, y_max) = face.bounds();
    let left = (x_min.min(0.0) * px_per_unit).floor();
    let top = (-(y_max.max(em)) * px_per_unit).floor();
    let right = (x_max.max(em) * px_per_unit).ceil();
    let bottom = ((-y_min).max(em / 4.0) * px_per_unit).ceil();
    let region = SvgGlyphRegion {
        x: left / px_per_unit,
        y: top / px_per_unit,
        width: (right - left) / px_per_unit,
        height: (bottom - top) / px_per_unit,
        pixels: (raster_edge(right - left), raster_edge(bottom - top)),
    };
    let [red, green, blue, alpha] = current_color;
    let color = Rgba::from_u8(red, green, blue, alpha);
    let palette_colors = ae_text::resolve_palette_colors(&face.color_palettes(), palette);
    let Some(draws) = svg_glyph_draws(
        document.as_bytes(),
        glyph_id,
        face.units_per_em(),
        region,
        color,
        &palette_colors,
    ) else {
        return Ok(None);
    };
    let Some(image) = ae_paint::rasterize_svg_draws(region.pixels.0, region.pixels.1, &draws)
    else {
        return Ok(None);
    };
    let x = origin.x + narrow(left);
    let y = origin.y + narrow(top);
    let rect = Rect::new(x, y, x + narrow(right - left), y + narrow(bottom - top))
        .map_err(|err| PaintError::Validation(err.to_string()))?;
    Ok(Some((rect, image)))
}

/// A raster edge in whole pixels, which the rasterizer bounds further.
fn raster_edge(length: f64) -> u32 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let edge = length.clamp(1.0, 4096.0) as u32;
    edge
}

fn lower_colr_commands(
    commands: &[ColorGlyphCommand],
    origin: Point,
    base_transform: AffineTransform,
    clip: Option<Rect>,
    out: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    // Translate the run's glyph origin into device space without re-applying translation twice.
    let root_tx = AffineTransform {
        a: base_transform.a,
        b: base_transform.b,
        c: base_transform.c,
        d: base_transform.d,
        e: origin.x,
        f: origin.y,
    };
    let mut tx_stack = vec![root_tx];
    let mut clip_stack: Vec<Path> = Vec::new();
    let mut pushed_clip_layers = 0usize;

    for cmd in commands {
        match cmd {
            ColorGlyphCommand::PushTransform(m) => {
                let top = tx_stack.last().copied().unwrap_or(root_tx);
                tx_stack.push(mul_affine(top, affine_from_f64(*m)));
            }
            ColorGlyphCommand::PopTransform => {
                if tx_stack.len() > 1 {
                    let _ = tx_stack.pop();
                }
            }
            ColorGlyphCommand::PushClipOutline(outline) => {
                let tx = tx_stack.last().copied().unwrap_or(root_tx);
                let path = outline_to_path(outline, tx)?;
                push_clip_path(&mut clip_stack, &mut pushed_clip_layers, path, out);
            }
            ColorGlyphCommand::PushClipRect { x0, y0, x1, y1 } => {
                let tx = tx_stack.last().copied().unwrap_or(root_tx);
                let path = rect_to_path(*x0, *y0, *x1, *y1, tx)?;
                push_clip_path(&mut clip_stack, &mut pushed_clip_layers, path, out);
            }
            ColorGlyphCommand::PopClip => {
                if let Some(mask) = clip_stack.pop()
                    && pushed_clip_layers > 0
                {
                    pushed_clip_layers -= 1;
                    out.push(DisplayCommand::EndClipLayer {
                        path: mask,
                        fill_rule: FillRule::NonZero,
                        clip,
                    });
                }
            }
            ColorGlyphCommand::FillSolid(_)
            | ColorGlyphCommand::FillLinearGradient { .. }
            | ColorGlyphCommand::FillRadialGradient { .. }
            | ColorGlyphCommand::FillSweepGradient { .. } => {
                if let Some(path) = clip_stack.last() {
                    let tx = tx_stack.last().copied().unwrap_or(root_tx);
                    push_colr_fill(cmd, path, tx, clip, out);
                }
            }
            ColorGlyphCommand::PushLayer(_) => out.push(DisplayCommand::BeginLayer),
            ColorGlyphCommand::PopLayer(mode) => out.push(end_colr_layer(*mode)),
        }
    }
    Ok(())
}

/// The end of a `PaintComposite` layer, which composites it with `mode`.
fn end_colr_layer(mode: ColorCompositeMode) -> DisplayCommand {
    let blend_mode = match mode {
        ColorCompositeMode::SrcOver | ColorCompositeMode::Other => {
            return DisplayCommand::EndLayer {
                opacity: 1.0,
                filter: LayerFilter::None,
            };
        }
        ColorCompositeMode::Clear => BlendMode::Clear,
        ColorCompositeMode::Src => BlendMode::Copy,
        ColorCompositeMode::Dest => BlendMode::Destination,
        ColorCompositeMode::DestOver => BlendMode::DestinationOver,
        ColorCompositeMode::SrcIn => BlendMode::SourceIn,
        ColorCompositeMode::DestIn => BlendMode::DestinationIn,
        ColorCompositeMode::SrcOut => BlendMode::SourceOut,
        ColorCompositeMode::DestOut => BlendMode::DestinationOut,
        ColorCompositeMode::SrcAtop => BlendMode::SourceAtop,
        ColorCompositeMode::DestAtop => BlendMode::DestinationAtop,
        ColorCompositeMode::Xor => BlendMode::Xor,
        ColorCompositeMode::Plus => BlendMode::Lighter,
        ColorCompositeMode::Screen => BlendMode::Screen,
        ColorCompositeMode::Overlay => BlendMode::Overlay,
        ColorCompositeMode::Darken => BlendMode::Darken,
        ColorCompositeMode::Lighten => BlendMode::Lighten,
        ColorCompositeMode::ColorDodge => BlendMode::ColorDodge,
        ColorCompositeMode::ColorBurn => BlendMode::ColorBurn,
        ColorCompositeMode::HardLight => BlendMode::HardLight,
        ColorCompositeMode::SoftLight => BlendMode::SoftLight,
        ColorCompositeMode::Difference => BlendMode::Difference,
        ColorCompositeMode::Exclusion => BlendMode::Exclusion,
        ColorCompositeMode::Multiply => BlendMode::Multiply,
        ColorCompositeMode::Hue => BlendMode::Hue,
        ColorCompositeMode::Saturation => BlendMode::Saturation,
        ColorCompositeMode::Color => BlendMode::Color,
        ColorCompositeMode::Luminosity => BlendMode::Luminosity,
    };
    DisplayCommand::EndBlendLayer {
        opacity: 1.0,
        filter: LayerFilter::None,
        blend_mode,
    }
}

fn push_colr_fill(
    cmd: &ColorGlyphCommand,
    path: &Path,
    tx: AffineTransform,
    clip: Option<Rect>,
    out: &mut Vec<DisplayCommand>,
) {
    match cmd {
        ColorGlyphCommand::FillSolid(rgba) => {
            out.push(DisplayCommand::FillPath {
                path: path.clone(),
                fill_rule: FillRule::NonZero,
                color: srgba8_to_linear(*rgba),
                clip,
            });
        }
        ColorGlyphCommand::FillLinearGradient {
            p0,
            p1,
            stops,
            extend,
        } => push_colr_linear(path, tx, *p0, *p1, stops, *extend, clip, out),
        ColorGlyphCommand::FillRadialGradient {
            c0,
            r0,
            c1,
            r1,
            stops,
            extend,
        } => push_colr_radial(path, tx, [*c0, *c1], [*r0, *r1], stops, *extend, clip, out),
        ColorGlyphCommand::FillSweepGradient {
            center,
            start_angle_deg,
            stops,
            extend,
            ..
        } => push_colr_sweep(
            path,
            tx,
            *center,
            *start_angle_deg,
            stops,
            *extend,
            clip,
            out,
        ),
        _ => {}
    }
}

fn push_clip_path(
    clip_stack: &mut Vec<Path>,
    pushed_clip_layers: &mut usize,
    path: Path,
    out: &mut Vec<DisplayCommand>,
) {
    if !clip_stack.is_empty() {
        out.push(DisplayCommand::BeginClipLayer);
        *pushed_clip_layers += 1;
    }
    clip_stack.push(path);
}

/// Applies an OpenType COLR `Extend` mode to a gradient's stops.
///
/// Spec: OpenType `COLR` v1 — `Pad` holds the endpoint colors, `Repeat`
/// repeats the stop interval, and `Reflect` alternates it forward and
/// backward. Both repeating modes are expressed as one repeating stop period;
/// `Reflect` doubles the stops with mirrored offsets.
fn extend_stops(
    stops: Vec<ae_raster::GradientStop>,
    extend: ColorExtend,
) -> (Vec<ae_raster::GradientStop>, bool) {
    match extend {
        ColorExtend::Pad => (stops, false),
        ColorExtend::Repeat => (stops, true),
        ColorExtend::Reflect => {
            let Some(last) = stops.last().map(|stop| stop.offset) else {
                return (stops, false);
            };
            let Some(first) = stops.first().map(|stop| stop.offset) else {
                return (stops, false);
            };
            if stops.len() < 2 || last <= first {
                return (stops, false);
            }
            let mut mirrored = stops.clone();
            for stop in stops.iter().rev().skip(1) {
                mirrored.push(ae_raster::GradientStop {
                    offset: 2.0 * last - stop.offset,
                    color: stop.color,
                });
            }
            (mirrored, true)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_colr_linear(
    path: &Path,
    tx: AffineTransform,
    p0: [f64; 2],
    p1: [f64; 2],
    stops: &[ResolvedColorStop],
    extend: ColorExtend,
    clip: Option<Rect>,
    out: &mut Vec<DisplayCommand>,
) {
    let a = tx.transform_point(Point {
        x: narrow(p0[0]),
        y: narrow(p0[1]),
    });
    let b = tx.transform_point(Point {
        x: narrow(p1[0]),
        y: narrow(p1[1]),
    });
    if let Some(raster_stops) = convert_stops(stops) {
        let (raster_stops, repeating) = extend_stops(raster_stops, extend);
        out.push(DisplayCommand::FillGradient {
            path: path.clone(),
            fill_rule: FillRule::NonZero,
            kind: GradientKind::Linear {
                x0: a.x,
                y0: a.y,
                x1: b.x,
                y1: b.y,
            },
            stops: raster_stops,
            repeating,
            space: GradientSpace::Srgb,
            clip,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn push_colr_radial(
    path: &Path,
    tx: AffineTransform,
    centers: [[f64; 2]; 2],
    radii: [f64; 2],
    stops: &[ResolvedColorStop],
    extend: ColorExtend,
    clip: Option<Rect>,
    out: &mut Vec<DisplayCommand>,
) {
    if let Some(raster_stops) = convert_stops(stops) {
        let (raster_stops, repeating) = extend_stops(raster_stops, extend);
        out.push(DisplayCommand::FillGradient {
            path: path.clone(),
            fill_rule: FillRule::NonZero,
            kind: radial_kind(tx, centers, radii),
            stops: raster_stops,
            repeating,
            space: GradientSpace::Srgb,
            clip,
        });
    }
}

/// A gradient between two circles. Concentric circles that start at the center
/// and stay circles on the device are the plain radial gradient.
fn radial_kind(tx: AffineTransform, [c0, c1]: [[f64; 2]; 2], [r0, r1]: [f64; 2]) -> GradientKind {
    let concentric = (c0[0] - c1[0]).abs() < 1.0e-6 && (c0[1] - c1[1]).abs() < 1.0e-6;
    let similarity = (tx.a - tx.d).abs() < 1.0e-6 && (tx.b + tx.c).abs() < 1.0e-6;
    if concentric && similarity && r0.abs() < 1.0e-6 {
        let center = tx.transform_point(Point {
            x: narrow(c1[0]),
            y: narrow(c1[1]),
        });
        let radius = (narrow(r1) * tx.a.hypot(tx.b)).max(0.01);
        return GradientKind::Radial {
            cx: center.x,
            cy: center.y,
            rx: radius,
            ry: radius,
        };
    }
    GradientKind::TwoCircle {
        transform: tx,
        start: [narrow(c0[0]), narrow(c0[1]), narrow(r0)],
        end: [narrow(c1[0]), narrow(c1[1]), narrow(r1)],
    }
}

#[allow(clippy::too_many_arguments)]
fn push_colr_sweep(
    path: &Path,
    tx: AffineTransform,
    center: [f64; 2],
    start_angle_deg: f64,
    stops: &[ResolvedColorStop],
    extend: ColorExtend,
    clip: Option<Rect>,
    out: &mut Vec<DisplayCommand>,
) {
    let c = tx.transform_point(Point {
        x: narrow(center[0]),
        y: narrow(center[1]),
    });
    if let Some(raster_stops) = convert_stops(stops) {
        let (raster_stops, repeating) = extend_stops(raster_stops, extend);
        out.push(DisplayCommand::FillGradient {
            path: path.clone(),
            fill_rule: FillRule::NonZero,
            kind: GradientKind::Conic {
                cx: c.x,
                cy: c.y,
                angle_rad: narrow(start_angle_deg.to_radians()),
            },
            stops: raster_stops,
            repeating,
            space: GradientSpace::Srgb,
            clip,
        });
    }
}

fn decode_bitmap_glyph(data: BitmapGlyphData, fg: [u8; 4]) -> Option<Image> {
    match data {
        BitmapGlyphData::Png(bytes) => {
            let decoded = ae_codec::decode_png(&bytes).ok()?;
            if decoded.rgba().len() > MAX_BITMAP_BYTES {
                return None;
            }
            Image::new(decoded.width(), decoded.height(), decoded.rgba().to_vec()).ok()
        }
        BitmapGlyphData::Bgra {
            width,
            height,
            bytes,
        } => {
            if bytes.len() > MAX_BITMAP_BYTES {
                return None;
            }
            let mut rgba = Vec::with_capacity(bytes.len());
            for px in bytes.as_chunks::<4>().0 {
                let a = px[3];
                if a == 0 {
                    rgba.extend_from_slice(&[0, 0, 0, 0]);
                } else if a == 255 {
                    rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
                } else {
                    let inv = 255.0 / f32::from(a);
                    let r = (f32::from(px[2]) * inv).round().clamp(0.0, 255.0);
                    let g = (f32::from(px[1]) * inv).round().clamp(0.0, 255.0);
                    let b = (f32::from(px[0]) * inv).round().clamp(0.0, 255.0);
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    rgba.extend_from_slice(&[r as u8, g as u8, b as u8, a]);
                }
            }
            Image::new(width, height, rgba).ok()
        }
        BitmapGlyphData::AlphaMask {
            width,
            height,
            coverage,
        } => {
            let expanded = coverage.len().checked_mul(4)?;
            if expanded > MAX_BITMAP_BYTES {
                return None;
            }
            let mut rgba = Vec::with_capacity(expanded);
            for c in coverage {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let a = ((u16::from(c) * u16::from(fg[3]) + 127) / 255) as u8;
                rgba.extend_from_slice(&[fg[0], fg[1], fg[2], a]);
            }
            Image::new(width, height, rgba).ok()
        }
    }
}

fn outline_to_path(
    outline: &ae_text::GlyphOutline,
    tx: AffineTransform,
) -> Result<Path, PaintError> {
    let mut builder = Path::builder();
    for cmd in outline.commands() {
        let res = match *cmd {
            OutlineCommand::MoveTo { x, y } => {
                let p = tx.transform_point(Point {
                    x: narrow(x),
                    y: narrow(y),
                });
                builder.move_to(p.x, p.y)
            }
            OutlineCommand::LineTo { x, y } => {
                let p = tx.transform_point(Point {
                    x: narrow(x),
                    y: narrow(y),
                });
                builder.line_to(p.x, p.y)
            }
            OutlineCommand::QuadTo { cx, cy, x, y } => {
                let c = tx.transform_point(Point {
                    x: narrow(cx),
                    y: narrow(cy),
                });
                let p = tx.transform_point(Point {
                    x: narrow(x),
                    y: narrow(y),
                });
                builder.quad_to(c.x, c.y, p.x, p.y)
            }
            OutlineCommand::CubicTo {
                c1x,
                c1y,
                c2x,
                c2y,
                x,
                y,
            } => {
                let c1 = tx.transform_point(Point {
                    x: narrow(c1x),
                    y: narrow(c1y),
                });
                let c2 = tx.transform_point(Point {
                    x: narrow(c2x),
                    y: narrow(c2y),
                });
                let p = tx.transform_point(Point {
                    x: narrow(x),
                    y: narrow(y),
                });
                builder.cubic_to(c1.x, c1.y, c2.x, c2.y, p.x, p.y)
            }
            OutlineCommand::Close => {
                builder.close();
                Ok(())
            }
        };
        res.map_err(|err| PaintError::Validation(err.to_string()))?;
    }
    Ok(builder.finish())
}

fn rect_to_path(
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    tx: AffineTransform,
) -> Result<Path, PaintError> {
    let mut b = Path::builder();
    for (i, (x, y)) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
        .into_iter()
        .enumerate()
    {
        let p = tx.transform_point(Point {
            x: narrow(x),
            y: narrow(y),
        });
        let res = if i == 0 {
            b.move_to(p.x, p.y)
        } else {
            b.line_to(p.x, p.y)
        };
        res.map_err(|err| PaintError::Validation(err.to_string()))?;
    }
    b.close();
    Ok(b.finish())
}

fn affine_from_f64(m: [f64; 6]) -> AffineTransform {
    AffineTransform {
        a: narrow(m[0]),
        b: narrow(m[1]),
        c: narrow(m[2]),
        d: narrow(m[3]),
        e: narrow(m[4]),
        f: narrow(m[5]),
    }
}

fn mul_affine(parent: AffineTransform, child: AffineTransform) -> AffineTransform {
    AffineTransform {
        a: parent.a * child.a + parent.c * child.b,
        b: parent.b * child.a + parent.d * child.b,
        c: parent.a * child.c + parent.c * child.d,
        d: parent.b * child.c + parent.d * child.d,
        e: parent.a * child.e + parent.c * child.f + parent.e,
        f: parent.b * child.e + parent.d * child.f + parent.f,
    }
}

fn convert_stops(stops: &[ResolvedColorStop]) -> Option<Vec<GradientStop>> {
    if stops.is_empty() {
        return None;
    }
    let mut out: Vec<GradientStop> = stops
        .iter()
        .map(|s| GradientStop {
            offset: s.offset.clamp(0.0, 1.0),
            color: srgba8_to_linear(s.rgba),
        })
        .collect();
    out.sort_by(|a, b| a.offset.total_cmp(&b.offset));
    Some(out)
}

fn srgba8_to_linear(rgba: [u8; 4]) -> LinearColor {
    Color::srgb(
        f32::from(rgba[0]) / 255.0,
        f32::from(rgba[1]) / 255.0,
        f32::from(rgba[2]) / 255.0,
        f32::from(rgba[3]) / 255.0,
    )
    .map_or(LinearColor::BLACK, Color::to_linear_srgb)
}

fn linear_to_srgba8(linear: LinearColor) -> [u8; 4] {
    let encode = |v: f32| -> u8 {
        let c = v.clamp(0.0, 1.0);
        let s = if c <= 0.003_130_8 {
            c * 12.92
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            (s * 255.0).round().clamp(0.0, 255.0) as u8
        }
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let a = (linear.a.clamp(0.0, 1.0) * 255.0).round().clamp(0.0, 255.0) as u8;
    [encode(linear.r), encode(linear.g), encode(linear.b), a]
}

fn narrow(value: f64) -> f32 {
    #[allow(clippy::cast_possible_truncation)]
    let v = value as f32;
    v
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ae_raster::{AffineTransform, CpuRasterizer, DisplayScene, LinearColor, Point};
    use ae_text::{Face, FontPaletteSelection, FontQuery, FontSet, shape_text};

    use super::lower_color_glyph;

    fn corpora_font(rel: &str) -> Option<Vec<u8>> {
        let base = std::env::var_os("AUX_CORPORA_DIR").map_or_else(
            || PathBuf::from("/Volumes/1TB/aux-engine/.corpora"),
            PathBuf::from,
        );
        std::fs::read(base.join("wpt").join(rel)).ok()
    }

    #[test]
    fn colr_font_lowers_and_rasterizes_distinct_palette_pixels()
    -> Result<(), Box<dyn std::error::Error>> {
        let Some(bytes) = corpora_font("css/css-fonts/resources/COLR-palettes-test-font.ttf")
        else {
            return Ok(());
        };
        let face = Face::from_bytes(&bytes, 0)?;
        let set = FontSet::new(vec![face.clone()]);
        let shaped = shape_text(
            "A",
            &FontQuery {
                size_px: 32.0,
                ..FontQuery::default()
            },
            &set,
        )?;
        let Some(gid) = shaped
            .clusters
            .first()
            .and_then(|c| c.glyphs.first())
            .map(|g| g.glyph_id)
        else {
            return Ok(());
        };
        if !face.has_color_glyph(gid) {
            return Ok(());
        }
        let mut cmds_normal = Vec::new();
        let mut cmds_dark = Vec::new();
        assert!(lower_color_glyph(
            &face,
            gid,
            32.0,
            &[],
            &FontPaletteSelection::Normal,
            Point { x: 4.0, y: 36.0 },
            AffineTransform::IDENTITY,
            LinearColor::BLACK,
            None,
            &mut cmds_normal,
        )?);
        assert!(lower_color_glyph(
            &face,
            gid,
            32.0,
            &[],
            &FontPaletteSelection::Dark,
            Point { x: 4.0, y: 36.0 },
            AffineTransform::IDENTITY,
            LinearColor::BLACK,
            None,
            &mut cmds_dark,
        )?);
        let rasterizer = CpuRasterizer::new();
        let img_normal =
            rasterizer.rasterize(&DisplayScene::new(48, 48, LinearColor::WHITE, cmds_normal)?)?;
        let img_dark =
            rasterizer.rasterize(&DisplayScene::new(48, 48, LinearColor::WHITE, cmds_dark)?)?;
        assert_ne!(
            img_normal.pixels, img_dark.pixels,
            "dark palette must change rendered pixels"
        );
        Ok(())
    }
}

#[cfg(test)]
mod svg_tests {
    use super::{
        AffineTransform, DisplayCommand, Face, FontPaletteSelection, Image, LinearColor, Point,
        Rect, lower_color_glyph,
    };

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// The builtin monospace face with one `SVG ` document for glyphs `first..=last`.
    fn svg_face(first: u16, last: u16, document: &str) -> Result<Face, Box<dyn std::error::Error>> {
        let base = ae_text::builtin_mono_font()?;
        let word = |at: usize| -> Result<usize, Box<dyn std::error::Error>> {
            let bytes = base.get(at..at + 4).ok_or("short font")?;
            Ok(usize::try_from(u32::from_be_bytes(bytes.try_into()?))?)
        };
        let count = usize::from(u16::from_be_bytes([base[4], base[5]]));
        let mut tables = Vec::new();
        for record in (0..count).map(|index| 12 + index * 16) {
            let (offset, length) = (word(record + 8)?, word(record + 12)?);
            tables.push((
                base[record..record + 4].to_vec(),
                base[offset..offset + length].to_vec(),
            ));
        }
        // Version, offset of the document list, reserved; then one record.
        let mut svg = [
            &[0, 0, 0, 0, 0, 10, 0, 0, 0, 0, 0, 1][..],
            &first.to_be_bytes(),
        ]
        .concat();
        svg.extend_from_slice(&last.to_be_bytes());
        svg.extend_from_slice(&14_u32.to_be_bytes());
        svg.extend_from_slice(&u32::try_from(document.len())?.to_be_bytes());
        svg.extend_from_slice(document.as_bytes());
        tables.push((b"SVG ".to_vec(), svg));
        tables.sort();
        let mut font = base[..4].to_vec();
        font.extend_from_slice(&u16::try_from(tables.len())?.to_be_bytes());
        font.extend_from_slice(&[0; 6]);
        let mut offset = 12 + tables.len() * 16;
        for (tag, data) in &tables {
            font.extend_from_slice(tag);
            font.extend_from_slice(&[0; 4]);
            font.extend_from_slice(&u32::try_from(offset)?.to_be_bytes());
            font.extend_from_slice(&u32::try_from(data.len())?.to_be_bytes());
            offset += data.len().next_multiple_of(4);
        }
        for (_, data) in &tables {
            font.extend_from_slice(data);
            font.resize(font.len().next_multiple_of(4), 0);
        }
        Ok(Face::from_bytes(&font, 0)?)
    }

    /// The image `glyph` lowers to at 1 px per font unit / 10, with its origin
    /// at (50, 100).
    fn lowered(
        face: &Face,
        glyph: u32,
    ) -> Result<Option<(Rect, Image)>, Box<dyn std::error::Error>> {
        let size = f32::from(face.units_per_em()) / 10.0;
        let mut commands = Vec::new();
        lower_color_glyph(
            face,
            glyph,
            size,
            &[],
            &FontPaletteSelection::Normal,
            Point { x: 50.0, y: 100.0 },
            AffineTransform::IDENTITY,
            LinearColor::BLACK,
            None,
            &mut commands,
        )?;
        Ok(match commands.pop() {
            Some(DisplayCommand::Image { rect, image, .. }) => {
                Some((rect, std::sync::Arc::unwrap_or_clone(image)))
            }
            _ => None,
        })
    }

    /// The pixel of `image` drawn at device point `(x, y)`, transparent outside it.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss
    )]
    fn at(rect: Rect, image: &Image, x: f32, y: f32) -> [u8; 4] {
        let (col, row) = ((x - rect.x0).floor(), (y - rect.y0).floor());
        if col < 0.0 || row < 0.0 || col >= image.width as f32 || row >= image.height as f32 {
            return [0; 4];
        }
        let index = (row as usize * image.width as usize + col as usize) * 4;
        image.pixels[index..index + 4].try_into().unwrap_or([0; 4])
    }

    /// Spec: OpenType `SVG ` — a document draws only the element `glyph<id>`,
    /// in a coordinate system whose origin is the glyph origin and whose
    /// `viewBox` maps to the em square.
    #[test]
    fn svg_glyph_draws_its_own_element_in_the_em_square() -> TestResult {
        let upem = u32::from(svg_face(34, 35, "<svg/>")?.units_per_em());
        let (twice, up, side) = (upem * 2, upem * 3 / 2, upem);
        let document = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 {twice} {twice}'>\
             <defs><linearGradient id='g'><stop stop-color='#f00'/></linearGradient></defs>\
             <g id='glyph34'><rect x='{}' y='-{up}' width='{side}' height='{up}' fill='url(#g)'/></g>\
             <rect id='glyph35' x='0' y='-{twice}' width='{twice}' height='{twice}' fill='#00f'/></svg>",
            upem / 2,
        );
        let face = svg_face(34, 35, &document)?;
        let em = f32::from(face.units_per_em()) / 10.0;
        let (rect, image) = lowered(&face, 34)?.ok_or("no image")?;
        // Half the user units: x from em/4 to 3em/4, three quarters of an em tall.
        assert_eq!(
            at(rect, &image, 50.0 + em * 0.5, 100.0 - em * 0.5),
            [255, 0, 0, 255]
        );
        assert_eq!(at(rect, &image, 50.0 + em * 0.1, 100.0 - em * 0.5), [0; 4]);
        assert_eq!(at(rect, &image, 50.0 + em * 0.9, 100.0 - em * 0.5), [0; 4]);
        assert_eq!(at(rect, &image, 50.0 + em * 0.5, 100.0 - em * 0.9), [0; 4]);
        assert_eq!(at(rect, &image, 50.0 + em * 0.5, 100.0 + em * 0.1), [0; 4]);
        // A glyph the document has no element for keeps its outline.
        assert!(lowered(&face, 36)?.is_none());
        let unnamed = svg_face(
            34,
            34,
            "<svg xmlns='http://www.w3.org/2000/svg'><rect width='9' height='9'/></svg>",
        )?;
        assert!(lowered(&unnamed, 34)?.is_none());
        Ok(())
    }
}

#[cfg(test)]
mod colr_tests {
    use ae_raster::{CpuRasterizer, DisplayScene, FastCpuRasterizer, FastRasterOptions};
    use ae_text::{
        ColorCompositeMode as Mode, ColorExtend, ColorGlyphCommand as Command, ResolvedColorStop,
    };

    use super::{AffineTransform, LinearColor, Point, lower_colr_commands};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const CLEAR: [u8; 4] = [0; 4];

    /// Rasterizes `commands` into a 40 by 40 transparent surface and reads the
    /// pixels at `points`.
    fn paint<const N: usize>(
        commands: &[Command],
        points: [(usize, usize); N],
    ) -> Result<[[u8; 4]; N], Box<dyn std::error::Error>> {
        let mut out = Vec::new();
        lower_colr_commands(
            commands,
            Point { x: 0.0, y: 0.0 },
            AffineTransform::IDENTITY,
            None,
            &mut out,
        )?;
        let scene = DisplayScene::new(40, 40, LinearColor::TRANSPARENT, out)?;
        let image = CpuRasterizer::new().rasterize(&scene)?;
        let tiled = FastCpuRasterizer::with_options(FastRasterOptions {
            tile_size: 16,
            ..FastRasterOptions::default()
        })
        .rasterize(&scene)?;
        let pixel = |image: &ae_raster::scene::Image, (x, y): (usize, usize)| -> [u8; 4] {
            let index = (y * 40 + x) * 4;
            image.pixels[index..index + 4].try_into().unwrap_or(CLEAR)
        };
        for point in points {
            assert_eq!(
                pixel(&tiled, point),
                pixel(&image, point),
                "tiles at {point:?}"
            );
        }
        Ok(points.map(|point| pixel(&image, point)))
    }

    fn square(x0: f64, x1: f64, color: [u8; 4]) -> [Command; 3] {
        [
            Command::PushClipRect {
                x0,
                y0: 0.0,
                x1,
                y1: 40.0,
            },
            Command::FillSolid(color),
            Command::PopClip,
        ]
    }

    /// A backdrop over x 0..24 with a source over x 16..40.
    fn composite(mode: Mode, backdrop: [u8; 4], source: [u8; 4]) -> Vec<Command> {
        let mut commands = vec![Command::PushLayer(Mode::SrcOver)];
        commands.extend(square(0.0, 24.0, backdrop));
        commands.push(Command::PushLayer(mode));
        commands.extend(square(16.0, 40.0, source));
        commands.push(Command::PopLayer(mode));
        commands.push(Command::PopLayer(Mode::SrcOver));
        commands
    }

    /// Spec: OpenType `COLR` `PaintComposite` and Compositing and Blending 1
    /// §9 — every Porter-Duff operator decides the backdrop-only, shared and
    /// source-only areas its own way.
    #[test]
    fn colr_composite_modes_apply_their_porter_duff_operator() -> TestResult {
        let areas = [(4, 4), (20, 4), (32, 4)];
        for (mode, expected) in [
            (Mode::Clear, [CLEAR, CLEAR, CLEAR]),
            (Mode::Src, [CLEAR, BLUE, BLUE]),
            (Mode::Dest, [RED, RED, CLEAR]),
            (Mode::SrcOver, [RED, BLUE, BLUE]),
            (Mode::DestOver, [RED, RED, BLUE]),
            (Mode::SrcIn, [CLEAR, BLUE, CLEAR]),
            (Mode::DestIn, [CLEAR, RED, CLEAR]),
            (Mode::SrcOut, [CLEAR, CLEAR, BLUE]),
            (Mode::DestOut, [RED, CLEAR, CLEAR]),
            (Mode::SrcAtop, [RED, BLUE, CLEAR]),
            (Mode::DestAtop, [CLEAR, RED, BLUE]),
            (Mode::Xor, [RED, CLEAR, BLUE]),
            (Mode::Plus, [RED, [255, 0, 255, 255], BLUE]),
        ] {
            assert_eq!(
                paint(&composite(mode, RED, BLUE), areas)?,
                expected,
                "{mode:?}"
            );
        }
        Ok(())
    }

    /// Spec: Compositing and Blending 1 §10 — the blend modes of `COLR` mix the
    /// shared area and leave the rest as source-over does.
    #[test]
    fn colr_composite_modes_apply_their_blend_function() -> TestResult {
        let (yellow, cyan) = ([255, 255, 0, 255], [0, 255, 255, 255]);
        let areas = [(4, 4), (20, 4), (32, 4)];
        for (mode, shared) in [
            (Mode::Multiply, [0, 255, 0, 255]),
            (Mode::Screen, [255, 255, 255, 255]),
            (Mode::Difference, [255, 0, 255, 255]),
            (Mode::Darken, [0, 255, 0, 255]),
        ] {
            assert_eq!(
                paint(&composite(mode, yellow, cyan), areas)?,
                [yellow, shared, cyan],
                "{mode:?}"
            );
        }
        Ok(())
    }

    /// Spec: OpenType `COLR` `PaintLinearGradient` `Extend::Reflect` — past
    /// the end of the color line the colors mirror back instead of holding the
    /// last stop.
    #[test]
    fn colr_reflect_extend_mirrors_the_color_line() -> TestResult {
        let gradient = Command::FillLinearGradient {
            p0: [20.0, 0.0],
            p1: [40.0, 0.0],
            stops: vec![
                ResolvedColorStop {
                    offset: 0.0,
                    rgba: RED,
                },
                ResolvedColorStop {
                    offset: 1.0,
                    rgba: BLUE,
                },
            ],
            extend: ColorExtend::Reflect,
        };
        let commands = [
            Command::PushClipRect {
                x0: 0.0,
                y0: 0.0,
                x1: 80.0,
                y1: 1.0,
            },
            gradient,
            Command::PopClip,
        ];
        let [before, inner_before, inner_after, after] =
            paint(&commands, [(0, 0), (15, 0), (24, 0), (39, 0)])?;
        assert!(
            before[2] > 200 && before[0] < 55,
            "reflect mirrors the last stop before p0: {before:?}"
        );
        assert_eq!(inner_before, inner_after, "colors mirror around p0");
        assert!(
            inner_before[0] > inner_before[2] && inner_before[2] > 0 && inner_before[0] < 255,
            "mirrored interior is the interpolated color: {inner_before:?}"
        );
        assert!(
            after[2] > 200 && after[0] < 55,
            "reflect mirrors the last stop past p1: {after:?}"
        );
        Ok(())
    }

    /// Spec: OpenType `COLR` `PaintRadialGradient` — the color line runs
    /// between two circles that need not share a center.
    #[test]
    fn colr_radial_gradient_spans_its_two_circles() -> TestResult {
        let gradient = Command::FillRadialGradient {
            c0: [10.0, 20.0],
            r0: 4.0,
            c1: [20.0, 20.0],
            r1: 20.0,
            stops: vec![
                ResolvedColorStop {
                    offset: 0.0,
                    rgba: RED,
                },
                ResolvedColorStop {
                    offset: 1.0,
                    rgba: BLUE,
                },
            ],
            extend: ColorExtend::Pad,
        };
        let commands = [
            Command::PushClipRect {
                x0: 0.0,
                y0: 0.0,
                x1: 40.0,
                y1: 40.0,
            },
            gradient,
            Command::PopClip,
        ];
        // Inside the start circle; then the pixel centers (3.5, 20.5) and
        // (26.5, 20.5), whose circles solve |p - (10 + 10t, 20)| = 4 + 16t at
        // t = 0.419 and t = 0.481.
        let [start, left, right] = paint(&commands, [(10, 20), (3, 20), (26, 20)])?;
        assert_eq!(start, RED);
        for (pixel, red) in [(left, 148_u8), (right, 132)] {
            assert!(
                pixel[0].abs_diff(red) <= 2 && pixel[2].abs_diff(255 - red) <= 2,
                "expected red {red}: {pixel:?}"
            );
        }
        Ok(())
    }
}
