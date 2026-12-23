//! Lowers `COLR` v0/v1, `sbix`/`CBDT`/`EBDT`, and OpenType `SVG ` glyphs into
//! `ae-raster` display commands.
//!
//! Spec: OpenType `COLR`, `CPAL`, `sbix`, `CBDT`/`CBLC`, `SVG `; CSS Fonts 4 §9.

use std::sync::Arc;

use ae_css::Rgba;
use ae_paint::{FontPaletteMode, PaintError};
use ae_raster::{
    AffineTransform, Color, DisplayCommand, FillRule, GradientKind, GradientSpace, GradientStop,
    Image, LayerFilter, LinearColor, Path, Point, Rect,
};
use ae_runtime::dom::svg::{SvgGlyphRegion, svg_glyph_draws};
use ae_text::{
    BitmapGlyphData, ColorExtend, ColorGlyphCommand, Face, FontPaletteSelection, OutlineCommand,
    ResolvedColorStop, Variation,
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
    if let Some((rect, image)) = svg_glyph(face, glyph_id, size_px * scale, origin, fg_srgba)? {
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
    let [r, g, b, a] = current_color;
    let color = Rgba::from_u8(r, g, b, a);
    let Some(draws) = svg_glyph_draws(
        document.as_bytes(),
        glyph_id,
        face.units_per_em(),
        region,
        color,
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
            ColorGlyphCommand::PopLayer(_) => out.push(DisplayCommand::EndLayer {
                opacity: 1.0,
                filter: LayerFilter::None,
            }),
        }
    }
    Ok(())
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
            c1,
            r1,
            stops,
            extend,
            ..
        } => push_colr_radial(path, tx, *c1, *r1, stops, *extend, clip, out),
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
            repeating: extend == ColorExtend::Repeat,
            space: GradientSpace::Srgb,
            clip,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn push_colr_radial(
    path: &Path,
    tx: AffineTransform,
    c1: [f64; 2],
    r1: f64,
    stops: &[ResolvedColorStop],
    extend: ColorExtend,
    clip: Option<Rect>,
    out: &mut Vec<DisplayCommand>,
) {
    let center = tx.transform_point(Point {
        x: narrow(c1[0]),
        y: narrow(c1[1]),
    });
    let r = (narrow(r1) * tx.a.hypot(tx.b)).max(0.01);
    if let Some(raster_stops) = convert_stops(stops) {
        out.push(DisplayCommand::FillGradient {
            path: path.clone(),
            fill_rule: FillRule::NonZero,
            kind: GradientKind::Radial {
                cx: center.x,
                cy: center.y,
                rx: r,
                ry: r,
            },
            stops: raster_stops,
            repeating: extend == ColorExtend::Repeat,
            space: GradientSpace::Srgb,
            clip,
        });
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
        out.push(DisplayCommand::FillGradient {
            path: path.clone(),
            fill_rule: FillRule::NonZero,
            kind: GradientKind::Conic {
                cx: c.x,
                cy: c.y,
                angle_rad: narrow(start_angle_deg.to_radians()),
            },
            stops: raster_stops,
            repeating: extend == ColorExtend::Repeat,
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
        let em = upem as f32 / 10.0;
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
