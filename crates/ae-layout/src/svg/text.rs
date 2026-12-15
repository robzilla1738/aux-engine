//! Spec: SVG 2 §11.5.1. Horizontal text follows a positioned baseline
//! and advances by the shaped glyph widths without a CSS line box.

use ae_css::{LengthPercentage, LengthUnit};
use ae_style::{ComputedStyle, PropertyValue};
use ae_text::{FontSet, shape_text_with_settings};

use crate::LayoutError;
use crate::fragment::{Fragment, FragmentKind, PhysicalRect, translate};
use crate::inline::{paint_cluster, visual_order};
use crate::used::{self, Inherited};

/// A single run positioned relative to the SVG viewport.
#[derive(Debug, Clone)]
pub struct SvgTextRun {
    fragment: Fragment,
    /// Text paint properties, with the SVG fill bound to the glyph color.
    pub style: ComputedStyle,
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
            "font-size".into(),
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
        Ok(Self { fragment, style })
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
