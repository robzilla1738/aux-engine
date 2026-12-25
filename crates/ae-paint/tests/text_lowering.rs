//! Glyph-run and text-decoration lowering.
//!
//! These are engine tests: they pin how a paint display item becomes raster
//! commands. Glyph masks are synthetic here so each assertion isolates lowering
//! geometry; the real face-to-atlas path is covered end to end by
//! `ae-shell-headless`.

use std::collections::HashMap;
use std::sync::Arc;

use ae_base::SlotAllocator;
use ae_paint::{
    DecorationGeometry, DecorationMetric, DecorationMetrics, DisplayItem, DisplayItemKind,
    DisplayList, FontFaceId, GlyphRun, LineOrientation, PaintError, PaintPropertyTrees,
    PropagatedDecorations, ShapedGlyph, TextDecoration, TextDecorationLine, TextDecorationStyle,
    TextProvider, lower_display_list, lower_display_list_with_text,
    lower_display_list_with_text_scaled,
};
use ae_raster::{
    AffineTransform, Color, CpuRasterizer, DisplayCommand, GlyphMask, LineGeometry, LinePaint,
    LinearColor, Path, Rect,
};

type TestResult = Result<(), String>;

const BASELINE: f32 = 20.0;
const RUN_X0: f32 = 0.0;
const RUN_X1: f32 = 20.0;

fn color(rgba: (u8, u8, u8, u8)) -> Result<LinearColor, String> {
    Color::srgb(
        f32::from(rgba.0) / 255.0,
        f32::from(rgba.1) / 255.0,
        f32::from(rgba.2) / 255.0,
        f32::from(rgba.3) / 255.0,
    )
    .map(Color::to_linear_srgb)
    .map_err(|err| err.to_string())
}

fn black() -> LinearColor {
    LinearColor::BLACK
}

fn bounds() -> Result<Rect, String> {
    Rect::new(RUN_X0, 0.0, RUN_X1, 24.0).map_err(|err| err.to_string())
}

fn face() -> FontFaceId {
    FontFaceId {
        families: vec!["Aux Mono".to_owned()],
        weight: 400,
        italic: false,
        oblique_deg: None,
        stretch: 100.0,
        size_px: 16.0,
        glyph_scale: 1.0,
        face_index: None,
        variations: Vec::new(),
        optical_sizing: true,
        palette: ae_paint::FontPaletteMode::Normal,
        synthesis: ae_paint::FontSynthesisFlags::default(),
    }
}

fn glyph(id: u32, x: f32, y: f32) -> ShapedGlyph {
    ShapedGlyph {
        glyph_id: id,
        cluster: 0,
        x,
        y,
        advance: 16.0,
        missing: false,
    }
}

fn missing_glyph(x: f32, y: f32) -> ShapedGlyph {
    ShapedGlyph {
        glyph_id: u32::MAX,
        cluster: 0,
        x,
        y,
        advance: 16.0,
        missing: true,
    }
}

fn run(glyphs: Vec<ShapedGlyph>, decorations: Vec<TextDecoration>) -> Result<GlyphRun, String> {
    Ok(GlyphRun {
        bounds: bounds()?,
        face: face(),
        color: black(),
        baseline: BASELINE,
        glyphs,
        decorations,
        propagated: None,
        shadows: Vec::new(),
        emphasis: None,
        orientation: LineOrientation::Horizontal,
    })
}

fn decoration(
    line: TextDecorationLine,
    style: TextDecorationStyle,
    thickness: DecorationMetric,
    offset: DecorationMetric,
) -> Result<TextDecoration, String> {
    Ok(TextDecoration {
        line,
        style,
        color: color((0, 128, 0, 255))?,
        thickness,
        offset,
        face: None,
        underline_right: false,
    })
}

fn display_list(run: GlyphRun) -> Result<DisplayList, String> {
    let mut allocator = SlotAllocator::new();
    let slot = allocator.allocate().map_err(|err| err.to_string())?;
    Ok(DisplayList {
        items: vec![DisplayItem {
            node: slot,
            kind: DisplayItemKind::GlyphRun(run),
            transform: ae_paint::TransformNodeId::ROOT,
            clip: None,
            effect: ae_paint::EffectNodeId::ROOT,
            scroll: ae_paint::ScrollNodeId::ROOT,
        }],
    })
}

fn square_mask() -> GlyphMask {
    GlyphMask {
        left: 1,
        top: -8,
        width: 6,
        height: 8,
        coverage: vec![255; 48],
    }
}

/// Synthetic provider: one shared mask per glyph id, with recorded lookups.
struct Provider {
    metrics: DecorationMetrics,
    masks: HashMap<u32, Arc<GlyphMask>>,
    lookups: Vec<(u32, u32)>,
    opaque: bool,
    failure: Option<String>,
}

impl Provider {
    fn new() -> Self {
        Self {
            metrics: DecorationMetrics {
                underline: DecorationGeometry {
                    offset_px: 3.0,
                    thickness_px: 1.0,
                },
                overline: DecorationGeometry {
                    offset_px: -12.0,
                    thickness_px: 1.0,
                },
                line_through: DecorationGeometry {
                    offset_px: -6.0,
                    thickness_px: 1.0,
                },
            },
            masks: HashMap::new(),
            lookups: Vec::new(),
            opaque: true,
            failure: None,
        }
    }
}

impl TextProvider for Provider {
    fn face_key(&mut self, _face: &FontFaceId) -> Option<u32> {
        Some(0)
    }

    fn glyph_mask(
        &mut self,
        _face_key: u32,
        glyph_id: u32,
        device_ppem: f32,
    ) -> Result<Option<Arc<GlyphMask>>, PaintError> {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        self.lookups.push((glyph_id, device_ppem.round() as u32));
        if let Some(reason) = self.failure.as_deref() {
            return Err(PaintError::Unsupported(reason.to_owned()));
        }
        if !self.opaque {
            return Ok(None);
        }
        let mask = self
            .masks
            .entry(glyph_id)
            .or_insert_with(|| Arc::new(square_mask()));
        Ok(Some(Arc::clone(mask)))
    }

    fn glyph_outline(
        &mut self,
        _face_key: u32,
        _glyph_id: u32,
        _size_px: f32,
    ) -> Result<Option<Path>, PaintError> {
        if !self.opaque {
            return Ok(None);
        }
        // The same 6x8 box as `square_mask`, in glyph-local CSS pixels with
        // the baseline at y = 0 (the mask's top is -8).
        let mut builder = Path::builder();
        builder
            .move_to(1.0, -8.0)
            .map_err(|err| PaintError::Validation(err.to_string()))?;
        builder
            .line_to(7.0, -8.0)
            .map_err(|err| PaintError::Validation(err.to_string()))?;
        builder
            .line_to(7.0, 0.0)
            .map_err(|err| PaintError::Validation(err.to_string()))?;
        builder
            .line_to(1.0, 0.0)
            .map_err(|err| PaintError::Validation(err.to_string()))?;
        builder.close();
        Ok(Some(builder.finish()))
    }

    fn decoration_metrics(&mut self, _face_key: u32, _size_px: f32) -> Option<DecorationMetrics> {
        Some(self.metrics)
    }
}

fn lower_with(
    list: &DisplayList,
    provider: &mut Provider,
) -> Result<ae_raster::DisplayScene, String> {
    lower_display_list_with_text(
        64,
        64,
        LinearColor::WHITE,
        list,
        &PaintPropertyTrees::new(),
        provider,
    )
    .map_err(|err| err.to_string())
}

fn glyph_commands(scene: &ae_raster::DisplayScene) -> Vec<&DisplayCommand> {
    scene
        .commands
        .iter()
        .filter(|command| matches!(command, DisplayCommand::GlyphRun { .. }))
        .collect()
}

/// The geometry and paints of every decoration line command in `scene`, as a
/// rasterizer expands them over the whole surface.
fn line_pieces(
    scene: &ae_raster::DisplayScene,
) -> Result<Vec<(LineGeometry, Vec<LinePaint>)>, String> {
    let mut pieces = Vec::new();
    for command in &scene.commands {
        let DisplayCommand::TextLines { lines, span, clip } = command else {
            continue;
        };
        lines.draw(span, *clip, scene.bounds(), |geometry, paints| {
            pieces.push((geometry.clone(), paints.to_vec()));
            Ok::<(), String>(())
        })?;
    }
    Ok(pieces)
}

/// The rectangles the decoration lines of `scene` fill, in paint order.
fn solid_rects(scene: &ae_raster::DisplayScene) -> Result<Vec<Rect>, String> {
    Ok(line_pieces(scene)?
        .into_iter()
        .filter_map(|(geometry, _)| match geometry {
            LineGeometry::Rects(rects) => Some(rects),
            LineGeometry::Paths(_) => None,
        })
        .flatten()
        .collect())
}

#[test]
fn glyph_run_lowers_to_placed_masks() -> TestResult {
    let list = display_list(run(
        vec![glyph(3, 0.0, BASELINE), glyph(4, 16.0, BASELINE)],
        Vec::new(),
    )?)?;
    let scene = lower_with(&list, &mut Provider::new())?;
    let commands = glyph_commands(&scene);
    assert_eq!(commands.len(), 1, "one run lowers to one glyph command");
    let DisplayCommand::GlyphRun { glyphs, color, .. } = commands[0] else {
        return Err("expected a glyph run command".to_owned());
    };
    assert_eq!(glyphs.len(), 2, "every drawable glyph is placed");
    assert_eq!((glyphs[0].x, glyphs[0].y), (0.0, BASELINE));
    assert_eq!((glyphs[1].x, glyphs[1].y), (16.0, BASELINE));
    assert_eq!(*color, black());
    assert!(!glyphs[0].mask.is_empty());
    Ok(())
}

#[test]
fn decorated_run_paints_lines_around_the_glyphs_at_the_exact_offsets() -> TestResult {
    let decorations = vec![
        decoration(
            TextDecorationLine::Underline,
            TextDecorationStyle::Solid,
            DecorationMetric::Px(2.0),
            DecorationMetric::Px(3.0),
        )?,
        decoration(
            TextDecorationLine::Overline,
            TextDecorationStyle::Solid,
            DecorationMetric::Auto,
            DecorationMetric::Auto,
        )?,
        decoration(
            TextDecorationLine::LineThrough,
            TextDecorationStyle::Solid,
            DecorationMetric::Auto,
            DecorationMetric::Auto,
        )?,
    ];
    let list = display_list(run(vec![glyph(3, 0.0, BASELINE)], decorations)?)?;
    let scene = lower_with(&list, &mut Provider::new())?;

    // CSS Text Decoration 4 §5.1: underline and overline below the glyphs,
    // line-through above them.
    let glyph_index = scene
        .commands
        .iter()
        .position(|command| matches!(command, DisplayCommand::GlyphRun { .. }))
        .ok_or("no glyph command")?;
    let rects = solid_rects(&scene)?;
    assert_eq!(rects.len(), 3, "one rect per decoration line");
    assert_eq!(glyph_index, 1, "one command below the glyphs, one above");
    assert_eq!(scene.commands.len(), 3);
    // Underline: computed 3 px offset, computed 2 px thickness, run width.
    assert_eq!(
        rects[0],
        Rect::new(RUN_X0, 23.0, RUN_X1, 25.0).map_err(|e| e.to_string())?
    );
    // Overline: automatic offset from the face is 12 px above the baseline.
    assert_eq!(
        rects[1],
        Rect::new(RUN_X0, 8.0, RUN_X1, 9.0).map_err(|e| e.to_string())?
    );
    // Line-through: automatic offset from the face is 6 px above the baseline.
    assert_eq!(
        rects[2],
        Rect::new(RUN_X0, 14.0, RUN_X1, 15.0).map_err(|e| e.to_string())?
    );
    Ok(())
}

/// A run that takes `depth` lines from its ancestors.
fn run_under(line: TextDecoration, depth: usize) -> Result<GlyphRun, String> {
    let mut run = run(vec![glyph(3, 0.0, BASELINE)], Vec::new())?;
    run.propagated = Some(PropagatedDecorations {
        lines: vec![line; depth].into(),
        baseline: BASELINE,
    });
    Ok(run)
}

/// A scene grows with its runs, not with the number of boxes above them or the
/// dashes their lines break into, and every run under the same boxes shares one
/// set of lines.
#[test]
fn nested_lines_stay_one_shared_command_per_run() -> TestResult {
    const RUNS: usize = 40;
    for style in [
        TextDecorationStyle::Solid,
        TextDecorationStyle::Double,
        TextDecorationStyle::Dotted,
        TextDecorationStyle::Wavy,
    ] {
        let line = decoration(
            TextDecorationLine::Underline,
            style,
            DecorationMetric::Px(2.0),
            DecorationMetric::Px(3.0),
        )?;
        let under = run_under(line, 500)?;
        let item = display_list(under)?;
        let list = DisplayList {
            items: item.items.iter().cloned().cycle().take(RUNS).collect(),
        };
        let scene = lower_with(&list, &mut Provider::new())?;
        let sets: Vec<_> = scene
            .commands
            .iter()
            .filter_map(|command| match command {
                DisplayCommand::TextLines { lines, .. } => Some(lines),
                _ => None,
            })
            .collect();
        assert_eq!(sets.len(), RUNS, "{style:?}: one line command per run");
        assert_eq!(scene.commands.len(), 2 * RUNS, "{style:?}: and its glyphs");
        assert!(
            sets.iter().all(|set| Arc::ptr_eq(set, sets[0])),
            "{style:?}: the runs share one set"
        );
        // No line is dropped: translucent ones composite once for each box.
        let paints = &line_pieces(&scene)?[0].1;
        assert_eq!(
            paints.iter().map(|paint| paint.count).sum::<u32>(),
            if style == TextDecorationStyle::Wavy {
                500
            } else {
                1
            },
            "{style:?}: an opaque line on whole pixels needs drawing once"
        );
    }
    Ok(())
}

/// Spec: CSS Writing Modes 4 §4.1. A vertical run's lines run down its column,
/// the underline on the left of the glyphs and the overline on the right.
#[test]
fn vertical_runs_carry_their_lines_down_the_column() -> TestResult {
    let line = |kind| {
        decoration(
            kind,
            TextDecorationStyle::Solid,
            DecorationMetric::Px(2.0),
            DecorationMetric::Auto,
        )
    };
    let mut upright = run(
        vec![glyph(3, 0.0, BASELINE)],
        vec![
            line(TextDecorationLine::Underline)?,
            line(TextDecorationLine::Overline)?,
        ],
    )?;
    upright.orientation = LineOrientation::Column;
    let column = upright.bounds;
    let em = upright.face.size_px;
    let scene = lower_with(&display_list(upright)?, &mut Provider::new())?;
    let rect = |x0, x1| Rect::new(x0, column.y0, x1, column.y1).map_err(|e| e.to_string());
    assert_eq!(
        solid_rects(&scene)?,
        [
            rect(column.x0 - 2.0, column.x0)?,
            rect(column.x0 + em, column.x0 + em + 2.0)?,
        ]
    );
    Ok(())
}

/// Spec: CSS Writing Modes 4 §4.1 and CSS Text Decoration 4 §2.7. `sideways-lr`
/// turns its text so that the under side is on the right. In vertical
/// typographic mode `text-underline-position: right` puts it there too, and it
/// changes nothing for turned text.
#[test]
fn vertical_underlines_go_right_for_sideways_lr_and_on_request() -> TestResult {
    for (orientation, asks_right, on_right) in [
        (LineOrientation::SidewaysUnderRight, false, true),
        (LineOrientation::Column, true, true),
        (LineOrientation::Column, false, false),
        (LineOrientation::SidewaysUnderLeft, true, false),
    ] {
        check_column_sides(orientation, asks_right, on_right)?;
    }
    Ok(())
}

fn check_column_sides(
    orientation: LineOrientation,
    asks_right: bool,
    on_right: bool,
) -> TestResult {
    let line = |kind| {
        decoration(
            kind,
            TextDecorationStyle::Solid,
            DecorationMetric::Px(2.0),
            DecorationMetric::Auto,
        )
        .map(|line| TextDecoration {
            underline_right: asks_right,
            ..line
        })
    };
    let mut turned = run(
        vec![glyph(3, 0.0, BASELINE)],
        vec![
            line(TextDecorationLine::Underline)?,
            line(TextDecorationLine::Overline)?,
        ],
    )?;
    turned.orientation = orientation;
    let column = turned.bounds;
    let em = turned.face.size_px;
    let scene = lower_with(&display_list(turned)?, &mut Provider::new())?;
    let rect = |x0, x1| Rect::new(x0, column.y0, x1, column.y1).map_err(|e| e.to_string());
    let left = rect(column.x0 - 2.0, column.x0)?;
    let right = rect(column.x0 + em, column.x0 + em + 2.0)?;
    let underline_then_overline = if on_right {
        [right, left]
    } else {
        [left, right]
    };
    assert_eq!(
        solid_rects(&scene)?,
        underline_then_overline,
        "{orientation:?}, asking right: {asks_right}"
    );
    Ok(())
}

#[test]
fn decoration_colors_carry_the_run_alpha() -> TestResult {
    let decorations = vec![decoration(
        TextDecorationLine::Underline,
        TextDecorationStyle::Solid,
        DecorationMetric::Px(1.0),
        DecorationMetric::Px(2.0),
    )?];
    let mut list = display_list(run(vec![glyph(3, 0.0, BASELINE)], decorations)?)?;
    let mut trees = PaintPropertyTrees::new();
    let half = trees
        .effects
        .insert(
            ae_paint::EffectNodeId::ROOT,
            0.5,
            ae_paint::FilterEffect::None,
        )
        .map_err(|err| err.to_string())?;
    for item in &mut list.items {
        item.effect = half;
    }
    let scene = lower_display_list_with_text(
        64,
        64,
        LinearColor::WHITE,
        &list,
        &trees,
        &mut Provider::new(),
    )
    .map_err(|err| err.to_string())?;
    let expected = color((0, 128, 0, 255))?;
    let found = line_pieces(&scene)?
        .first()
        .and_then(|(_, paints)| paints.first())
        .map(|paint| paint.color)
        .ok_or("no decoration line")?;
    assert!(
        (found.a - expected.a * 0.5).abs() <= 1.0e-6,
        "decoration alpha {} must be the run opacity times the color alpha {}",
        found.a,
        expected.a
    );
    assert!((found.r - expected.r).abs() <= 1.0e-6);
    Ok(())
}

#[test]
fn missing_glyphs_draw_nothing() -> TestResult {
    let list = display_list(run(
        vec![missing_glyph(0.0, BASELINE), missing_glyph(16.0, BASELINE)],
        Vec::new(),
    )?)?;
    let mut provider = Provider::new();
    let scene = lower_with(&list, &mut provider)?;
    assert!(
        glyph_commands(&scene).is_empty(),
        "the missing sentinel must not reach the raster layer"
    );
    assert!(provider.lookups.is_empty(), "no mask is requested for it");
    Ok(())
}

#[test]
fn repeated_glyphs_share_one_mask() -> TestResult {
    let list = display_list(run(
        vec![glyph(7, 0.0, BASELINE), glyph(7, 16.0, BASELINE)],
        Vec::new(),
    )?)?;
    let scene = lower_with(&list, &mut Provider::new())?;
    let DisplayCommand::GlyphRun { glyphs, .. } = glyph_commands(&scene)[0] else {
        return Err("expected a glyph run".to_owned());
    };
    assert_eq!(glyphs.len(), 2);
    assert!(
        Arc::ptr_eq(&glyphs[0].mask, &glyphs[1].mask),
        "a repeated glyph reuses one cached mask"
    );
    Ok(())
}

#[test]
fn font_free_lowering_reports_the_typed_gap() -> TestResult {
    let list = display_list(run(vec![glyph(3, 0.0, BASELINE)], Vec::new())?)?;
    let result = lower_display_list(
        64,
        64,
        LinearColor::WHITE,
        &list,
        &PaintPropertyTrees::new(),
    );
    match result {
        Err(PaintError::Unsupported(message)) => {
            assert!(
                message.contains("font set"),
                "expected the missing-font-set gap, got {message}"
            );
            Ok(())
        }
        Err(other) => Err(format!("expected a typed unsupported error, got {other}")),
        Ok(_) => Err("glyph runs must not lower without a text provider".to_owned()),
    }
}

#[test]
fn a_glyph_without_an_outline_draws_nothing() -> TestResult {
    // The provider returns `None` for a mapped glyph with no outline, as the
    // real outline source does for a space or an inkless face entry. Painting
    // blanks it instead of failing the text run.
    let list = display_list(run(vec![glyph(187, 0.0, BASELINE)], Vec::new())?)?;
    let mut provider = Provider::new();
    provider.opaque = false;
    let scene = lower_with(&list, &mut provider)?;
    let glyph_commands = scene
        .commands
        .iter()
        .filter(|command| matches!(command, ae_raster::DisplayCommand::GlyphRun { .. }))
        .count();
    assert_eq!(glyph_commands, 0, "an outline-less glyph emits no ink");
    Ok(())
}

#[test]
fn provider_errors_propagate_instead_of_becoming_missing_glyphs() -> TestResult {
    let list = display_list(run(vec![glyph(3, 0.0, BASELINE)], Vec::new())?)?;
    let mut provider = Provider::new();
    provider.failure =
        Some("variable-font outlines are not keyed by instance coordinates yet".to_owned());
    match lower_with(&list, &mut provider) {
        Err(message) => {
            assert!(
                message.contains("variable-font"),
                "the provider's reason must survive lowering, got {message}"
            );
            Ok(())
        }
        Ok(_) => Err("a provider error must not degrade to a missing glyph".to_owned()),
    }
}

#[test]
fn non_solid_decorations_lower_to_patterns_not_a_solid_rect() -> TestResult {
    let decorations = vec![decoration(
        TextDecorationLine::Underline,
        TextDecorationStyle::Dashed,
        DecorationMetric::Auto,
        DecorationMetric::Auto,
    )?];
    let list = display_list(run(vec![glyph(3, 0.0, BASELINE)], decorations)?)?;
    let scene = lower_with(&list, &mut Provider::new())?;
    let dash_widths: Vec<f32> = solid_rects(&scene)?
        .iter()
        .map(|rect| rect.x1 - rect.x0)
        .collect();
    // A dashed underline is several short strokes, not one bar across the run.
    let strokes = dash_widths.iter().filter(|width| **width <= 3.0).count();
    assert!(
        strokes >= 3,
        "the dashed underline lowers to {strokes} strokes: {dash_widths:?}"
    );
    assert!(
        dash_widths.len() >= 3,
        "dash strokes: {}",
        dash_widths.len()
    );
    Ok(())
}

#[test]
fn lowered_text_ink_reaches_the_raster() -> TestResult {
    let list = display_list(run(vec![glyph(3, 4.0, BASELINE)], Vec::new())?)?;
    let scene = lower_with(&list, &mut Provider::new())?;
    let image = CpuRasterizer::new()
        .rasterize(&scene)
        .map_err(|err| err.to_string())?;
    // Mask: left 1, top -8, 6x8 at pen (4, 20) covers x 5..11, y 12..20.
    let inside = image.pixel(8, 16).ok_or("inside pixel")?;
    let outside = image.pixel(30, 30).ok_or("outside pixel")?;
    assert_eq!(inside, [0, 0, 0, 255], "the mask must paint text ink");
    assert_eq!(outside, [255, 255, 255, 255], "the margin stays white");
    Ok(())
}

#[test]
fn rotated_runs_fill_glyph_outlines_instead_of_masks() -> TestResult {
    let mut list = display_list(run(vec![glyph(3, 0.0, BASELINE)], Vec::new())?)?;
    let mut trees = PaintPropertyTrees::new();
    let rotated = trees
        .transforms
        .insert(
            ae_paint::TransformNodeId::ROOT,
            AffineTransform {
                a: 0.0,
                b: 1.0,
                c: -1.0,
                d: 0.0,
                e: 64.0,
                f: 0.0,
            },
        )
        .map_err(|err| err.to_string())?;
    for item in &mut list.items {
        item.transform = rotated;
    }
    let scene = lower_display_list_with_text(
        96,
        96,
        LinearColor::WHITE,
        &list,
        &trees,
        &mut Provider::new(),
    )
    .map_err(|err| err.to_string())?;
    assert!(
        glyph_commands(&scene).is_empty(),
        "a rotated run cannot use upright masks"
    );
    let fills = scene
        .commands
        .iter()
        .filter(|command| matches!(command, DisplayCommand::FillPath { .. }))
        .count();
    assert_eq!(fills, 1, "one fill carries the run's outlines");
    let image = CpuRasterizer::new()
        .rasterize(&scene)
        .map_err(|err| err.to_string())?;
    // The 6x8 box at (1, 20) rotates about the origin to an 8x6 box at
    // (64-20, 1); both orientations cover 48 pixels.
    let ink = image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| pixel[0] < 200 || pixel[1] < 200 || pixel[2] < 200)
        .count();
    assert!(ink >= 40, "the outline paints the rotated glyph: {ink}");
    Ok(())
}

#[test]
fn rotated_decorations_lower_to_quads_not_device_rects() -> TestResult {
    let decorations = vec![decoration(
        TextDecorationLine::Underline,
        TextDecorationStyle::Solid,
        DecorationMetric::Px(2.0),
        DecorationMetric::Px(3.0),
    )?];
    let mut list = display_list(run(vec![glyph(3, 0.0, BASELINE)], decorations)?)?;
    let mut trees = PaintPropertyTrees::new();
    let rotated = trees
        .transforms
        .insert(
            ae_paint::TransformNodeId::ROOT,
            AffineTransform {
                a: 0.0,
                b: 1.0,
                c: -1.0,
                d: 0.0,
                e: 64.0,
                f: 0.0,
            },
        )
        .map_err(|err| err.to_string())?;
    for item in &mut list.items {
        item.transform = rotated;
    }
    let scene = lower_display_list_with_text(
        64,
        64,
        LinearColor::WHITE,
        &list,
        &trees,
        &mut Provider::new(),
    )
    .map_err(|err| err.to_string())?;
    assert!(
        solid_rects(&scene)?.is_empty(),
        "a rotated underline is not an axis-aligned rect"
    );
    let fills = scene
        .commands
        .iter()
        .filter(|command| matches!(command, DisplayCommand::FillPath { .. }))
        .count();
    assert_eq!(fills, 1, "the glyph outline");
    assert!(
        matches!(&line_pieces(&scene)?[..], [(LineGeometry::Paths(quads), _)] if quads.len() == 1),
        "and one underline quad"
    );
    Ok(())
}

#[test]
fn device_scale_scales_scene_bounds_and_rasterizes_glyphs_at_device_ppem() -> TestResult {
    let list = display_list(run(vec![glyph(1, 10.0, BASELINE)], Vec::new())?)?;
    let mut provider = Provider::new();
    let scene = lower_display_list_with_text_scaled(
        100,
        50,
        2.0,
        LinearColor::WHITE,
        &list,
        &PaintPropertyTrees::new(),
        &mut provider,
    )
    .map_err(|err| err.to_string())?;
    assert_eq!((scene.width, scene.height), (200, 100));
    let Some(DisplayCommand::GlyphRun { glyphs, .. }) = scene.commands.first() else {
        return Err("expected scaled GlyphRun command".into());
    };
    assert_eq!(glyphs.len(), 1);
    assert!((glyphs[0].x - 20.0).abs() < 1e-4);
    assert!((glyphs[0].y - (BASELINE * 2.0)).abs() < 1e-4);
    // `face()` size_px is 16.0; at device_scale 2.0 it requests 32ppem.
    assert!(
        provider
            .lookups
            .iter()
            .any(|&(id, ppem)| id == 1 && ppem == 32),
        "expected glyph 1 at 32ppem, got {:?}",
        provider.lookups
    );
    Ok(())
}

#[test]
fn filtered_image_lowers_through_begin_end_layer() -> TestResult {
    let mut trees = PaintPropertyTrees::new();
    let effect = trees
        .effects
        .insert(
            ae_paint::EffectNodeId::ROOT,
            1.0,
            ae_paint::FilterEffect::Grayscale { amount: 1.0 },
        )
        .map_err(|err| err.to_string())?;
    let img =
        Arc::new(ae_raster::Image::new(1, 1, vec![255, 0, 0, 255]).map_err(|err| err.to_string())?);
    let mut allocator = SlotAllocator::new();
    let slot = allocator.allocate().map_err(|err| err.to_string())?;
    let mut list = DisplayList::default();
    list.items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::Image(ae_paint::ImageTile {
            rect: Rect::new(0.0, 0.0, 4.0, 4.0).map_err(|err| err.to_string())?,
            image: img,
        }),
        transform: ae_paint::TransformNodeId::ROOT,
        clip: None,
        effect,
        scroll: ae_paint::ScrollNodeId::ROOT,
    });
    let scene = lower_display_list(8, 8, LinearColor::WHITE, &list, &trees)
        .map_err(|err| err.to_string())?;
    assert!(matches!(
        scene.commands.as_slice(),
        [
            DisplayCommand::BeginLayer,
            DisplayCommand::Image { .. },
            DisplayCommand::EndLayer { .. }
        ]
    ));
    let out = CpuRasterizer::new()
        .rasterize(&scene)
        .map_err(|err| err.to_string())?;
    let px = out.pixel(1, 1).ok_or("missing pixel")?;
    assert!(
        px[0] == px[1] && px[1] == px[2],
        "expected grayscale: {px:?}"
    );
    Ok(())
}

#[test]
fn clipped_text_background_masks_solid_fill_to_glyph_alpha() -> TestResult {
    let mut provider = Provider::new();
    provider.masks.insert(1, Arc::new(square_mask()));
    let mask_run = run(vec![glyph(1, 0.0, BASELINE)], Vec::new())?;
    let mut allocator = SlotAllocator::new();
    let slot = allocator.allocate().map_err(|err| err.to_string())?;
    let list = DisplayList {
        items: vec![DisplayItem {
            node: slot,
            kind: DisplayItemKind::ClippedTextBackground {
                layers: vec![DisplayItemKind::SolidRect {
                    rect: Rect::new(0.0, 0.0, 32.0, 32.0).map_err(|e| e.to_string())?,
                    color: LinearColor::new(1.0, 0.0, 0.0, 1.0).map_err(|e| e.to_string())?,
                }],
                mask: mask_run,
            },
            transform: ae_paint::TransformNodeId::ROOT,
            clip: None,
            effect: ae_paint::EffectNodeId::ROOT,
            scroll: ae_paint::ScrollNodeId::ROOT,
        }],
    };
    let scene = lower_with(&list, &mut provider)?;
    assert!(matches!(
        scene.commands.as_slice(),
        [
            DisplayCommand::BeginLayer,
            DisplayCommand::SolidRect { .. },
            DisplayCommand::BeginAlphaMask,
            DisplayCommand::GlyphRun { .. },
            DisplayCommand::EndAlphaMask,
            DisplayCommand::EndLayer { .. }
        ]
    ));
    let img = CpuRasterizer::new()
        .rasterize(&scene)
        .map_err(|e| e.to_string())?;
    // `square_mask()` covers x=[1, 7), y=[12, 20) at BASELINE=20.
    assert_eq!(
        img.pixel(3, 15).ok_or("missing glyph pixel")?,
        [255, 0, 0, 255]
    );
    // Outside glyph coverage remains white canvas.
    assert_eq!(
        img.pixel(25, 15).ok_or("missing outside pixel")?,
        [255, 255, 255, 255]
    );
    Ok(())
}

#[test]
fn text_shadow_lowers_reverse_order_with_blur_layer() -> Result<(), String> {
    let mut glyph_run = run(vec![glyph(1, 4.0, BASELINE)], Vec::new())?;
    glyph_run.shadows = vec![
        ae_paint::TextShadow {
            offset_x: 2.0,
            offset_y: 2.0,
            blur_radius: 0.0,
            color: color((255, 0, 0, 255))?,
        },
        ae_paint::TextShadow {
            offset_x: 4.0,
            offset_y: 4.0,
            blur_radius: 4.0,
            color: color((0, 0, 255, 255))?,
        },
    ];
    let list = display_list(glyph_run)?;
    let mut provider = Provider::new();
    let scene = lower_with(&list, &mut provider)?;
    // Last shadow (blue, blur=4 -> sigma=2.0) paints first inside a blur layer,
    // then red unblurred shadow, then main black glyph.
    assert!(matches!(
        scene.commands.as_slice(),
        [
            DisplayCommand::BeginLayer,
            DisplayCommand::GlyphRun { .. },
            DisplayCommand::EndLayer {
                filter: ae_raster::LayerFilter::Blur { radius },
                ..
            },
            DisplayCommand::GlyphRun { .. },
            DisplayCommand::GlyphRun { .. },
        ] if (*radius - 2.0).abs() < 1e-5
    ));
    Ok(())
}

#[test]
fn text_emphasis_lowers_all_shapes_and_fills_to_fill_path() -> Result<(), String> {
    for shape in [
        ae_paint::TextEmphasisShape::Dot,
        ae_paint::TextEmphasisShape::Circle,
        ae_paint::TextEmphasisShape::DoubleCircle,
        ae_paint::TextEmphasisShape::Triangle,
        ae_paint::TextEmphasisShape::Sesame,
    ] {
        for fill in [
            ae_paint::TextEmphasisFill::Filled,
            ae_paint::TextEmphasisFill::Open,
        ] {
            let mut glyph_run = run(vec![glyph(1, 4.0, BASELINE)], Vec::new())?;
            glyph_run.emphasis = Some(ae_paint::TextEmphasis {
                mark: ae_paint::TextEmphasisMark::Shape { fill, shape },
                color: color((0, 128, 0, 255))?,
                over: true,
                centers_x: vec![12.0, 28.0],
                content_top: 10.0,
                content_bottom: 24.0,
            });
            let list = display_list(glyph_run)?;
            let mut provider = Provider::new();
            let scene = lower_with(&list, &mut provider)?;
            let fill_count = scene
                .commands
                .iter()
                .filter(|c| matches!(c, DisplayCommand::FillPath { .. }))
                .count();
            assert_eq!(fill_count, 2, "expected 2 marks for {shape:?}/{fill:?}");
        }
    }
    Ok(())
}
