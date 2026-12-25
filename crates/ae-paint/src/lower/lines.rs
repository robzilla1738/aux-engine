//! Lowering decoration lines to one command per run and painting phase.
//!
//! The lines of the boxes above a run are resolved once per list, face, and
//! paint into a [`LineSet`] that every run under those boxes shares, so a
//! scene grows with its runs and its lists, not with depth or dashes. The
//! rasterizer expands the set for the area it draws.
//!
//! Spec: CSS Text Decoration 4 §2 and §5.1; CSS Writing Modes 4 §4.1.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use ae_raster::{
    AffineTransform, DisplayCommand, LinePosition, LineSet, LineSpan, LineStroke, LineStyle,
    LinearColor, Rect,
};

use super::{DirectPaint, PaintError, TextProvider, face_description, tone};
use crate::{
    DecorationMetric, DecorationMetrics, FontFaceId, GlyphRun, LineOrientation, TextDecoration,
    TextDecorationLine, TextDecorationStyle,
};

/// Resolved lines shared between runs, and between lowerings that are handed the
/// same cache. It holds no resolved set alive: a set lasts as long as a command
/// that draws it.
#[derive(Debug, Default)]
pub struct DecorationCache {
    sets: HashMap<SetKey, CachedSet>,
    /// Size at which dead entries are dropped.
    purge_at: usize,
}

/// Everything that decides how one list of lines resolves.
#[derive(Debug, PartialEq, Eq, Hash)]
struct SetKey {
    /// Address of the list, which the entry keeps alive.
    list: usize,
    face_key: u32,
    families: Vec<String>,
    weight: u16,
    italic: bool,
    /// Opacity and color transfers applied to the lines.
    paint: Vec<u32>,
    shadow: Option<[u32; 4]>,
    under: bool,
    orientation: LineOrientation,
}

#[derive(Debug)]
struct CachedSet {
    list: Arc<[TextDecoration]>,
    /// `None` when the list has no line in this phase.
    set: Option<Weak<LineSet>>,
}

/// Which decoration lines of a run one call lowers, and how.
#[derive(Clone, Copy)]
pub(super) struct DecorationPass {
    /// Underlines and overlines, or else line-throughs.
    pub(super) under: bool,
    /// Replaces each line's color, for a text shadow.
    pub(super) color: Option<LinearColor>,
    pub(super) offset: (f32, f32),
}

/// What resolving one run's lines reads.
struct Resolver<'a, 'p> {
    run: &'a GlyphRun,
    face_key: u32,
    pass: DecorationPass,
    paint: DirectPaint<'p>,
    text: &'a mut dyn TextProvider,
}

/// Lowers the run's decoration lines, its ancestors' lines before its own.
///
/// Spec: CSS Text Decoration 4 §5.1: underline and overline paint below the
/// glyphs, line-through above.
#[allow(clippy::too_many_arguments)]
pub(super) fn lower_decorations(
    run: &GlyphRun,
    face_key: u32,
    pass: DecorationPass,
    paint: DirectPaint<'_>,
    transform: AffineTransform,
    clip: Option<Rect>,
    text: &mut dyn TextProvider,
    cache: &mut DecorationCache,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    let mut resolver = Resolver {
        run,
        face_key,
        pass,
        paint,
        text,
    };
    let above = match &run.propagated {
        Some(above) => resolver
            .shared(&above.lines, cache)?
            .map(|set| (set, above.baseline)),
        None => None,
    };
    let own = resolver
        .resolve(&run.decorations)?
        .map(|set| (set, run.baseline));
    for (lines, baseline) in above.into_iter().chain(own) {
        let (dx, dy) = pass.offset;
        let bounds = run.bounds;
        let vertical = run.orientation != LineOrientation::Horizontal;
        // A vertical run's lines go along its column: x and y change places.
        let (x0, x1, origin) = if vertical {
            (bounds.y0 + dy, bounds.y1 + dy, bounds.x0 + dx)
        } else {
            (bounds.x0 + dx, bounds.x1 + dx, baseline + dy)
        };
        commands.push(DisplayCommand::TextLines {
            lines,
            span: LineSpan {
                x0,
                x1,
                origin,
                transform,
                vertical,
                offset: (0.0, 0.0),
            },
            clip,
        });
    }
    Ok(())
}

impl Resolver<'_, '_> {
    /// The set of a list that other runs share.
    fn shared(
        &mut self,
        list: &Arc<[TextDecoration]>,
        cache: &mut DecorationCache,
    ) -> Result<Option<Arc<LineSet>>, PaintError> {
        let key = SetKey {
            list: Arc::as_ptr(list).cast::<TextDecoration>().addr(),
            face_key: self.face_key,
            families: self.run.face.families.clone(),
            weight: self.run.face.weight,
            italic: self.run.face.italic,
            paint: self.paint.key(),
            shadow: self
                .pass
                .color
                .map(|color| [color.r, color.g, color.b, color.a].map(f32::to_bits)),
            under: self.pass.under,
            orientation: self.run.orientation,
        };
        if let Some(cached) = cache.sets.get(&key) {
            match &cached.set {
                None => return Ok(None),
                Some(set) => {
                    if let Some(set) = set.upgrade() {
                        return Ok(Some(set));
                    }
                }
            }
        }
        let set = self.resolve(list)?;
        if cache.sets.len() >= cache.purge_at {
            // Drop lists nothing else holds, and sets no command draws.
            cache.sets.retain(|_, cached| {
                Arc::strong_count(&cached.list) > 1
                    && cached.set.as_ref().is_none_or(|set| set.strong_count() > 0)
            });
            cache.purge_at = cache.sets.len() * 2 + 64;
        }
        cache.sets.insert(
            key,
            CachedSet {
                list: Arc::clone(list),
                set: set.as_ref().map(Arc::downgrade),
            },
        );
        Ok(set)
    }

    /// Resolves the lines of `list` that belong to this phase against their
    /// faces and the run's paint.
    fn resolve(&mut self, list: &[TextDecoration]) -> Result<Option<Arc<LineSet>>, PaintError> {
        let mut strokes = Vec::new();
        // Neighboring lines mostly share one face, so its metrics are looked up once.
        let mut measured: Option<(&FontFaceId, DecorationMetrics)> = None;
        for decoration in list {
            if matches!(decoration.line, TextDecorationLine::LineThrough) == self.pass.under {
                continue;
            }
            // Spec: CSS Text Decoration 4 §2: a propagated line is measured from
            // its decorating box's face, not that of the text it crosses.
            let face = decoration.face.as_deref().unwrap_or(&self.run.face);
            let metrics = match measured {
                Some((known, metrics)) if std::ptr::eq(known, face) => metrics,
                _ => {
                    let metrics = face_metrics(self.run, self.face_key, face, self.text)?;
                    measured = Some((face, metrics));
                    metrics
                }
            };
            let em = face.size_px;
            strokes.push(self.stroke(decoration, &metrics, em)?);
        }
        if strokes.is_empty() {
            return Ok(None);
        }
        let set = LineSet::new(strokes).map_err(|err| PaintError::Validation(err.to_string()))?;
        Ok(Some(Arc::new(set)))
    }

    fn stroke(
        &self,
        decoration: &TextDecoration,
        metrics: &DecorationMetrics,
        em: f32,
    ) -> Result<LineStroke, PaintError> {
        let automatic = metrics.line(decoration.line);
        let offset = match decoration.offset {
            DecorationMetric::Px(value) => value,
            DecorationMetric::Auto => automatic.offset_px,
        };
        let thickness = match decoration.thickness {
            DecorationMetric::Px(value) => value,
            DecorationMetric::Auto => automatic.thickness_px,
        };
        if !offset.is_finite() || !thickness.is_finite() || thickness < 0.0 {
            return Err(PaintError::Validation(format!(
                "decoration {:?} geometry is not representable (offset {offset}, thickness \
                 {thickness})",
                decoration.line
            )));
        }
        // Spec: CSS Writing Modes 4 §4.1: in a vertical line the under side of
        // text is its left and the over side its right; `sideways-lr` turns the
        // text the other way, so they trade places. So does
        // `text-underline-position: right` in vertical typographic mode (CSS
        // Text Decoration 4 §2.7).
        let gap = match decoration.offset {
            DecorationMetric::Px(value) => value,
            DecorationMetric::Auto => 0.0,
        };
        let under_right = match self.run.orientation {
            LineOrientation::Horizontal | LineOrientation::SidewaysUnderLeft => false,
            LineOrientation::SidewaysUnderRight => true,
            LineOrientation::Column => decoration.underline_right,
        };
        let position = match decoration.line {
            _ if self.run.orientation == LineOrientation::Horizontal => LinePosition::At(offset),
            TextDecorationLine::Underline if under_right => LinePosition::At(em + gap),
            TextDecorationLine::Underline => LinePosition::Before(gap),
            TextDecorationLine::Overline if under_right => LinePosition::Before(0.0),
            TextDecorationLine::Overline => LinePosition::At(em),
            TextDecorationLine::LineThrough => LinePosition::At((em - thickness) * 0.5),
        };
        Ok(LineStroke {
            position,
            thickness,
            style: match decoration.style {
                TextDecorationStyle::Solid => LineStyle::Solid,
                TextDecorationStyle::Double => LineStyle::Double,
                TextDecorationStyle::Dotted => LineStyle::Dotted,
                TextDecorationStyle::Dashed => LineStyle::Dashed,
                TextDecorationStyle::Wavy => LineStyle::Wavy,
            },
            color: tone(self.pass.color.unwrap_or(decoration.color), self.paint),
            above: matches!(decoration.line, TextDecorationLine::Overline),
        })
    }
}

fn face_metrics(
    run: &GlyphRun,
    face_key: u32,
    face: &FontFaceId,
    text: &mut dyn TextProvider,
) -> Result<DecorationMetrics, PaintError> {
    // The run's own font is already resolved, to the face that shaped it.
    let same = face.families == run.face.families
        && face.weight == run.face.weight
        && face.italic == run.face.italic;
    let key = if same {
        face_key
    } else {
        text.face_key(face).unwrap_or(face_key)
    };
    text.decoration_metrics(key, face.size_px).ok_or_else(|| {
        PaintError::Unsupported(format!(
            "no decoration metrics for {} at {} px",
            face_description(face),
            face.size_px
        ))
    })
}
