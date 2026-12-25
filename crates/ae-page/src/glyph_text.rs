//! The one glyph provider behind every page renderer: resolves a paint run to a
//! font instance, rasterizes its masks into an atlas, and lowers color glyphs.

use std::collections::HashMap;
use std::sync::Arc;

use ae_paint::{DecorationGeometry, DecorationMetrics, FontFaceId, PaintError, TextProvider};
use ae_raster::{
    AffineTransform, DisplayCommand, FaceId, GlyphAtlas, GlyphKey, GlyphMask, LinearColor,
    OutlineSource, Path, Point, RasterError, Rect, SyntheticStyle,
};
use ae_text::{FontQuery, FontSet, OutlineCommand};

pub use crate::color_glyph::PaletteRules;

/// Identity of one drawn font instance.
///
/// Variable faces receive distinct synthetic [`FaceId`] keys per resolved
/// `(face_index, all_variation_coords, palette, synth_bold, synth_oblique)`
/// tuple so painted outlines and advances match `shape_text` for every axis.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct InstanceKey {
    font_index: usize,
    coords: Vec<(String, u32)>,
    palette: ae_text::FontPaletteSelection,
    synth_bold_bits: u32,
    synth_oblique_bits: u32,
}

struct GlyphInstance {
    font_index: usize,
    coords: Vec<(String, f32)>,
    palette: ae_text::FontPaletteSelection,
    synth: SyntheticStyle,
}

/// Font set, glyph atlas, and font instances behind paint's [`TextProvider`].
///
/// Every page renderer of the process uses this one type, so a glyph looks the
/// same in a frame the sandboxed renderer paints and in one the shell paints.
pub struct GlyphText {
    fonts: Arc<FontSet>,
    /// Document `@font-palette-values` rules (CSS Fonts 4 §9.2).
    palette_rules: PaletteRules,
    atlas: GlyphAtlas,
    instance_keys: HashMap<InstanceKey, u32>,
    instances: Vec<GlyphInstance>,
}

impl std::fmt::Debug for GlyphText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlyphText")
            .field("faces", &self.fonts.len())
            .field("masks", &self.atlas.len())
            .field("instances", &self.instances.len())
            .finish_non_exhaustive()
    }
}

impl GlyphText {
    /// An empty atlas over `fonts` and the document's palette rules.
    #[must_use]
    pub fn new(fonts: Arc<FontSet>, palette_rules: PaletteRules) -> Self {
        Self {
            fonts,
            palette_rules,
            atlas: GlyphAtlas::new(),
            instance_keys: HashMap::new(),
            instances: Vec::new(),
        }
    }

    /// Whether this provider draws exactly what a new one over `fonts` and
    /// `palette_rules` would, so its atlas can be kept for the next frame.
    #[must_use]
    pub fn serves(&self, fonts: &Arc<FontSet>, palette_rules: &PaletteRules) -> bool {
        Arc::ptr_eq(&self.fonts, fonts) && self.palette_rules == *palette_rules
    }

    /// The font set glyph ids and face indexes refer to.
    #[must_use]
    pub fn fonts(&self) -> &Arc<FontSet> {
        &self.fonts
    }

    /// The masks rasterized so far.
    #[must_use]
    pub fn atlas(&self) -> &GlyphAtlas {
        &self.atlas
    }

    fn intern_instance(&mut self, font_index: usize, face_id: &FontFaceId) -> Option<u32> {
        let font = self.fonts.get(font_index)?;
        let synth_text = font.synthetic_style_for_oblique(
            face_id.weight,
            face_id.italic,
            face_id.oblique_deg.map(f64::from),
            f64::from(face_id.glyph_size_px()),
            face_id.synthesis.weight,
            face_id.synthesis.style,
        );
        let synth = SyntheticStyle {
            bold_offset_px: narrow_metric(synth_text.bold_offset_px),
            oblique_tan: narrow_metric(synth_text.oblique_tan),
        };
        let coords = if font.is_variable() {
            let query = FontQuery {
                families: face_id.families.clone(),
                weight: face_id.weight,
                italic: face_id.italic,
                oblique_deg: face_id.oblique_deg.map(f64::from),
                optical_sizing: face_id.optical_sizing,
                stretch: f64::from(face_id.stretch),
                size_px: f64::from(face_id.glyph_size_px()),
                variations: face_id.variations.clone(),
                ..FontQuery::default()
            };
            font.resolve_variations(&query)
        } else {
            Vec::new()
        };
        // Spec: CSS Fonts 4 §9.1–§9.2 — resolve the computed `font-palette`
        // against the matched face and the document's `@font-palette-values`
        // rules once per instance.
        let palette = self.palette_rules.resolve(&face_id.palette, font);
        let key = InstanceKey {
            font_index,
            coords: coords
                .iter()
                .map(|(t, v)| (t.clone(), v.to_bits()))
                .collect(),
            palette,
            synth_bold_bits: synth.bold_offset_px.to_bits(),
            synth_oblique_bits: synth.oblique_tan.to_bits(),
        };
        if let Some(&id) = self.instance_keys.get(&key) {
            return Some(id);
        }
        let id = u32::try_from(self.instances.len()).ok()?;
        self.instances.push(GlyphInstance {
            font_index,
            coords,
            palette: key.palette.clone(),
            synth,
        });
        self.instance_keys.insert(key, id);
        Some(id)
    }
}

impl TextProvider for GlyphText {
    fn face_key(&mut self, face: &FontFaceId) -> Option<u32> {
        let font_index = if let Some(index) = face.face_index
            && index < self.fonts.len()
        {
            index
        } else {
            let query = FontQuery {
                families: face.families.clone(),
                weight: face.weight,
                italic: face.italic,
                oblique_deg: face.oblique_deg.map(f64::from),
                italic_oblique_fallback: face.synthesis.italic_oblique_fallback,
                stretch: f64::from(face.stretch),
                size_px: f64::from(face.size_px),
                variations: face.variations.clone(),
                ..FontQuery::default()
            };
            self.fonts.match_family(&query)?
        };
        self.intern_instance(font_index, face)
    }

    fn glyph_mask(
        &mut self,
        face_key: u32,
        glyph_id: u32,
        device_ppem: f32,
    ) -> Result<Option<Arc<GlyphMask>>, PaintError> {
        let Ok(key) = GlyphKey::new(FaceId(face_key), device_ppem, glyph_id) else {
            return Ok(None);
        };
        let synth = usize::try_from(face_key)
            .ok()
            .and_then(|idx| self.instances.get(idx))
            .map_or(SyntheticStyle::NONE, |inst| inst.synth);
        let Self {
            fonts,
            atlas,
            instances,
            ..
        } = self;
        let source = FaceOutlines { fonts, instances };
        match atlas.mask_styled(&source, key, synth) {
            Ok(mask) => Ok(mask),
            Err(RasterError::Unsupported(reason)) => Err(PaintError::Unsupported(reason)),
            Err(error) => Err(PaintError::Raster(error.to_string())),
        }
    }

    fn glyph_outline(
        &mut self,
        face_key: u32,
        glyph_id: u32,
        size_px: f32,
    ) -> Result<Option<Path>, PaintError> {
        let Ok(key) = GlyphKey::new(FaceId(face_key), size_px, glyph_id) else {
            return Ok(None);
        };
        let Self {
            fonts, instances, ..
        } = self;
        let source = FaceOutlines { fonts, instances };
        source
            .outline(key)
            .map_err(|error| PaintError::Validation(error.to_string()))
    }

    fn decoration_metrics(&mut self, face_key: u32, size_px: f32) -> Option<DecorationMetrics> {
        let idx = usize::try_from(face_key).ok()?;
        let font_index = self.instances.get(idx).map_or(idx, |inst| inst.font_index);
        let face = self.fonts.get(font_index)?;
        // Spec: CSS Fonts 5 §2.2 — `size-adjust` scales every font metric.
        // Lengths relative to the element's `font-size` were resolved earlier.
        let metrics =
            ae_text::DecorationMetrics::for_face(face, f64::from(size_px) * face.size_adjust());
        Some(DecorationMetrics {
            underline: decoration_geometry(metrics.underline),
            overline: decoration_geometry(metrics.overline),
            line_through: decoration_geometry(metrics.line_through),
        })
    }

    fn lower_color_glyph(
        &mut self,
        face_key: u32,
        glyph_id: u32,
        size_px: f32,
        origin: Point,
        transform: AffineTransform,
        foreground: LinearColor,
        clip: Option<Rect>,
        commands: &mut Vec<DisplayCommand>,
    ) -> Result<bool, PaintError> {
        let Ok(idx) = usize::try_from(face_key) else {
            return Ok(false);
        };
        let Some(inst) = self.instances.get(idx) else {
            return Ok(false);
        };
        let Some(face) = self.fonts.get(inst.font_index) else {
            return Ok(false);
        };
        crate::color_glyph::lower_color_glyph(
            face,
            glyph_id,
            size_px,
            &inst.coords,
            &inst.palette,
            origin,
            transform,
            foreground,
            clip,
            commands,
        )
    }
}

/// Narrows one face decoration metric into the paint value space.
fn decoration_geometry(line: ae_text::DecorationLine) -> DecorationGeometry {
    DecorationGeometry {
        offset_px: narrow_metric(line.offset_px),
        thickness_px: narrow_metric(line.thickness_px),
    }
}

/// Narrows a font-unit metric to binary32.
fn narrow_metric(value: f64) -> f32 {
    #[allow(clippy::cast_possible_truncation)] // face metrics are far inside f32 range
    let narrowed = value as f32;
    narrowed
}

/// [`OutlineSource`] over the render's [`FontSet`].
struct FaceOutlines<'a> {
    fonts: &'a FontSet,
    instances: &'a [GlyphInstance],
}

impl OutlineSource for FaceOutlines<'_> {
    fn outline(&self, key: GlyphKey) -> Result<Option<Path>, RasterError> {
        let idx = usize::try_from(key.face.0)
            .map_err(|_| RasterError::Validation("face key does not fit usize".into()))?;
        let (font_index, coords): (usize, &[(String, f32)]) = self
            .instances
            .get(idx)
            .map_or((idx, &[]), |inst| (inst.font_index, inst.coords.as_slice()));
        let Some(face) = self.fonts.get(font_index) else {
            return Ok(None);
        };
        let ppem = f64::from(key.ppem());
        let mut outline = ae_text::GlyphOutline::default();
        // Spec: CSS Fonts Level 4 §5.2 & §8.2 — instantiate variable faces at
        // every resolved axis matching `shape_text`.
        if !face.write_glyph_outline(key.glyph_id, ppem, coords, &mut outline) {
            return Ok(None);
        }
        let mut builder = Path::builder();
        for command in outline.commands() {
            match *command {
                OutlineCommand::MoveTo { x, y } => builder.move_to(px(x)?, px(y)?),
                OutlineCommand::LineTo { x, y } => builder.line_to(px(x)?, px(y)?),
                OutlineCommand::QuadTo { cx, cy, x, y } => {
                    builder.quad_to(px(cx)?, px(cy)?, px(x)?, px(y)?)
                }
                OutlineCommand::CubicTo {
                    c1x,
                    c1y,
                    c2x,
                    c2y,
                    x,
                    y,
                } => builder.cubic_to(px(c1x)?, px(c1y)?, px(c2x)?, px(c2y)?, px(x)?, px(y)?),
                OutlineCommand::Close => {
                    builder.close();
                    Ok(())
                }
            }
            .map_err(|err| RasterError::Validation(err.to_string()))?;
        }
        Ok(Some(builder.finish()))
    }
}

/// Narrows one outline coordinate, rejecting non-finite results.
fn px(value: f64) -> Result<f32, RasterError> {
    #[allow(clippy::cast_possible_truncation)] // checked for finiteness below
    let narrowed = value as f32;
    if narrowed.is_finite() {
        Ok(narrowed)
    } else {
        Err(RasterError::Validation(format!(
            "glyph outline coordinate {value} is not representable"
        )))
    }
}
