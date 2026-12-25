//! Font parsing, system discovery, Unicode bidi, line breaking, shaping, and text metrics.
//!
//! Spec: CSS Fonts 4 §5 (font matching); CSS Text 3 §4–§5 and CSS Writing Modes 4 §2
//! (direction and `unicode-bidi`); UAX #9, UAX #14, UAX #29. Shaping is `HarfRust`.
//! Metrics and cmap coverage are `Skrifa`. Segmentation and character properties are `ICU4X`.
//! Horizontal line metrics follow CSS Inline Layout 3 §3.2 and §5.3; decoration geometry
//! follows CSS Text Decoration 4 §2.4–§2.8. Vertical metrics and per-character
//! orientation follow CSS Writing Modes 4 §4.2, §5.1, and §5.1.1–§5.1.2
//! (see [`ShapedText::vertical_metrics`]). macOS enumeration is Core Text,
//! isolated in the Tier 1 `coretext` module.

#![cfg_attr(not(target_vendor = "apple"), forbid(unsafe_code))]

mod bidi;
mod builtin;
mod color;
#[cfg(target_vendor = "apple")]
mod coretext;
mod discovery;
mod error;
mod face;
mod glyphs;
mod linebreak;
mod matching;
mod packed;
mod shape;
mod transform;
mod tuning;
mod woff2;

pub use bidi::{BaseDirection, BidiParams, UnicodeBidi, resolved_levels};
pub use builtin::builtin_mono_font;
pub use color::{
    BasePalette, BitmapGlyphData, BitmapGlyphImage, ColorCompositeMode, ColorExtend,
    ColorGlyphCommand, FontDisplay, FontDisplayState, FontPaletteSelection, PaletteInfo,
    ResolvedColorStop, SvgGlyphDocument, SyntheticStyle, resolve_palette_colors,
};
pub use discovery::{
    FONT_BUNDLE_MAGIC, FONT_BUNDLE_VERSION, MAX_FONT_BUNDLE_BYTES, SystemFont, candidate_order,
    char_needs_cjk_fallback, discover_system_fonts, load_cjk_fallback_faces, load_matching_face,
    load_standard_system_faces, needs_cjk_fallback, normalize_fonts, pack_font_bundle,
    unpack_font_bundle,
};
pub use error::TextError;
pub use face::{
    Face, FaceStyleDescriptor, FontQuery, FontSet, GenericFamily, GlyphOutline, OutlineCommand,
    OutlineSink, Variation, builtin_face, decode_woff1_with, parse_font_style,
    parse_variation_settings,
};
pub use glyphs::ClusterGlyphs;
pub use linebreak::{
    AutospaceOptions, BreakPoint, EmphasisSkip, LineBreakRule, WordBreak, WrapOptions,
    auto_hyphenate_points, autospace_between_em, is_soft_hyphen, line_break_opportunities,
    line_breaks, should_skip_emphasis,
};
pub use packed::PackedShape;
pub use shape::{
    Cluster, GlyphOrientation, ScriptTag, ShapeFeatures, ShapedGlyph, ShapedText, TextOrientation,
    VerticalCluster, VerticalMetrics, glyph_orientation, shape_text, shape_text_with,
    shape_text_with_settings,
};
pub use transform::{CaseTransform, transform_case};
pub use tuning::{
    AdjustMetric, AlternateKind, FeatureSettings, FontFeatureValues, FontSizeAdjust, FontTuning,
    FontVariantCaps, FontVariantEmoji, FontVariantPosition, MetricOverrides,
    SYNTHETIC_SMALL_CAP_SCALE, language_system_tag,
};
pub use woff2::decode_woff2_with;

/// Horizontal text metrics for one face at one used font size.
///
/// Spec: CSS Inline Layout 3 §3.2.1 (ascent and descent), §3.2.2 (line gap), and
/// §5.3 (layout bounds). The ascent is above the alphabetic baseline, while the
/// descent is reported as a positive downward distance. The line gap is floored
/// at zero, as §3.2.2 requires. All lengths are CSS pixels.
///
/// This is the font-level box. Per-line placement (half-leading and baselines)
/// is computed by [`baseline_from_top`](Self::baseline_from_top).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextMetrics {
    /// Distance from the alphabetic baseline to the top of the content box.
    pub ascent: f64,
    /// Distance from the alphabetic baseline to the bottom of the content box,
    /// as a positive downward distance.
    pub descent: f64,
    /// Font-recommended spacing between stacked lines, never negative.
    pub line_gap: f64,
    /// Used font size in CSS pixels.
    pub size_px: f64,
}

impl TextMetrics {
    /// Builds metrics from already-scaled CSS-pixel values.
    ///
    /// The line gap is floored at zero (CSS Inline Layout 3 §3.2.2). The descent
    /// is taken as a positive downward distance; callers that have a signed
    /// font-unit descender must negate or mirror it first.
    #[must_use]
    pub fn new(ascent: f64, descent: f64, line_gap: f64, size_px: f64) -> Self {
        Self {
            ascent,
            descent,
            line_gap: line_gap.max(0.0),
            size_px,
        }
    }

    /// Reads the face's horizontal line box and scales it to `size_px`.
    ///
    /// Spec: CSS Inline Layout 3 §3.2.1 uses the font's ascent and descent;
    /// §3.2.2 floors the line gap at zero. `Face` already selects the `hhea`,
    /// typographic (`OS/2`), or clipping line and scales by units per em.
    #[must_use]
    pub fn for_face(face: &Face, size_px: f64) -> Self {
        let (ascent, descent, line_gap) = face.line_metrics_px(size_px, &[]);
        Self::new(ascent, descent, line_gap, size_px)
    }

    /// Height of the content box: ascent plus descent.
    ///
    /// Spec: CSS Inline Layout 3 §5.3 layout bounds for `line-fit-edge: content`.
    #[must_use]
    pub fn content_height(&self) -> f64 {
        self.ascent + self.descent
    }

    /// The used height of `line-height: normal`: content height plus the line gap.
    ///
    /// Spec: CSS Inline Layout 3 §3.2.2 and §5.3.
    #[must_use]
    pub fn normal_line_height(&self) -> f64 {
        self.content_height() + self.line_gap
    }

    /// Half the difference between `line_height` and the content box.
    ///
    /// The result is negative when the line height is smaller than the content,
    /// which is permitted by CSS Inline Layout 3 §5.3. One half of the leading
    /// is added above the ascent and one half below the descent.
    #[must_use]
    pub fn half_leading(&self, line_height: f64) -> f64 {
        (line_height - self.content_height()) / 2.0
    }

    /// Distance from the top of a `line_height` line box to the alphabetic baseline.
    ///
    /// Spec: CSS Inline Layout 3 §5.3; half-leading above the ascent.
    #[must_use]
    pub fn baseline_from_top(&self, line_height: f64) -> f64 {
        self.half_leading(line_height) + self.ascent
    }
}

/// One decoration stroke in the CSS pixel coordinate system.
///
/// `offset_px` is the distance from the alphabetic baseline to the top edge of
/// the stroke; positive values are below the baseline, matching the y-down CSS
/// axis. `thickness_px` is the stroke height and is always positive.
///
/// Spec: CSS Text Decoration 4 §2.5 (position) and §2.8.1 (zero position).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecorationLine {
    /// Offset from the baseline to the top edge of the stroke, positive downward.
    pub offset_px: f64,
    /// Stroke thickness in CSS pixels.
    pub thickness_px: f64,
}

/// Underline, overline, and line-through geometry for one face at one size.
///
/// Spec: CSS Text Decoration 4 §2.4.1 (automatic thickness), §2.5 (positioning),
/// §2.7 (`text-underline-position: auto`), and §2.8.2 (font metrics for automatic
/// positioning). The underline uses the `post` table's suggested position and
/// thickness; the overline is placed on the ascent; the line-through uses the
/// `OS/2` strikeout position and size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecorationMetrics {
    /// The alphabetic underline. `offset_px` is never above the baseline.
    pub underline: DecorationLine,
    /// The overline, placed on the ascent metric.
    pub overline: DecorationLine,
    /// The line-through, from the `OS/2` strikeout metrics when present.
    pub line_through: DecorationLine,
}

impl DecorationMetrics {
    /// Resolves decoration geometry for `face` at `size_px`.
    ///
    /// The font's suggested metrics are preferred, per CSS Text Decoration 4
    /// §2.4.1 and §2.8.2. When a table is missing or reports a non-positive
    /// thickness, the UA fallback is used: an underline offset of 0.1em and a
    /// thickness of 1/14 em, an overline on the ascent with the underline
    /// thickness, and a line-through halfway up the ascent with the underline
    /// thickness.
    #[must_use]
    pub fn for_face(face: &Face, size_px: f64) -> Self {
        let metrics = TextMetrics::for_face(face, size_px);
        let font = face.instantiate(&[]);
        let style = font.style_metrics();
        Self::from_sources(
            face,
            &metrics,
            style
                .underline
                .map(|line| (line.position.to_f64(), line.thickness.to_f64())),
            style
                .strike_through
                .map(|line| (line.position.to_f64(), line.thickness.to_f64())),
        )
    }

    /// Resolves from raw font-unit sources so the fallback rules stay testable.
    ///
    /// Positions are measured from the baseline toward the top of the stroke, in
    /// font units, with the OpenType sign (positive above the baseline).
    fn from_sources(
        face: &Face,
        metrics: &TextMetrics,
        underline: Option<(f64, f64)>,
        strike_through: Option<(f64, f64)>,
    ) -> Self {
        let fallback_thickness = metrics.size_px / 14.0;
        let (underline_offset, underline_thickness) =
            underline.filter(|(_, thickness)| *thickness > 0.0).map_or(
                (metrics.size_px * 0.1, fallback_thickness),
                |(position, thickness)| {
                    (
                        face.scale_px(-position, metrics.size_px).max(0.0),
                        face.scale_px(thickness, metrics.size_px),
                    )
                },
            );
        let underline = DecorationLine {
            offset_px: underline_offset,
            thickness_px: underline_thickness,
        };
        let overline = DecorationLine {
            offset_px: -metrics.ascent,
            thickness_px: underline_thickness,
        };
        let line_through = match strike_through.filter(|(_, thickness)| *thickness > 0.0) {
            Some((position, thickness)) => DecorationLine {
                offset_px: face.scale_px(-position, metrics.size_px),
                thickness_px: face.scale_px(thickness, metrics.size_px),
            },
            None => DecorationLine {
                offset_px: -metrics.ascent / 2.0,
                thickness_px: underline_thickness,
            },
        };
        Self {
            underline,
            overline,
            line_through,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DecorationMetrics, MetricOverrides, TextMetrics, builtin_face};

    const EPSILON: f64 = 1e-9;

    fn near(actual: f64, expected: f64) -> bool {
        (actual - expected).abs() <= EPSILON
    }

    fn expect_near(label: &str, actual: f64, expected: f64) -> Result<(), String> {
        if near(actual, expected) {
            Ok(())
        } else {
            Err(format!("{label}: {actual} != {expected}"))
        }
    }

    fn builtin() -> Result<super::Face, String> {
        builtin_face().map_err(|err| err.to_string())
    }

    #[test]
    fn builtin_line_metrics_at_20px() -> Result<(), String> {
        let face = builtin()?;
        let metrics = TextMetrics::for_face(&face, 20.0);
        expect_near("ascent", metrics.ascent, 16.0)?;
        expect_near("descent", metrics.descent, 4.0)?;
        expect_near("line gap", metrics.line_gap, 0.0)?;
        expect_near("content height", metrics.content_height(), 20.0)?;
        expect_near("normal line height", metrics.normal_line_height(), 20.0)
    }

    #[test]
    fn builtin_line_metrics_scale_with_size() -> Result<(), String> {
        let face = builtin()?;
        let metrics = TextMetrics::for_face(&face, 32.0);
        // 0.8 and 0.2 of the em, each rounded to a whole CSS pixel.
        expect_near("ascent", metrics.ascent, 26.0)?;
        expect_near("descent", metrics.descent, 6.0)?;
        expect_near("content height", metrics.content_height(), 32.0)
    }

    #[test]
    fn ascent_and_descent_round_to_whole_pixels_with_and_without_overrides() -> Result<(), String> {
        let plain = TextMetrics::for_face(&builtin()?, 18.0);
        expect_near("ascent", plain.ascent, 14.0)?;
        expect_near("descent", plain.descent, 4.0)?;
        let overridden = builtin()?.with_metric_overrides(MetricOverrides {
            ascent: Some(0.91),
            descent: Some(0.23),
            line_gap: Some(0.11),
            ..MetricOverrides::default()
        });
        let overridden = TextMetrics::for_face(&overridden, 18.0);
        expect_near("overridden ascent", overridden.ascent, 16.0)?;
        expect_near("overridden descent", overridden.descent, 4.0)?;
        // The line gap is used as the font or the override states it.
        expect_near("overridden line gap", overridden.line_gap, 1.98)
    }

    #[test]
    fn half_leading_centres_the_content_box() -> Result<(), String> {
        let metrics = TextMetrics::new(16.0, 4.0, 0.0, 20.0);
        expect_near("leading at 24px", metrics.half_leading(24.0), 2.0)?;
        expect_near("baseline at 24px", metrics.baseline_from_top(24.0), 18.0)
    }

    #[test]
    fn negative_leading_keeps_the_baseline_inside() -> Result<(), String> {
        let metrics = TextMetrics::new(16.0, 4.0, 0.0, 20.0);
        expect_near("leading at 10px", metrics.half_leading(10.0), -5.0)?;
        expect_near("baseline at 10px", metrics.baseline_from_top(10.0), 11.0)
    }

    #[test]
    fn line_gap_is_floored_at_zero_and_counted_when_normal() -> Result<(), String> {
        let floored = TextMetrics::new(10.0, 2.0, -3.0, 15.0);
        expect_near("floored gap", floored.line_gap, 0.0)?;
        expect_near("floored normal height", floored.normal_line_height(), 12.0)?;
        let with_gap = TextMetrics::new(10.0, 2.0, 3.0, 15.0);
        expect_near("gap", with_gap.line_gap, 3.0)?;
        expect_near("normal height", with_gap.normal_line_height(), 15.0)?;
        expect_near(
            "content height without gap",
            with_gap.content_height(),
            12.0,
        )
    }

    #[test]
    fn builtin_underline_uses_post_metrics() -> Result<(), String> {
        let face = builtin()?;
        let decorations = DecorationMetrics::for_face(&face, 20.0);
        // `post` stores underlinePosition -100 and underlineThickness 50 on a
        // 1000-unit em. The position is above the baseline in font units, so it
        // becomes a 2px downward offset at 20px.
        expect_near("underline offset", decorations.underline.offset_px, 2.0)?;
        expect_near(
            "underline thickness",
            decorations.underline.thickness_px,
            1.0,
        )
    }

    #[test]
    fn builtin_overline_sits_on_the_ascent() -> Result<(), String> {
        let face = builtin()?;
        let decorations = DecorationMetrics::for_face(&face, 20.0);
        expect_near("overline offset", decorations.overline.offset_px, -16.0)?;
        expect_near("overline thickness", decorations.overline.thickness_px, 1.0)
    }

    #[test]
    fn builtin_line_through_falls_back_to_the_ascent_midpoint() -> Result<(), String> {
        let face = builtin()?;
        let decorations = DecorationMetrics::for_face(&face, 20.0);
        // Aux Mono's OS/2 strikeout size is zero, so the fallback position and
        // the underline thickness are used.
        expect_near(
            "line-through offset",
            decorations.line_through.offset_px,
            -8.0,
        )?;
        expect_near(
            "line-through thickness",
            decorations.line_through.thickness_px,
            1.0,
        )
    }

    #[test]
    fn strikeout_metrics_are_used_when_present() -> Result<(), String> {
        let face = builtin()?;
        let metrics = TextMetrics::for_face(&face, 20.0);
        let decorations = DecorationMetrics::from_sources(
            &face,
            &metrics,
            Some((-250.0, 60.0)),
            Some((250.0, 40.0)),
        );
        expect_near("underline offset", decorations.underline.offset_px, 5.0)?;
        expect_near(
            "underline thickness",
            decorations.underline.thickness_px,
            1.2,
        )?;
        expect_near("overline offset", decorations.overline.offset_px, -16.0)?;
        expect_near("overline thickness", decorations.overline.thickness_px, 1.2)?;
        expect_near(
            "line-through offset",
            decorations.line_through.offset_px,
            -5.0,
        )?;
        expect_near(
            "line-through thickness",
            decorations.line_through.thickness_px,
            0.8,
        )
    }

    #[test]
    fn underline_never_rises_above_the_baseline() -> Result<(), String> {
        let face = builtin()?;
        let metrics = TextMetrics::for_face(&face, 20.0);
        // text-underline-position: auto must place the line at or under the
        // alphabetic baseline (CSS Text Decoration 4 §2.7).
        let decorations =
            DecorationMetrics::from_sources(&face, &metrics, Some((80.0, 50.0)), None);
        expect_near("underline offset", decorations.underline.offset_px, 0.0)?;
        expect_near(
            "underline thickness",
            decorations.underline.thickness_px,
            1.0,
        )
    }

    #[test]
    fn missing_underline_uses_the_ua_fallback() -> Result<(), String> {
        let face = builtin()?;
        let metrics = TextMetrics::for_face(&face, 20.0);
        let decorations = DecorationMetrics::from_sources(&face, &metrics, None, None);
        expect_near("underline offset", decorations.underline.offset_px, 2.0)?;
        expect_near(
            "underline thickness",
            decorations.underline.thickness_px,
            20.0 / 14.0,
        )
    }

    #[test]
    fn zero_thickness_underline_uses_the_ua_fallback() -> Result<(), String> {
        let face = builtin()?;
        let metrics = TextMetrics::for_face(&face, 20.0);
        let decorations =
            DecorationMetrics::from_sources(&face, &metrics, Some((-100.0, 0.0)), None);
        expect_near("underline offset", decorations.underline.offset_px, 2.0)?;
        expect_near(
            "underline thickness",
            decorations.underline.thickness_px,
            20.0 / 14.0,
        )
    }
}
