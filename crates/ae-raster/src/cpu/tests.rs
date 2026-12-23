use super::image::composite_sprite_bilinear;
use super::image::composite_srgb_sprite_over_bg;
use super::image::quantize_srgb_roundtrip;
use super::image::restore_bg_and_fg_rect;
use super::image::srgb_roundtrip_thresholds;
use super::layer::compute_layer_bounds;
use super::path::sample_is_filled_refs;
use super::path::visit_path_coverage;
use super::*;
use crate::path::LineSegment;
use crate::path::Path;
use crate::scene::GlyphPlacement;
use crate::scene::{DisplayCommand, LayerFilter};

#[test]
fn blur_layer_spreads_ink_past_the_shape_edge() -> Result<(), RasterError> {
    let scene = DisplayScene::new(
        16,
        16,
        LinearColor::TRANSPARENT,
        vec![
            DisplayCommand::BeginLayer,
            DisplayCommand::SolidRect {
                rect: Rect::new(6.0, 6.0, 10.0, 10.0)?,
                color: LinearColor::BLACK,
                clip: None,
            },
            DisplayCommand::EndLayer {
                opacity: 1.0,
                filter: LayerFilter::Blur { radius: 2.0 },
            },
        ],
    )?;
    let output = CpuRasterizer::new().rasterize(&scene)?;
    let alpha = |x: u32, y: u32| -> u8 { output.pixel(x, y).map_or(0, |pixel| pixel[3]) };
    // The shape's interior stays dark, and the blur spreads alpha into the
    // pixels just outside the unblurred edge.
    // A 4x4 square under sigma 2 has a soft, partly transparent core.
    assert!(alpha(8, 8) > 50, "interior {}", alpha(8, 8));
    assert!(alpha(4, 8) > 10, "left spread {}", alpha(4, 8));
    assert!(alpha(12, 8) > 10, "right spread {}", alpha(12, 8));
    assert!(alpha(0, 0) < 10, "far corner stays clear {}", alpha(0, 0));
    Ok(())
}

#[test]
fn blur_layer_rejects_a_negative_radius() -> Result<(), RasterError> {
    let scene = DisplayScene::new(
        4,
        4,
        LinearColor::TRANSPARENT,
        vec![
            DisplayCommand::BeginLayer,
            DisplayCommand::EndLayer {
                opacity: 1.0,
                filter: LayerFilter::Blur { radius: -1.0 },
            },
        ],
    )?;
    assert!(CpuRasterizer::new().rasterize(&scene).is_err());
    Ok(())
}

#[test]
fn repeated_image_keeps_partial_tiles_on_all_four_edges() -> Result<(), RasterError> {
    let red = [255, 0, 0, 255];
    let green = [0, 255, 0, 255];
    let blue = [0, 0, 255, 255];
    let white = [255; 4];
    let image = Image::new(2, 2, [red, green, blue, white].concat())?;
    let scene = DisplayScene::new(
        6,
        4,
        LinearColor::TRANSPARENT,
        vec![DisplayCommand::RepeatedImage {
            rect: Rect::new(0.0, 0.0, 6.0, 4.0)?,
            tile: Rect::new(1.0, 1.0, 3.0, 3.0)?,
            image: image.into(),
            opacity: 1.0,
            clip: None,
        }],
    )?;
    let output = CpuRasterizer::new().rasterize(&scene)?;
    let first = [white, blue, white, blue, white, blue];
    let second = [green, red, green, red, green, red];
    assert_eq!(
        output.pixels.as_chunks::<4>().0,
        [first, second, first, second].concat()
    );
    Ok(())
}

#[test]
fn repeated_image_samples_centers_through_clip_and_opacity() -> Result<(), RasterError> {
    let image = Image::new(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 128])?;
    let scene = DisplayScene::new(
        7,
        2,
        LinearColor::TRANSPARENT,
        vec![DisplayCommand::RepeatedImage {
            rect: Rect::new(0.0, 0.75, 7.0, 2.0)?,
            tile: Rect::new(0.5, 0.0, 4.5, 1.0)?,
            image: image.into(),
            opacity: 0.5,
            clip: Some(Rect::new(1.5, 0.0, 5.5, 2.0)?),
        }],
    )?;
    let output = CpuRasterizer::new().rasterize(&scene)?;
    let clear = [0; 4];
    let red = [255, 0, 0, 128];
    let green = [0, 255, 0, 64];
    let second = [clear, red, green, green, red, clear, clear];
    assert_eq!(
        output.pixels.as_chunks::<4>().0,
        [[clear; 7], second].concat()
    );
    Ok(())
}

#[test]
fn repeated_image_rejects_a_zero_period() -> Result<(), RasterError> {
    let scene = DisplayScene::new(
        1,
        1,
        LinearColor::WHITE,
        vec![DisplayCommand::RepeatedImage {
            rect: Rect::new(0.0, 0.0, 1.0, 1.0)?,
            tile: Rect::new(0.0, 0.0, 1.0, 0.0)?,
            image: Image::new(1, 1, vec![255; 4])?.into(),
            opacity: 1.0,
            clip: None,
        }],
    );
    assert!(matches!(scene, Err(RasterError::Validation(_))));
    Ok(())
}

#[test]
fn integer_rect_produces_exact_pixels() -> Result<(), RasterError> {
    let red = LinearColor::new(1.0, 0.0, 0.0, 1.0)?;
    let scene = DisplayScene::new(
        4,
        4,
        LinearColor::TRANSPARENT,
        vec![DisplayCommand::SolidRect {
            rect: Rect::new(1.0, 1.0, 3.0, 3.0)?,
            color: red,
            clip: None,
        }],
    )?;
    let image = CpuRasterizer::new().rasterize(&scene)?;
    assert_eq!(image.pixel(0, 0), Some([0, 0, 0, 0]));
    assert_eq!(image.pixel(1, 1), Some([255, 0, 0, 255]));
    assert_eq!(image.pixel(2, 2), Some([255, 0, 0, 255]));
    assert_eq!(image.pixel(3, 3), Some([0, 0, 0, 0]));
    Ok(())
}

/// A flat box edge snaps to the nearest pixel boundary, so the boundary
/// pixels are fully covered instead of blended: `1.4..2.6` covers exactly
/// pixels 1 and 2 and nothing is left half-covered.
///
/// Spec: CSS Backgrounds 3 §2.4; a translucent color must paint like its
/// pre-composited opaque equivalent, which only holds under full coverage.
#[test]
fn fractional_rect_snaps_its_edges_to_whole_pixels() -> Result<(), RasterError> {
    let scene = DisplayScene::new(
        4,
        4,
        LinearColor::WHITE,
        vec![DisplayCommand::SolidRect {
            rect: Rect::new(1.4, 1.4, 2.6, 2.6)?,
            color: LinearColor::new(1.0, 0.0, 0.0, 0.5)?,
            clip: None,
        }],
    )?;
    let image = CpuRasterizer::new().rasterize(&scene)?;
    // 0.5 red over white in sRGB space is 255 red, 127 green and blue.
    let ink = Some([255, 127, 127, 255]);
    for (x, y) in [(1, 1), (2, 1), (1, 2), (2, 2)] {
        assert_eq!(image.pixel(x, y), ink, "covered pixel ({x},{y})");
    }
    for (x, y) in [(0, 1), (3, 1), (1, 0), (1, 3)] {
        assert_eq!(image.pixel(x, y), Some([255, 255, 255, 255]), "({x},{y})");
    }
    Ok(())
}

/// A sub-pixel box must still paint: snapping widens the zero-width span to
/// one whole pixel rather than dropping the box.
///
/// Spec: CSS Backgrounds 3 §2.4 and CSS 2.2 §8.5.3 (a hairline border is
/// painted, never discarded).
#[test]
fn sub_pixel_rect_still_paints_one_pixel() -> Result<(), RasterError> {
    let scene = DisplayScene::new(
        4,
        4,
        LinearColor::WHITE,
        vec![
            DisplayCommand::SolidRect {
                rect: Rect::new(1.6, 0.0, 1.9, 4.0)?,
                color: LinearColor::BLACK,
                clip: None,
            },
            DisplayCommand::SolidRect {
                rect: Rect::new(0.0, 2.1, 4.0, 2.2)?,
                color: LinearColor::BLACK,
                clip: None,
            },
        ],
    )?;
    let image = CpuRasterizer::new().rasterize(&scene)?;
    // Both spans round onto a single row/column and cover it fully.
    assert_eq!(image.pixel(2, 0), Some([0, 0, 0, 255]));
    assert_eq!(image.pixel(2, 3), Some([0, 0, 0, 255]));
    assert_eq!(image.pixel(0, 2), Some([0, 0, 0, 255]));
    assert_eq!(image.pixel(3, 2), Some([0, 0, 0, 255]));
    assert_eq!(image.pixel(2, 2), Some([0, 0, 0, 255]));
    // And they do not smear over their neighbours.
    assert_eq!(image.pixel(1, 0), Some([255, 255, 255, 255]));
    assert_eq!(image.pixel(3, 0), Some([255, 255, 255, 255]));
    assert_eq!(image.pixel(0, 1), Some([255, 255, 255, 255]));
    assert_eq!(image.pixel(3, 1), Some([255, 255, 255, 255]));
    assert_eq!(image.pixel(0, 3), Some([255, 255, 255, 255]));
    Ok(())
}

/// Snapping is per box, so two abutting boxes that share a fractional edge
/// agree on it: no seam of the backdrop shows between them and neither box
/// bleeds into the other.
#[test]
fn abutting_fractional_rects_share_one_snapped_edge() -> Result<(), RasterError> {
    let scene = DisplayScene::new(
        6,
        1,
        LinearColor::WHITE,
        vec![
            DisplayCommand::SolidRect {
                rect: Rect::new(0.0, 0.0, 2.7, 1.0)?,
                color: LinearColor::new(1.0, 0.0, 0.0, 0.5)?,
                clip: None,
            },
            DisplayCommand::SolidRect {
                rect: Rect::new(2.7, 0.0, 6.0, 1.0)?,
                color: LinearColor::new(0.0, 0.0, 1.0, 0.5)?,
                clip: None,
            },
        ],
    )?;
    let image = CpuRasterizer::new().rasterize(&scene)?;
    assert_eq!(image.pixel(2, 0), Some([255, 127, 127, 255]));
    assert_eq!(image.pixel(3, 0), Some([127, 127, 255, 255]));
    assert_ne!(image.pixel(2, 0), Some([255, 255, 255, 255]));
    Ok(())
}

#[test]
fn overlapping_opacity_group_stays_uniform() -> Result<(), RasterError> {
    let blue = LinearColor::new(0.0, 0.0, 1.0, 1.0)?;
    let left = Rect::new(0.0, 0.0, 10.0, 10.0)?;
    let right = Rect::new(5.0, 0.0, 15.0, 10.0)?;
    let grouped = DisplayScene::new(
        20,
        10,
        LinearColor::WHITE,
        vec![
            DisplayCommand::BeginLayer,
            DisplayCommand::SolidRect {
                rect: left,
                color: blue,
                clip: None,
            },
            DisplayCommand::SolidRect {
                rect: right,
                color: blue,
                clip: None,
            },
            DisplayCommand::EndLayer {
                opacity: 0.5,
                filter: LayerFilter::None,
            },
        ],
    )?;
    let single = DisplayScene::new(
        20,
        10,
        LinearColor::WHITE,
        vec![DisplayCommand::SolidRect {
            rect: left,
            color: LinearColor::new(0.0, 0.0, 1.0, 0.5)?,
            clip: None,
        }],
    )?;
    let grouped = CpuRasterizer::new().rasterize(&grouped)?;
    let single = CpuRasterizer::new().rasterize(&single)?;
    let sample = single.pixel(2, 2);
    assert_eq!(grouped.pixel(2, 2), sample);
    assert_eq!(grouped.pixel(7, 2), sample);
    assert_eq!(grouped.pixel(12, 2), sample);

    let per_item = DisplayScene::new(
        20,
        10,
        LinearColor::WHITE,
        vec![
            DisplayCommand::SolidRect {
                rect: left,
                color: LinearColor::new(0.0, 0.0, 1.0, 0.5)?,
                clip: None,
            },
            DisplayCommand::SolidRect {
                rect: right,
                color: LinearColor::new(0.0, 0.0, 1.0, 0.5)?,
                clip: None,
            },
        ],
    )?;
    let per_item = CpuRasterizer::new().rasterize(&per_item)?;
    assert_ne!(grouped.pixel(7, 2), per_item.pixel(7, 2));
    Ok(())
}

#[test]
fn invert_of_opaque_yellow_is_blue() -> Result<(), RasterError> {
    let scene = DisplayScene::new(
        4,
        4,
        LinearColor::TRANSPARENT,
        vec![
            DisplayCommand::BeginLayer,
            DisplayCommand::SolidRect {
                rect: Rect::new(0.0, 0.0, 4.0, 4.0)?,
                color: LinearColor::new(1.0, 1.0, 0.0, 1.0)?,
                clip: None,
            },
            DisplayCommand::EndLayer {
                opacity: 1.0,
                filter: LayerFilter::Invert { amount: 1.0 },
            },
        ],
    )?;
    let image = CpuRasterizer::new().rasterize(&scene)?;
    assert_eq!(image.pixel(1, 1), Some([0, 0, 255, 255]));
    Ok(())
}

#[test]
fn a_layer_must_be_closed() {
    let opened = DisplayScene::new(1, 1, LinearColor::WHITE, vec![DisplayCommand::BeginLayer]);
    assert!(opened.is_err());
}

#[test]
fn triangle_path_is_antialiased_deterministically() -> Result<(), RasterError> {
    let mut builder = Path::builder();
    builder.move_to(1.0, 1.0)?;
    builder.line_to(7.0, 1.0)?;
    builder.line_to(4.0, 7.0)?;
    builder.close();
    let scene = DisplayScene::new(
        8,
        8,
        LinearColor::WHITE,
        vec![DisplayCommand::FillPath {
            path: builder.finish(),
            fill_rule: FillRule::NonZero,
            color: LinearColor::BLACK,
            clip: None,
        }],
    )?;
    let first = CpuRasterizer::new().rasterize(&scene)?;
    let second = CpuRasterizer::new().rasterize(&scene)?;
    assert_eq!(first, second);
    assert!(first.pixels.iter().any(|v| *v != 0 && *v != 255));
    Ok(())
}

#[test]
fn glyph_run_composites_its_mask_at_the_pen_origin() -> Result<(), RasterError> {
    let mask = std::sync::Arc::new(crate::glyph::GlyphMask {
        left: 1,
        top: 1,
        width: 2,
        height: 2,
        coverage: vec![255; 4],
    });
    let scene = DisplayScene::new(
        8,
        8,
        LinearColor::WHITE,
        vec![DisplayCommand::GlyphRun {
            glyphs: vec![GlyphPlacement {
                mask,
                x: 2.0,
                y: 2.0,
            }],
            color: LinearColor::BLACK,
            clip: None,
        }],
    )?;
    let image = CpuRasterizer::new().rasterize(&scene)?;
    // Origin (2,2) plus the mask's (1,1) offset puts ink on (3,3)..(4,4).
    assert_eq!(image.pixel(3, 3), Some([0, 0, 0, 255]));
    assert_eq!(image.pixel(4, 4), Some([0, 0, 0, 255]));
    assert_eq!(image.pixel(2, 2), Some([255, 255, 255, 255]));
    assert_eq!(image.pixel(5, 3), Some([255, 255, 255, 255]));
    Ok(())
}

/// Overlapping masks of one translucent run blend the group opacity once.
///
/// Spec: CSS Color 3 §3.2. Two fully covered pixels of black at alpha 0.5
/// over white must match a single glyph. Source-over of the color twice
/// would darken the overlap (0.5 over 0.5 is 0.75).
#[test]
fn overlapping_translucent_glyphs_blend_as_one_group() -> Result<(), RasterError> {
    let color = LinearColor::new(0.0, 0.0, 0.0, 0.5)?;
    let wide = std::sync::Arc::new(crate::glyph::GlyphMask {
        left: 0,
        top: 0,
        width: 2,
        height: 1,
        coverage: vec![255, 255],
    });
    let overlap = std::sync::Arc::new(crate::glyph::GlyphMask {
        left: 0,
        top: 0,
        width: 1,
        height: 1,
        coverage: vec![255],
    });
    let once = DisplayScene::new(
        3,
        1,
        LinearColor::WHITE,
        vec![DisplayCommand::GlyphRun {
            glyphs: vec![GlyphPlacement {
                mask: wide.clone(),
                x: 0.0,
                y: 0.0,
            }],
            color,
            clip: None,
        }],
    )?;
    let twice = DisplayScene::new(
        3,
        1,
        LinearColor::WHITE,
        vec![DisplayCommand::GlyphRun {
            glyphs: vec![
                GlyphPlacement {
                    mask: wide,
                    x: 0.0,
                    y: 0.0,
                },
                GlyphPlacement {
                    mask: overlap,
                    x: 0.0,
                    y: 0.0,
                },
            ],
            color,
            clip: None,
        }],
    )?;
    let single = CpuRasterizer::new().rasterize(&once)?;
    let grouped = CpuRasterizer::new().rasterize(&twice)?;
    let ink = single.pixel(0, 0);
    assert_eq!(grouped.pixel(0, 0), ink);
    assert_eq!(grouped.pixel(1, 0), single.pixel(1, 0));
    assert_eq!(grouped.pixel(2, 0), Some([255, 255, 255, 255]));
    assert_ne!(ink, Some([0, 0, 0, 255]));
    assert_ne!(ink, Some([255, 255, 255, 255]));
    Ok(())
}

#[test]
fn gradient_encoded_srgb_midpoint_matches_legacy_interpolation() -> Result<(), RasterError> {
    // CSS Color 4: legacy colors interpolate in gamma-encoded sRGB, so the
    // red-to-green midpoint is (128, 128, 0), not the linear-light value.
    let red = LinearColor::new(1.0, 0.0, 0.0, 1.0)?;
    let green = LinearColor::new(0.0, 1.0, 0.0, 1.0)?;
    let mid = gradient_color(
        0.0,
        0.0,
        100.0,
        0.0,
        red,
        green,
        0.0,
        1.0,
        ColorSpace::Srgb,
        50.0,
        0.0,
    );
    let [r, g, b, a] = mid.to_rgba8_srgb();
    assert!((127..=128).contains(&r), "red channel {r}");
    assert!((127..=128).contains(&g), "green channel {g}");
    assert_eq!([b, a], [0, 255]);
    Ok(())
}

#[test]
fn gradient_linear_midpoint_matches_srgb_linear_interpolation() -> Result<(), RasterError> {
    let red = LinearColor::new(1.0, 0.0, 0.0, 1.0)?;
    let green = LinearColor::new(0.0, 1.0, 0.0, 1.0)?;
    let mid = gradient_color(
        0.0,
        0.0,
        100.0,
        0.0,
        red,
        green,
        0.0,
        1.0,
        ColorSpace::LinearSrgb,
        50.0,
        0.0,
    );
    let [r, g, b, a] = mid.to_rgba8_srgb();
    assert!((186..=189).contains(&r), "red channel {r}");
    assert!((186..=189).contains(&g), "green channel {g}");
    assert_eq!([b, a], [0, 255]);
    Ok(())
}

#[test]
fn gradient_interpolates_premultiplied_alpha() -> Result<(), RasterError> {
    // Transparent red contributes no red at the midpoint (CSS Color 4
    // premultiplied interpolation); a straight-alpha lerp would.
    let clear_red = LinearColor::new(1.0, 0.0, 0.0, 0.0)?;
    let blue = LinearColor::new(0.0, 0.0, 1.0, 1.0)?;
    let mid = gradient_color(
        0.0,
        0.0,
        100.0,
        0.0,
        clear_red,
        blue,
        0.0,
        1.0,
        ColorSpace::LinearSrgb,
        50.0,
        0.0,
    );
    assert_eq!(mid.r, 0.0);
    assert_eq!(mid.g, 0.0);
    assert_eq!(mid.b, 1.0);
    assert_eq!(mid.a, 0.5);
    Ok(())
}

#[test]
fn gradient_stop_positions_offset_clamp_and_hard_stop() {
    let black = LinearColor::BLACK;
    let white = LinearColor::WHITE;
    let at = |x: f32, start_pos: f32, end_pos: f32| {
        gradient_color(
            0.0,
            0.0,
            100.0,
            0.0,
            black,
            white,
            start_pos,
            end_pos,
            ColorSpace::LinearSrgb,
            x,
            0.0,
        )
    };
    // Offset stops: solid before 25%, solid after 75%, midpoint at 50%.
    assert_eq!(at(0.0, 0.25, 0.75), black);
    assert_eq!(at(100.0, 0.25, 0.75), white);
    let mid = at(50.0, 0.25, 0.75);
    assert!((mid.r - 0.5).abs() < 1e-6, "{}", mid.r);
    // Hard stop: black before the shared position, white at and after it.
    assert_eq!(at(25.0, 0.5, 0.5), black);
    assert_eq!(at(50.0, 0.5, 0.5), white);
    assert_eq!(at(75.0, 0.5, 0.5), white);
}

#[test]
fn glyph_run_with_no_glyphs_paints_nothing() -> Result<(), RasterError> {
    let scene = DisplayScene::new(
        4,
        4,
        LinearColor::WHITE,
        vec![DisplayCommand::GlyphRun {
            glyphs: Vec::new(),
            color: LinearColor::BLACK,
            clip: None,
        }],
    )?;
    let image = CpuRasterizer::new().rasterize(&scene)?;
    assert!(
        image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| *pixel == [255, 255, 255, 255])
    );
    Ok(())
}

#[test]
fn fill_gradient_supports_multi_stop_radial_conic_repeating_and_oklab() -> Result<(), RasterError> {
    let mut rect_builder = Path::builder();
    rect_builder.move_to(0.0, 0.0)?;
    rect_builder.line_to(40.0, 0.0)?;
    rect_builder.line_to(40.0, 10.0)?;
    rect_builder.line_to(0.0, 10.0)?;
    rect_builder.close();
    let rect_path = rect_builder.finish();

    let mut square_builder = Path::builder();
    square_builder.move_to(0.0, 0.0)?;
    square_builder.line_to(20.0, 0.0)?;
    square_builder.line_to(20.0, 20.0)?;
    square_builder.line_to(0.0, 20.0)?;
    square_builder.close();
    let square_path = square_builder.finish();

    let stops = vec![
        crate::scene::GradientStop {
            offset: 0.0,
            color: LinearColor::new(1.0, 0.0, 0.0, 1.0)?,
        },
        crate::scene::GradientStop {
            offset: 0.5,
            color: LinearColor::new(0.0, 1.0, 0.0, 1.0)?,
        },
        crate::scene::GradientStop {
            offset: 1.0,
            color: LinearColor::new(0.0, 0.0, 1.0, 1.0)?,
        },
    ];
    let scene = DisplayScene::new(
        40,
        10,
        LinearColor::TRANSPARENT,
        vec![DisplayCommand::FillGradient {
            path: rect_path,
            fill_rule: FillRule::NonZero,
            kind: crate::scene::GradientKind::Linear {
                x0: 0.0,
                y0: 0.0,
                x1: 40.0,
                y1: 0.0,
            },
            stops: stops.clone(),
            repeating: false,
            space: crate::scene::GradientSpace::Srgb,
            clip: None,
        }],
    )?;
    let linear_img = CpuRasterizer::new().rasterize(&scene)?;
    let px_at = |img: &Image, x: u32, y: u32| -> [u8; 4] { img.pixel(x, y).unwrap_or([0; 4]) };
    assert!(px_at(&linear_img, 1, 5)[0] > 230);
    assert!(px_at(&linear_img, 20, 5)[1] > 230);
    assert!(px_at(&linear_img, 38, 5)[2] > 230);

    let radial_scene = DisplayScene::new(
        20,
        20,
        LinearColor::TRANSPARENT,
        vec![DisplayCommand::FillGradient {
            path: square_path.clone(),
            fill_rule: FillRule::NonZero,
            kind: crate::scene::GradientKind::Radial {
                cx: 10.0,
                cy: 10.0,
                rx: 10.0,
                ry: 10.0,
            },
            stops: stops.clone(),
            repeating: true,
            space: crate::scene::GradientSpace::Oklab,
            clip: None,
        }],
    )?;
    let radial_img = CpuRasterizer::new().rasterize(&radial_scene)?;
    assert!(px_at(&radial_img, 10, 10)[0] > 220);

    let conic_scene = DisplayScene::new(
        20,
        20,
        LinearColor::TRANSPARENT,
        vec![DisplayCommand::FillGradient {
            path: square_path,
            fill_rule: FillRule::NonZero,
            kind: crate::scene::GradientKind::Conic {
                cx: 10.0,
                cy: 10.0,
                angle_rad: 0.0,
            },
            stops,
            repeating: false,
            space: crate::scene::GradientSpace::LinearSrgb,
            clip: None,
        }],
    )?;
    let conic_img = CpuRasterizer::new().rasterize(&conic_scene)?;
    assert_eq!(conic_img.pixels.len(), 20 * 20 * 4);
    Ok(())
}

#[test]
fn backdrop_filter_and_clip_layer_mask_rasterize_cleanly() -> Result<(), RasterError> {
    let mut clip_builder = Path::builder();
    clip_builder.move_to(10.0, 0.0)?;
    clip_builder.line_to(20.0, 10.0)?;
    clip_builder.line_to(10.0, 20.0)?;
    clip_builder.line_to(0.0, 10.0)?;
    clip_builder.close();
    let clip_path = clip_builder.finish();

    let red = LinearColor::new(1.0, 0.0, 0.0, 1.0)?;
    let blue = LinearColor::new(0.0, 0.0, 1.0, 1.0)?;
    let scene = DisplayScene::new(
        20,
        20,
        LinearColor::WHITE,
        vec![
            DisplayCommand::SolidRect {
                rect: Rect::new(8.0, 0.0, 12.0, 20.0)?,
                color: red,
                clip: None,
            },
            DisplayCommand::BackdropFilter {
                rect: Rect::new(4.0, 4.0, 16.0, 16.0)?,
                mask: None,
                filters: vec![crate::scene::LayerFilter::Blur { radius: 2.0 }],
                clip: None,
            },
            DisplayCommand::BeginClipLayer,
            DisplayCommand::SolidRect {
                rect: Rect::new(0.0, 0.0, 20.0, 20.0)?,
                color: blue,
                clip: None,
            },
            DisplayCommand::EndClipLayer {
                path: clip_path,
                fill_rule: FillRule::NonZero,
                clip: None,
            },
        ],
    )?;
    let img = CpuRasterizer::new().rasterize(&scene)?;
    assert_eq!(img.pixel(0, 0), Some([255, 255, 255, 255]));
    assert_eq!(img.pixel(10, 10), Some([0, 0, 255, 255]));
    Ok(())
}

#[test]
fn tight_offscreen_blur_and_nested_clip_preserve_full_spread() -> Result<(), RasterError> {
    let mut clip_builder = Path::builder();
    clip_builder.move_to(14.0, 14.0)?;
    clip_builder.line_to(18.0, 14.0)?;
    clip_builder.line_to(18.0, 18.0)?;
    clip_builder.line_to(14.0, 18.0)?;
    clip_builder.close();
    let clip_path = clip_builder.finish();

    // A solid bar outside `[14, 18)` blurs inward into `[14, 18)` before the
    // outer ClipLayer trims `[14, 18)`. Tight bounds must keep the inner blur
    // layer unclipped by the outer ClipLayer until EndLayer composites.
    let scene = DisplayScene::new(
        32,
        32,
        LinearColor::WHITE,
        vec![
            DisplayCommand::BeginClipLayer,
            DisplayCommand::BeginLayer,
            DisplayCommand::SolidRect {
                rect: Rect::new(10.0, 14.0, 13.0, 18.0)?,
                color: LinearColor::BLACK,
                clip: None,
            },
            DisplayCommand::EndLayer {
                opacity: 1.0,
                filter: crate::scene::LayerFilter::Blur { radius: 2.0 },
            },
            DisplayCommand::EndClipLayer {
                path: clip_path,
                fill_rule: FillRule::NonZero,
                clip: None,
            },
        ],
    )?;
    let img = CpuRasterizer::new().rasterize(&scene)?;
    // Left edge inside clip receives blurred black halo from [10, 13); far outside stays white.
    let inner = img
        .pixel(14, 15)
        .ok_or_else(|| RasterError::Validation("inner pixel out of bounds".into()))?;
    let outside = img
        .pixel(12, 15)
        .ok_or_else(|| RasterError::Validation("outside pixel out of bounds".into()))?;
    assert!(
        inner[0] < 255,
        "blur spread should enter clip region: {inner:?}"
    );
    assert_eq!(outside, [255, 255, 255, 255]);

    let bounds = compute_layer_bounds(&scene.commands, 32, 32)?;
    assert!(bounds[0].is_some());
    assert!(bounds[1].is_some());
    Ok(())
}

#[test]
fn scanline_gap_path_coverage_matches_brute_force_subpixels() -> Result<(), RasterError> {
    // Concave star + inner hole tested under both NonZero and EvenOdd with
    // fractional clip boundaries to prove scanline-gap fill is bit-exact.
    let mut pb = Path::builder();
    pb.move_to(2.25, 2.5)?;
    pb.line_to(29.75, 4.0)?;
    pb.line_to(20.0, 15.0)?;
    pb.line_to(28.5, 27.5)?;
    pb.line_to(3.5, 25.0)?;
    pb.line_to(11.5, 14.5)?;
    pb.close();
    pb.move_to(13.0, 10.0)?;
    pb.line_to(19.5, 10.0)?;
    pb.line_to(19.5, 20.5)?;
    pb.line_to(13.0, 20.5)?;
    pb.close();
    let path = pb.finish();
    let segments = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
    let seg_refs: Vec<&LineSegment> = segments.iter().collect();
    let sample_count = REFERENCE_SAMPLES_PER_AXIS * REFERENCE_SAMPLES_PER_AXIS;
    let inv_samples = 1.0 / exact_u32_to_f32(REFERENCE_SAMPLES_PER_AXIS);
    let inv_sample_count = 1.0 / exact_u32_to_f32(sample_count);

    for fill_rule in [FillRule::NonZero, FillRule::EvenOdd] {
        for clip in [None, Some(Rect::new(5.375, 4.125, 25.625, 24.875)?)] {
            let mut fast = vec![0.0_f32; 32 * 32];
            visit_path_coverage(&segments, fill_rule, clip, 32, 32, None, |x, y, cov| {
                fast[(y as usize) * 32 + (x as usize)] = cov;
                Ok(())
            })?;
            for y in 0..32_u32 {
                for x in 0..32_u32 {
                    let mut covered = 0_u32;
                    for sy in 0..REFERENCE_SAMPLES_PER_AXIS {
                        let py = exact_u32_to_f32(y) + (exact_u32_to_f32(sy) + 0.5) * inv_samples;
                        for sx in 0..REFERENCE_SAMPLES_PER_AXIS {
                            let px =
                                exact_u32_to_f32(x) + (exact_u32_to_f32(sx) + 0.5) * inv_samples;
                            let in_clip = clip
                                .is_none_or(|c| px >= c.x0 && px < c.x1 && py >= c.y0 && py < c.y1);
                            if in_clip && sample_is_filled_refs(px, py, &seg_refs, fill_rule) {
                                covered += 1;
                            }
                        }
                    }
                    let want = exact_u32_to_f32(covered) * inv_sample_count;
                    let got = fast[(y as usize) * 32 + (x as usize)];
                    assert_eq!(
                        got.to_bits(),
                        want.to_bits(),
                        "mismatch at ({x},{y}) rule={fill_rule:?} clip={clip:?}: got={got} want={want}"
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn srgb_blender_matches_reference_composite_bit_identically() {
    let mut blender = SrgbBlender::new();
    let samples = [
        PremulLinearColor::from_straight(LinearColor::TRANSPARENT),
        PremulLinearColor::from_straight(LinearColor {
            r: 0.012,
            g: 0.076,
            b: 0.686,
            a: 0.68,
        }),
        PremulLinearColor::from_straight(LinearColor {
            r: 0.003,
            g: 0.004,
            b: 0.006,
            a: 1.0,
        }),
        PremulLinearColor::from_straight(LinearColor {
            r: 0.9,
            g: 0.35,
            b: 0.12,
            a: 0.35,
        }),
    ];
    // Exercise both cold misses, repeated dst hits, and repeated (src, dst) hits.
    for &dst in &samples {
        for &src in &samples {
            for _ in 0..2 {
                let got = blender.blend(src, dst);
                let want = composite_srgb(src, dst);
                assert_eq!(got.r.to_bits(), want.r.to_bits());
                assert_eq!(got.g.to_bits(), want.g.to_bits());
                assert_eq!(got.b.to_bits(), want.b.to_bits());
                assert_eq!(got.a.to_bits(), want.a.to_bits());
            }
        }
    }
}

#[test]
fn srgb_sprite_composite_matches_full_layer_rasterization() -> Result<(), RasterError> {
    let bg_color = LinearColor::new(0.02, 0.04, 0.08, 1.0)?;
    let bg_stripe = LinearColor::new(0.65, 0.12, 0.28, 1.0)?;
    let shadow_color = LinearColor::new(0.012, 0.076, 0.686, 0.35)?;
    let pill_color = LinearColor::new(0.012, 0.076, 0.686, 1.0)?;
    let bg_scene = DisplayScene::new(
        48,
        32,
        bg_color,
        vec![DisplayCommand::SolidRect {
            rect: Rect::new(0.0, 12.0, 48.0, 22.0)?,
            color: bg_stripe,
            clip: None,
        }],
    )?;
    let sprite_cmds = vec![
        DisplayCommand::SolidRect {
            rect: Rect::new(0.0, 0.0, 16.0, 10.0)?,
            color: shadow_color,
            clip: None,
        },
        DisplayCommand::SolidRect {
            rect: Rect::new(2.0, 2.0, 14.0, 8.0)?,
            color: pill_color,
            clip: None,
        },
    ];
    let sprite_scene = DisplayScene::new(16, 10, LinearColor::TRANSPARENT, sprite_cmds.clone())?;
    let raster = CpuRasterizer::new();
    let bg_surface = raster.rasterize_sprite_surface(&bg_scene)?;
    let sprite_surface = raster.rasterize_sprite_surface(&sprite_scene)?;

    for &(dx, dy, opacity) in &[(6_u32, 8_u32, 0.65_f32), (14, 10, 1.0), (20, 4, 0.25)] {
        let mut dst = raster.rasterize(&bg_scene)?;
        composite_srgb_sprite_over_bg(
            &mut dst,
            &bg_surface,
            None,
            (0, 0),
            &sprite_surface,
            (exact_u32_to_f32(dx), exact_u32_to_f32(dy)),
            opacity,
            (0, 0, 48, 32),
        );
        let shifted_sprite = vec![
            DisplayCommand::SolidRect {
                rect: Rect::new(
                    exact_u32_to_f32(dx),
                    exact_u32_to_f32(dy),
                    exact_u32_to_f32(dx + 16),
                    exact_u32_to_f32(dy + 10),
                )?,
                color: shadow_color,
                clip: None,
            },
            DisplayCommand::SolidRect {
                rect: Rect::new(
                    exact_u32_to_f32(dx + 2),
                    exact_u32_to_f32(dy + 2),
                    exact_u32_to_f32(dx + 14),
                    exact_u32_to_f32(dy + 8),
                )?,
                color: pill_color,
                clip: None,
            },
        ];
        let mut full_cmds = bg_scene.commands.clone();
        full_cmds.push(DisplayCommand::BeginLayer);
        full_cmds.extend(shifted_sprite);
        full_cmds.push(DisplayCommand::EndLayer {
            opacity,
            filter: crate::scene::LayerFilter::None,
        });
        let want = raster.rasterize(&DisplayScene::new(48, 32, bg_color, full_cmds)?)?;
        assert_eq!(
            dst, want,
            "integer sprite composite mismatch at dx={dx} dy={dy} opacity={opacity}"
        );
    }

    // Crop preserves exact sub-surface bytes and sRGB floats.
    let cropped = bg_surface.crop(4, 10, 20, 12)?;
    assert_eq!(cropped.width, 20);
    assert_eq!(cropped.height, 12);
    assert_eq!(cropped.srgb[2 * 20], bg_surface.srgb[12 * 48 + 4]);
    Ok(())
}

#[test]
fn srgb_roundtrip_thresholds_match_lut_decode_quantize_bit_identically() {
    let dec_lut = crate::color::srgb_decode_lut();
    let tables = crate::color::srgb_quantize_tables();
    let thresholds = srgb_roundtrip_thresholds();

    for &t in thresholds {
        let bits = t.to_bits();
        for candidate_bits in [bits.saturating_sub(1), bits, bits.saturating_add(1)] {
            let v = f32::from_bits(candidate_bits);
            let got = quantize_srgb_roundtrip(v, thresholds);
            let want = crate::color::quantize_srgb_u8_with_tables(
                crate::color::srgb_decode_with_lut(v, dec_lut),
                tables,
            );
            assert_eq!(
                got, want,
                "threshold mismatch at v={v} (bits={candidate_bits:#x})"
            );
        }
    }
    for i in 0..=10_000_u32 {
        let v = exact_u32_to_f32(i) / 10_000.0;
        let got = quantize_srgb_roundtrip(v, thresholds);
        let want = crate::color::quantize_srgb_u8_with_tables(
            crate::color::srgb_decode_with_lut(v, dec_lut),
            tables,
        );
        assert_eq!(got, want, "sweep mismatch at v={v}");
    }
}

#[test]
fn axis_aligned_fractional_sprite_paths_match_general_bilinear() -> Result<(), RasterError> {
    let bg_color = LinearColor::new(0.02, 0.04, 0.08, 1.0)?;
    let bg_scene = DisplayScene::new(
        48,
        36,
        bg_color,
        vec![DisplayCommand::SolidRect {
            rect: Rect::new(0.0, 10.0, 48.0, 24.0)?,
            color: LinearColor::new(0.55, 0.14, 0.25, 1.0)?,
            clip: None,
        }],
    )?;
    let fg_scene = DisplayScene::new(
        48,
        36,
        LinearColor::TRANSPARENT,
        vec![
            DisplayCommand::SolidRect {
                rect: Rect::new(20.0, 12.0, 32.0, 26.0)?,
                color: LinearColor::new(0.9, 0.25, 0.1, 0.45)?,
                clip: None,
            },
            DisplayCommand::SolidRect {
                rect: Rect::new(32.0, 12.0, 40.0, 26.0)?,
                color: LinearColor::new(0.1, 0.8, 0.3, 1.0)?,
                clip: None,
            },
        ],
    )?;
    let sprite_scene = DisplayScene::new(
        18,
        12,
        LinearColor::TRANSPARENT,
        vec![
            DisplayCommand::SolidRect {
                rect: Rect::new(0.0, 0.0, 18.0, 12.0)?,
                color: LinearColor::new(0.012, 0.076, 0.686, 0.35)?,
                clip: None,
            },
            DisplayCommand::SolidRect {
                rect: Rect::new(3.0, 2.0, 15.0, 10.0)?,
                color: LinearColor::new(0.012, 0.076, 0.686, 1.0)?,
                clip: None,
            },
        ],
    )?;
    let raster = CpuRasterizer::new();
    let bg = raster.rasterize_sprite_surface(&bg_scene)?;
    let fg = raster.rasterize_sprite_surface(&fg_scene)?;
    let sprite = raster.rasterize_sprite_surface(&sprite_scene)?;

    let cases = [
        (8.0_f32, 6.36_f32, 0.72_f32),
        (16.0, 10.75, 1.0),
        (7.35, 8.0, 0.68),
        (18.6, 12.0, 1.0),
        (-2.0, 4.25, 0.8),
        (-2.4, 4.0, 0.8),
    ];
    for with_fg in [false, true] {
        let fg_opt = with_fg.then_some(&fg);
        for &(sx, sy, opacity) in &cases {
            let mut got = raster.rasterize(&bg_scene)?;
            composite_srgb_sprite_over_bg(
                &mut got,
                &bg,
                fg_opt,
                (0, 0),
                &sprite,
                (sx, sy),
                opacity,
                (0, 0, 48, 36),
            );
            let mut ref_img = raster.rasterize(&bg_scene)?;
            restore_bg_and_fg_rect(
                &mut ref_img,
                &bg,
                fg_opt,
                (0, 0),
                (0, 0, 48, 36),
                srgb_roundtrip_thresholds(),
            );
            composite_sprite_bilinear(
                &mut ref_img,
                &bg,
                fg_opt,
                (0, 0),
                &sprite,
                (sx, sy),
                opacity,
                (0, 0, 48, 36),
            );
            for (idx, (&a, &b)) in got.pixels.iter().zip(ref_img.pixels.iter()).enumerate() {
                assert!(
                    a.abs_diff(b) <= 1,
                    "mismatch >1 LSB at byte {idx} for with_fg={with_fg} origin=({sx},{sy}) opacity={opacity}: got={a} want={b}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn a_stacked_rect_draws_what_that_many_solid_rects_draw() -> Result<(), RasterError> {
    let rect = Rect::new(1.25, 2.5, 20.75, 4.0)?;
    let color = LinearColor::new(0.1, 0.4, 0.8, 0.6)?;
    let scene = |commands| DisplayScene::new(32, 8, LinearColor::WHITE, commands);
    let single = DisplayCommand::SolidRect {
        rect,
        color,
        clip: None,
    };
    let apart = scene(vec![single; 7])?;
    let stacked = scene(vec![DisplayCommand::StackedRect {
        rect,
        color,
        clip: None,
        layers: 7,
    }])?;
    assert_eq!(
        CpuRasterizer::new().rasterize(&apart)?,
        CpuRasterizer::new().rasterize(&stacked)?
    );
    let fast = FastCpuRasterizer::new();
    assert_eq!(fast.rasterize(&apart)?, fast.rasterize(&stacked)?);
    Ok(())
}
