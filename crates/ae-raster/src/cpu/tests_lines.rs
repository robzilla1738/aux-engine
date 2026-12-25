//! Decoration line commands against the drawing they stand for.

use super::*;
use crate::decoration::{LinePosition, LineSet, LineSpan, LineStroke, LineStyle};
use crate::geometry::AffineTransform;
use crate::scene::DisplayCommand;
use std::sync::Arc;

const STYLES: [LineStyle; 5] = [
    LineStyle::Solid,
    LineStyle::Double,
    LineStyle::Dotted,
    LineStyle::Dashed,
    LineStyle::Wavy,
];

fn stroke(style: LineStyle, position: f32, thickness: f32, color: LinearColor) -> LineStroke {
    LineStroke {
        position: LinePosition::At(position),
        thickness,
        style,
        color,
        above: false,
    }
}

/// Lines that repeat, alternate, hide one another, and overlap.
fn strokes(style: LineStyle) -> Result<Vec<LineStroke>, RasterError> {
    let red = LinearColor::new(0.8, 0.05, 0.05, 1.0)?;
    let blue = LinearColor::new(0.05, 0.1, 0.9, 1.0)?;
    let veil = LinearColor::new(0.1, 0.7, 0.2, 0.3)?;
    let mut strokes = vec![stroke(style, 3.0, 3.0, red); 3];
    for _ in 0..4 {
        strokes.push(stroke(style, 3.0, 3.0, blue));
        strokes.push(stroke(style, -14.0, 2.0, red));
        strokes.push(stroke(style, 3.0, 3.0, red));
    }
    // Overlaps the line above it, so the order between the two shows.
    strokes.extend([stroke(style, 5.0, 3.0, veil); 5]);
    let glaze = LinearColor::new(0.9, 0.0, 0.6, 0.5)?;
    strokes.push(stroke(style, 3.0, 3.0, glaze));
    Ok(strokes)
}

/// Upright, scaled, rotated, and vertical placements of a run from `x0` to `x1`.
fn spans(x0: f32, x1: f32) -> Vec<LineSpan> {
    let span = LineSpan {
        x0,
        x1,
        origin: 24.0,
        transform: AffineTransform::IDENTITY,
        vertical: false,
        offset: (0.0, 0.0),
    };
    let turned = |a, b, c, d, e, f| LineSpan {
        transform: AffineTransform { a, b, c, d, e, f },
        ..span
    };
    vec![
        span,
        turned(1.25, 0.0, 0.0, 1.25, 0.5, -3.25),
        turned(0.96, 0.28, -0.28, 0.96, 4.0, -8.0),
        LineSpan {
            vertical: true,
            ..span
        },
        span.translated(0.0, 7.0),
    ]
}

fn command(
    set: Vec<LineStroke>,
    span: LineSpan,
    clip: Option<Rect>,
) -> Result<DisplayCommand, RasterError> {
    Ok(DisplayCommand::TextLines {
        lines: Arc::new(LineSet::new(set)?),
        span,
        clip,
    })
}

fn scene(commands: Vec<DisplayCommand>) -> Result<DisplayScene, RasterError> {
    DisplayScene::new(150, 150, LinearColor::WHITE, commands)
}

#[test]
fn lines_gathered_into_one_command_paint_what_one_command_per_line_paints()
-> Result<(), RasterError> {
    let clips = [None, Some(Rect::new(7.5, 2.25, 100.0, 120.5)?)];
    for style in STYLES {
        for span in spans(2.0, 120.0) {
            for clip in clips {
                let together = scene(vec![command(strokes(style)?, span, clip)?])?;
                let apart = scene(
                    strokes(style)?
                        .into_iter()
                        .map(|line| command(vec![line], span, clip))
                        .collect::<Result<_, _>>()?,
                )?;
                let fast = FastCpuRasterizer::new();
                let painted = fast.rasterize(&together)?;
                assert!(
                    painted.pixels.chunks(4).any(|pixel| pixel != [255; 4]),
                    "{style:?} {span:?}: nothing drawn"
                );
                assert_eq!(
                    painted,
                    fast.rasterize(&apart)?,
                    "{style:?} {span:?} {clip:?}"
                );
                let reference = CpuRasterizer::new();
                assert_eq!(
                    reference.rasterize(&together)?,
                    reference.rasterize(&apart)?,
                    "{style:?} {span:?} {clip:?}"
                );
            }
        }
    }
    Ok(())
}

/// Each tile expands only its own stretch of a line.
#[test]
fn a_line_cut_to_tiles_paints_what_the_whole_line_paints() -> Result<(), RasterError> {
    let with_tiles = |tile_size| {
        FastCpuRasterizer::with_options(FastRasterOptions {
            tile_size,
            ..FastRasterOptions::default()
        })
    };
    for style in STYLES {
        for span in spans(-333.3, 911.7) {
            let scene = scene(vec![command(strokes(style)?, span, None)?])?;
            assert_eq!(
                with_tiles(16).rasterize(&scene)?,
                with_tiles(512).rasterize(&scene)?,
                "{style:?} {span:?}"
            );
        }
    }
    Ok(())
}

/// Spec: CSS Text Decoration 4 §2.4. Solid lines are device rectangles, floored
/// at one pixel, composited once for each line.
#[test]
fn solid_lines_paint_what_solid_rects_paint() -> Result<(), RasterError> {
    let color = LinearColor::new(0.1, 0.4, 0.8, 0.6)?;
    let span = LineSpan {
        x0: 1.25,
        x1: 20.75,
        origin: 1.0,
        transform: AffineTransform::IDENTITY,
        vertical: false,
        offset: (0.0, 0.0),
    };
    let lines = scene(vec![command(
        vec![stroke(LineStyle::Solid, 1.5, 0.25, color); 7],
        span,
        None,
    )?])?;
    let rects = scene(vec![
        DisplayCommand::SolidRect {
            rect: Rect::new(1.25, 2.5, 20.75, 3.5)?,
            color,
            clip: None,
        };
        7
    ])?;
    assert_eq!(
        CpuRasterizer::new().rasterize(&lines)?,
        CpuRasterizer::new().rasterize(&rects)?
    );
    let fast = FastCpuRasterizer::new();
    assert_eq!(fast.rasterize(&lines)?, fast.rasterize(&rects)?);
    Ok(())
}

/// Far along a very long line the pattern is computed rather than summed, and
/// tiles still agree on it.
#[test]
fn a_very_long_line_is_the_same_from_every_tile() -> Result<(), RasterError> {
    let with_tiles = |tile_size| {
        FastCpuRasterizer::with_options(FastRasterOptions {
            tile_size,
            ..FastRasterOptions::default()
        })
    };
    for style in [LineStyle::Dotted, LineStyle::Dashed, LineStyle::Wavy] {
        // The visible part is millions of steps from either end.
        let span = LineSpan {
            x0: -4_000_000.0,
            x1: 4_000_000.0,
            origin: 24.0,
            transform: AffineTransform::IDENTITY,
            vertical: false,
            offset: (0.0, 0.0),
        };
        let scene = scene(vec![command(strokes(style)?, span, None)?])?;
        let painted = with_tiles(16).rasterize(&scene)?;
        assert!(
            painted.pixels.chunks(4).any(|pixel| pixel != [255; 4]),
            "{style:?}: nothing drawn"
        );
        assert_eq!(painted, with_tiles(512).rasterize(&scene)?, "{style:?}");
    }
    Ok(())
}

/// Spec: CSS Text Decoration 4 §2.2. A double line is two separated strokes;
/// transformed bounds and culling must include both, including overlines.
#[test]
fn double_decoration_bounds_and_culling_cover_both_strokes() -> Result<(), RasterError> {
    let color = LinearColor::new(0.1, 0.4, 0.8, 1.0)?;
    let transform = AffineTransform {
        a: 1.2,
        b: 1.6,
        c: -1.6,
        d: 1.2,
        e: 12.0,
        f: 18.0,
    };
    for above in [false, true] {
        let stroke = LineStroke {
            position: LinePosition::At(4.0),
            thickness: 4.0,
            style: LineStyle::Double,
            color,
            above,
        };
        let set = LineSet::new([stroke])?;
        let span = LineSpan {
            x0: 2.0,
            x1: 26.0,
            origin: 30.0,
            transform,
            vertical: false,
            offset: (0.0, 0.0),
        };
        let Some(bounds) = set.bounds(&span) else {
            return Err(RasterError::Validation(
                "double line has no bounds".to_owned(),
            ));
        };
        let first = transform.transform_rect_bounds(Rect {
            x0: 2.0,
            x1: 26.0,
            y0: 34.0,
            y1: 38.0,
        });
        let step = if above { -5.0 } else { 5.0 };
        let second_local = Rect {
            x0: 2.0,
            x1: 26.0,
            y0: 34.0 + step,
            y1: 38.0 + step,
        };
        let second = transform.transform_rect_bounds(second_local);
        let expected = Rect {
            x0: first.x0.min(second.x0),
            y0: first.y0.min(second.y0),
            x1: first.x1.max(second.x1),
            y1: first.y1.max(second.y1),
        };
        let close = |a: f32, b: f32| (a - b).abs() <= 0.01;
        assert!(
            close(bounds.x0, expected.x0)
                && close(bounds.y0, expected.y0)
                && close(bounds.x1, expected.x1)
                && close(bounds.y1, expected.y1),
            "above={above}: bounds {bounds:?} != expected {expected:?}"
        );

        // Culling with a viewport that only reaches the second stroke must
        // still draw the line (and its geometry still carries both strokes).
        let visible = Rect {
            x0: second.x0 - 0.25,
            y0: second.y0 - 0.25,
            x1: second.x0 + 0.25,
            y1: second.y0 + 0.25,
        };
        let mut calls = 0_usize;
        let mut paths = Vec::new();
        set.draw(&span, None, visible, |geometry, _| {
            calls += 1;
            if let LineGeometry::Paths(parts) = geometry {
                paths = parts.clone();
            }
            Ok::<(), RasterError>(())
        })?;
        assert_eq!(calls, 1, "second stroke was culled: above={above}");
        assert_eq!(paths.len(), 2, "both strokes keep geometry");
    }
    Ok(())
}
