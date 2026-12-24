//! Spec: SVG 2 §11.5.1. Horizontal text follows a positioned baseline
//! and advances by the shaped glyph widths without a CSS line box.

use std::fmt::Write as _;

use ae_css::{LengthPercentage, LengthUnit};
use ae_style::{ComputedStyle, PropertyValue};
use ae_text::{FontSet, OutlineSink, shape_text_with_settings};

use crate::LayoutError;
use crate::fragment::{Fragment, FragmentKind, PhysicalRect, translate};
use crate::inline::{paint_cluster, visual_order};
use crate::svg::ViewportTransform;
use crate::svg_path::SampledSvgPath;
use crate::used::{self, Inherited};

/// A single run positioned relative to the SVG viewport.
#[derive(Debug, Clone)]
pub struct SvgTextRun {
    fragment: Fragment,
    /// Text paint properties, with the SVG fill bound to the glyph color.
    pub style: ComputedStyle,
    /// Optional viewport-relative rotation `([pivot_x, pivot_y], angle_radians)`
    /// for glyphs laid along a `<textPath>` tangent (SVG 2 §11.6.1).
    pub rotation: Option<([f64; 2], f64)>,
}

impl SvgTextRun {
    /// Spec: SVG 2 §11.5.1, CSS Fonts 4 §7.2. Shape the run with the
    /// document's font set and resolved features at the viewport scale.
    ///
    /// # Errors
    /// Returns unsupported text properties and font shaping failures.
    pub fn shape(
        text: &str,
        mut style: ComputedStyle,
        fonts: &FontSet,
        x: f64,
        baseline: f64,
        scale: f64,
    ) -> Result<Self, LayoutError> {
        let mut used = used::resolve(&style, &Inherited::detached())?;
        used.font.size_px *= scale;
        style.properties.insert(
            "font-size",
            PropertyValue::LengthPercentage(LengthPercentage::Length(
                used.font.size_px,
                LengthUnit::Px,
            )),
        );
        let shaped = shape_text_with_settings(text, &used.font, fonts, &used.features)?;
        let levels: Vec<_> = shaped
            .clusters
            .iter()
            .map(|cluster| cluster.level)
            .collect();
        let mut pen = x;
        let mut glyphs = Vec::new();
        let mut ascent = 0.0_f64;
        let mut descent = 0.0_f64;
        for index in visual_order(&levels) {
            let cluster = &shaped.clusters[index];
            ascent = ascent.max(cluster.ascent);
            descent = descent.max(cluster.descent);
            paint_cluster(
                cluster,
                &mut pen,
                baseline,
                used.letter_spacing * scale,
                used.word_spacing * scale,
                &mut glyphs,
            );
        }
        let mut fragment = Fragment::new(
            FragmentKind::Text,
            PhysicalRect::new(x, baseline - ascent, pen - x, ascent + descent),
            None,
        );
        fragment.glyphs = glyphs;
        Ok(Self {
            fragment,
            style,
            rotation: None,
        })
    }

    /// Measures `(advance_user, cluster_count)` of `text` at viewport `scale`
    /// without emitting positioned runs (used by SVG 2 §11.7.1 `textLength`).
    ///
    /// # Errors
    /// Returns unsupported text properties and font shaping failures.
    pub fn measure_clusters(
        text: &str,
        style: &ComputedStyle,
        fonts: &FontSet,
        scale: f64,
    ) -> Result<(f64, usize), LayoutError> {
        let mut used = used::resolve(style, &Inherited::detached())?;
        used.font.size_px *= scale;
        let shaped = shape_text_with_settings(text, &used.font, fonts, &used.features)?;
        let mut pen = 0.0_f64;
        let mut glyphs = Vec::new();
        for cluster in &shaped.clusters {
            paint_cluster(
                cluster,
                &mut pen,
                0.0,
                used.letter_spacing * scale,
                used.word_spacing * scale,
                &mut glyphs,
            );
        }
        let adv_user = if scale.abs() > 1e-9 { pen / scale } else { 0.0 };
        Ok((adv_user, shaped.clusters.len()))
    }

    /// Shapes `text` into per-cluster runs placed and rotated along `path`.
    ///
    /// Spec: SVG 2 §11.6.1 & §11.7.1 — each glyph cluster's midpoint along the
    /// path determines its anchor point and tangent orientation; `perp_dy_user`
    /// offsets perpendicular to the tangent, and `extra_spacing_user` applies
    /// `textLength` spacing adjustments between clusters. Clusters whose
    /// midpoint falls outside `[0, path.total_length()]` are omitted.
    ///
    /// # Errors
    /// Returns unsupported text properties and font shaping failures.
    #[allow(clippy::too_many_arguments)]
    pub fn shape_along_path(
        text: &str,
        mut style: ComputedStyle,
        fonts: &FontSet,
        path: &SampledSvgPath,
        distance: &mut f64,
        perp_dy_user: f64,
        extra_spacing_user: f64,
        map: ViewportTransform,
    ) -> Result<Vec<Self>, LayoutError> {
        let scale = map.scale_x;
        let mut used = used::resolve(&style, &Inherited::detached())?;
        used.font.size_px *= scale;
        style.properties.insert(
            "font-size",
            PropertyValue::LengthPercentage(LengthPercentage::Length(
                used.font.size_px,
                LengthUnit::Px,
            )),
        );
        let shaped = shape_text_with_settings(text, &used.font, fonts, &used.features)?;
        let levels: Vec<_> = shaped
            .clusters
            .iter()
            .map(|cluster| cluster.level)
            .collect();
        let mut runs = Vec::new();
        for index in visual_order(&levels) {
            let cluster = &shaped.clusters[index];
            let mut local_pen = 0.0_f64;
            let mut glyphs = Vec::new();
            paint_cluster(
                cluster,
                &mut local_pen,
                0.0,
                used.letter_spacing * scale,
                used.word_spacing * scale,
                &mut glyphs,
            );
            let adv_px = local_pen;
            let adv_user = if scale.abs() > 1e-9 {
                adv_px / scale
            } else {
                0.0
            };
            let mid_user = *distance + adv_user * 0.5;
            *distance += adv_user + extra_spacing_user;
            let Some(([px, py], angle)) = path.sample(mid_user) else {
                continue;
            };
            if glyphs.is_empty() {
                continue;
            }
            let shifted_x = px - angle.sin() * perp_dy_user;
            let shifted_y = py + angle.cos() * perp_dy_user;
            let vx = shifted_x * map.scale_x + map.translate_x;
            let vy = shifted_y * map.scale_y + map.translate_y;
            let origin_x = vx - adv_px * 0.5;
            let mut fragment = Fragment::new(
                FragmentKind::Text,
                PhysicalRect::new(
                    origin_x,
                    vy - cluster.ascent,
                    adv_px,
                    cluster.ascent + cluster.descent,
                ),
                None,
            );
            for glyph in &mut glyphs {
                glyph.x += origin_x;
                glyph.y += vy;
            }
            fragment.glyphs = glyphs;
            runs.push(Self {
                fragment,
                style: style.clone(),
                rotation: Some(([vx, vy], angle)),
            });
        }
        Ok(runs)
    }

    /// The run's glyph outlines as SVG path data in the run's coordinates, or
    /// `None` when a glyph has no outline to give.
    ///
    /// Spec: SVG 2 §11.1 — text is filled, stroked, and clipped by its glyph
    /// shapes.
    #[must_use]
    pub fn outline_path(&self, fonts: &FontSet) -> Option<String> {
        let used = used::resolve(&self.style, &Inherited::detached()).ok()?;
        let variations = used.font.resolved_variations();
        let mut sink = PathData {
            data: String::new(),
            origin: [0.0; 2],
            rotation: self.rotation,
        };
        for glyph in &self.fragment.glyphs {
            if glyph.glyph_id == u32::MAX {
                continue;
            }
            let face = fonts.get(glyph.face_index?.get())?;
            sink.origin = [glyph.x, glyph.y];
            if !face.write_glyph_outline(glyph.glyph_id, used.font.size_px, &variations, &mut sink)
            {
                return None;
            }
        }
        Some(sink.data)
    }

    /// Horizontal distance to the next SVG character in CSS pixels.
    #[must_use]
    pub fn advance(&self) -> f64 {
        self.fragment.rect.width
    }

    /// Place a copy at the final viewport origin without reshaping it.
    #[must_use]
    pub fn placed(&self, x: f64, y: f64) -> Fragment {
        let mut fragment = self.fragment.clone();
        translate(&mut fragment, x, y);
        fragment
    }
}

/// Writes glyph outlines as path data, placed and rotated like their run.
struct PathData {
    data: String,
    origin: [f64; 2],
    rotation: Option<([f64; 2], f64)>,
}

impl PathData {
    fn command(&mut self, letter: char, points: &[[f64; 2]]) {
        self.data.push(letter);
        for &[x, y] in points {
            let mut point = [self.origin[0] + x, self.origin[1] + y];
            if let Some(([px, py], angle)) = self.rotation {
                let (sin, cos) = angle.sin_cos();
                let (dx, dy) = (point[0] - px, point[1] - py);
                point = [px + cos * dx - sin * dy, py + sin * dx + cos * dy];
            }
            // Writing to a `String` cannot fail.
            let _ = write!(self.data, " {} {}", point[0], point[1]);
        }
    }
}

impl OutlineSink for PathData {
    fn move_to(&mut self, x: f64, y: f64) {
        self.command('M', &[[x, y]]);
    }

    fn line_to(&mut self, x: f64, y: f64) {
        self.command('L', &[[x, y]]);
    }

    fn quad_to(&mut self, cx: f64, cy: f64, x: f64, y: f64) {
        self.command('Q', &[[cx, cy], [x, y]]);
    }

    fn cubic_to(&mut self, c1x: f64, c1y: f64, c2x: f64, c2y: f64, x: f64, y: f64) {
        self.command('C', &[[c1x, c1y], [c2x, c2y], [x, y]]);
    }

    fn close(&mut self) {
        self.data.push('Z');
    }
}
