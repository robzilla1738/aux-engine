//! Differential, accuracy, determinism, and compact-format tests for [`FastCpuRasterizer`].

use std::sync::Arc;

use super::analytic::{AnalyticScratch, FixedPath, visit_analytic_rows};
use super::format::{f16_to_f32, f32_to_f16};
use super::*;
use crate::glyph::GlyphMask;
use crate::path::{FillRule, LineSegment, PathBuilder};
use crate::scene::{
    DisplayCommand, GradientKind, GradientSpace, GradientStop, LayerFilter, LinearGradient,
};

fn max_channel_diff(a: &Image, b: &Image) -> (u8, usize) {
    assert_eq!(a.width, b.width);
    assert_eq!(a.height, b.height);
    let mut max_d = 0_u8;
    let mut diff_px = 0_usize;
    for (pa, pb) in a
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.pixels.as_chunks::<4>().0)
    {
        let d = pa
            .iter()
            .zip(pb)
            .map(|(x, y)| x.abs_diff(*y))
            .max()
            .unwrap_or(0);
        if d > 0 {
            diff_px += 1;
            max_d = max_d.max(d);
        }
    }
    (max_d, diff_px)
}

fn ground_truth_coverage(
    segments: &[LineSegment],
    fill_rule: FillRule,
    x: u32,
    y: u32,
    samples_per_axis: u32,
) -> f32 {
    let mut hits = 0_u32;
    let inv = 1.0 / exact_u32_to_f32(samples_per_axis);
    let xf = exact_u32_to_f32(x);
    let yf = exact_u32_to_f32(y);
    for sy in 0..samples_per_axis {
        let py = yf + (exact_u32_to_f32(sy) + 0.5) * inv;
        for sx in 0..samples_per_axis {
            let px = xf + (exact_u32_to_f32(sx) + 0.5) * inv;
            if sample_is_filled(px, py, segments, fill_rule) {
                hits += 1;
            }
        }
    }
    exact_u32_to_f32(hits) / exact_u32_to_f32(samples_per_axis * samples_per_axis)
}

fn make_triangle(p0: (f32, f32), p1: (f32, f32), p2: (f32, f32)) -> Result<Path, RasterError> {
    let mut b = PathBuilder::new();
    b.move_to(p0.0, p0.1)?;
    b.line_to(p1.0, p1.1)?;
    b.line_to(p2.0, p2.1)?;
    b.close();
    Ok(b.finish())
}

fn make_circle(cx: f32, cy: f32, r: f32) -> Result<Path, RasterError> {
    let k = 0.552_284_8 * r;
    let mut b = PathBuilder::new();
    b.move_to(cx + r, cy)?;
    b.cubic_to(cx + r, cy + k, cx + k, cy + r, cx, cy + r)?;
    b.cubic_to(cx - k, cy + r, cx - r, cy + k, cx - r, cy)?;
    b.cubic_to(cx - r, cy - k, cx - k, cy - r, cx, cy - r)?;
    b.cubic_to(cx + k, cy - r, cx + r, cy - k, cx + r, cy)?;
    b.close();
    Ok(b.finish())
}

fn mixed_tile_scene() -> Result<DisplayScene, RasterError> {
    let checker = Image::new(
        2,
        2,
        vec![
            255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 255, 255, 255, 0, 255,
        ],
    )?;
    let mask = Arc::new(GlyphMask {
        left: 0,
        top: 0,
        width: 4,
        height: 4,
        coverage: vec![
            0, 128, 255, 128, 128, 255, 255, 64, 255, 255, 128, 0, 64, 128, 0, 0,
        ],
    });
    DisplayScene::new(
        193,
        131,
        LinearColor::new(0.95, 0.96, 0.98, 1.0)?,
        vec![
            // Spans tile boundaries (64, 128).
            DisplayCommand::SolidRect {
                rect: Rect::new(50.2, 40.4, 145.7, 110.6)?,
                color: LinearColor::new(0.2, 0.4, 0.8, 0.65)?,
                clip: Some(Rect::new(55.25, 45.5, 140.75, 108.25)?),
            },
            DisplayCommand::SolidRect {
                rect: Rect::new(0.0, 0.0, 193.0, 18.0)?,
                color: LinearColor::new(0.1, 0.12, 0.16, 1.0)?,
                clip: None,
            },
            DisplayCommand::LinearGradientRect {
                rect: Rect::new(10.0, 50.0, 120.0, 125.0)?,
                gradient: LinearGradient {
                    x0: 10.0,
                    y0: 50.0,
                    x1: 120.0,
                    y1: 125.0,
                    start_color: LinearColor::new(1.0, 0.2, 0.1, 0.5)?,
                    end_color: LinearColor::new(0.1, 0.3, 1.0, 0.8)?,
                    start_pos: 0.0,
                    end_pos: 1.0,
                    interpolation: ColorSpace::Srgb,
                },
                clip: None,
            },
            DisplayCommand::Image {
                rect: Rect::new(58.0, 58.0, 90.0, 90.0)?,
                image: Arc::new(checker.clone()),
                opacity: 0.9,
                clip: None,
            },
            DisplayCommand::RepeatedImage {
                rect: Rect::new(118.0, 20.0, 180.0, 80.0)?,
                tile: Rect::new(118.0, 20.0, 130.0, 32.0)?,
                image: Arc::new(checker),
                opacity: 0.6,
                clip: Some(Rect::new(120.0, 24.0, 175.0, 76.0)?),
            },
            DisplayCommand::GlyphRun {
                glyphs: vec![
                    crate::scene::GlyphPlacement {
                        mask: Arc::clone(&mask),
                        x: 62.3,
                        y: 62.6,
                    },
                    crate::scene::GlyphPlacement {
                        mask,
                        x: 65.1,
                        y: 62.6,
                    },
                ],
                color: LinearColor::new(0.9, 0.8, 0.1, 0.85)?,
                clip: None,
            },
            DisplayCommand::BeginLayer,
            DisplayCommand::SolidRect {
                rect: Rect::new(52.0, 52.0, 138.0, 92.0)?,
                color: LinearColor::new(0.8, 0.1, 0.3, 0.7)?,
                clip: None,
            },
            DisplayCommand::EndLayer {
                opacity: 0.55,
                filter: LayerFilter::None,
            },
            DisplayCommand::BeginClipLayer,
            DisplayCommand::SolidRect {
                rect: Rect::new(20.0, 20.0, 160.0, 120.0)?,
                color: LinearColor::new(0.05, 0.7, 0.4, 0.5)?,
                clip: None,
            },
            DisplayCommand::EndClipLayer {
                path: make_triangle((30.0, 30.0), (150.0, 45.0), (85.0, 115.0))?,
                fill_rule: FillRule::NonZero,
                clip: None,
            },
        ],
    )
}

#[test]
fn f16_roundtrip_handles_specials_and_normals() {
    assert_eq!(f16_to_f32(f32_to_f16(0.0)), 0.0);
    assert!(f16_to_f32(f32_to_f16(-0.0)).is_sign_negative());
    assert_eq!(f16_to_f32(f32_to_f16(1.0)), 1.0);
    assert_eq!(f16_to_f32(f32_to_f16(0.5)), 0.5);
    assert_eq!(f16_to_f32(f32_to_f16(65504.0)), 65504.0);
    assert!(f16_to_f32(f32_to_f16(100_000.0)).is_infinite());
    assert!(f16_to_f32(f32_to_f16(f32::NAN)).is_nan());
    // Round-trip error across [0, 1] stays well below half of 1/255 in linear space.
    let mut max_err = 0.0_f32;
    for i in 0..=1024 {
        let v = exact_u32_to_f32(i) / 1024.0;
        let rt = f16_to_f32(f32_to_f16(v));
        max_err = max_err.max((rt - v).abs());
    }
    assert!(max_err <= 0.000_5, "unexpected f16 error {max_err}");
}

#[test]
fn fast_matches_oracle_within_1_lsb_across_formats_and_tiles() -> Result<(), RasterError> {
    let scene = mixed_tile_scene()?;
    let oracle = CpuRasterizer::new().rasterize(&scene)?;
    for format in [
        PixelFormat::RgbaF32,
        PixelFormat::RgbaF16,
        PixelFormat::Rgba8,
    ] {
        let fast = FastCpuRasterizer::with_options(FastRasterOptions {
            tile_size: 64,
            threads: 4,
            format,
            simd: SimdBackend::detect(),
            analytic_aa: false,
        });
        let img = fast.rasterize(&scene)?;
        let (max_d, _) = max_channel_diff(&oracle, &img);
        assert!(
            max_d <= 1,
            "direct rasterize format={} exceeded 1 LSB: max_d={max_d}",
            format.name()
        );
        let compact = fast.rasterize_compact(&scene)?;
        assert_eq!(
            compact.byte_len(),
            (scene.width as usize) * (scene.height as usize) * format.bytes_per_pixel()
        );
        let compact_img = compact.to_rgba8_image()?;
        let (compact_d, _) = max_channel_diff(&oracle, &compact_img);
        let allowed = if matches!(format, PixelFormat::Rgba8) {
            2
        } else {
            1
        };
        assert!(
            compact_d <= allowed,
            "compact format={} exceeded {allowed} LSB: max_d={compact_d}",
            format.name()
        );
    }
    Ok(())
}

#[test]
fn fast_is_byte_identical_across_threads_and_simd_backends() -> Result<(), RasterError> {
    let scene = mixed_tile_scene()?;
    let base = FastCpuRasterizer::with_options(FastRasterOptions {
        tile_size: 64,
        threads: 1,
        format: PixelFormat::RgbaF16,
        simd: SimdBackend::Scalar,
        analytic_aa: true,
    })
    .rasterize(&scene)?;
    for threads in [1, 2, 4, 8] {
        for simd in [SimdBackend::Scalar, SimdBackend::detect()] {
            let candidate = FastCpuRasterizer::with_options(FastRasterOptions {
                tile_size: 64,
                threads,
                format: PixelFormat::RgbaF16,
                simd,
                analytic_aa: true,
            })
            .rasterize(&scene)?;
            assert_eq!(
                base.pixels,
                candidate.pixels,
                "mismatch for threads={threads} simd={}",
                simd.name()
            );
        }
    }
    Ok(())
}

#[test]
fn analytic_aa_is_strictly_closer_to_exact_than_8x8_oracle() -> Result<(), RasterError> {
    let shapes = [
        (
            "triangle",
            make_triangle((2.3, 1.7), (29.8, 7.2), (11.4, 28.9))?,
        ),
        ("circle", make_circle(16.25, 16.75, 12.35)?),
    ];
    for (name, path) in shapes {
        let segs = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
        let mut analytic_cov = vec![0.0_f32; 32 * 32];
        let mut scratch = AnalyticScratch::default();
        visit_analytic_rows(
            &FixedPath::flatten(&path, REFERENCE_FLATTEN_TOLERANCE)?,
            FillRule::NonZero,
            None,
            32,
            32,
            None,
            &mut scratch,
            |y, x0, cov| {
                for (i, &c) in cov.iter().enumerate() {
                    analytic_cov[(y as usize) * 32 + (x0 as usize) + i] = c;
                }
                Ok(())
            },
        )?;
        let mut oracle_cov = vec![0.0_f32; 32 * 32];
        visit_path_coverage(&segs, FillRule::NonZero, None, 32, 32, None, |x, y, c| {
            oracle_cov[(y as usize) * 32 + (x as usize)] = c;
            Ok(())
        })?;

        let mut analytic_sq = 0.0_f64;
        let mut oracle_sq = 0.0_f64;
        let mut analytic_max = 0.0_f32;
        let mut oracle_max = 0.0_f32;
        for y in 0..32_u32 {
            for x in 0..32_u32 {
                let idx = (y as usize) * 32 + (x as usize);
                let truth = ground_truth_coverage(&segs, FillRule::NonZero, x, y, 64);
                // Interior and exterior must match exactly.
                if ((truth - 0.0).abs() == 0.0 || (truth - 1.0).abs() == 0.0)
                    && (oracle_cov[idx] - truth).abs() == 0.0
                {
                    assert!(
                        (analytic_cov[idx] - truth).abs() < 1e-4,
                        "{name} ({x},{y}): analytic={} truth={truth}",
                        analytic_cov[idx]
                    );
                }
                let ea = (analytic_cov[idx] - truth).abs();
                let eo = (oracle_cov[idx] - truth).abs();
                analytic_max = analytic_max.max(ea);
                oracle_max = oracle_max.max(eo);
                analytic_sq += f64::from(ea) * f64::from(ea);
                oracle_sq += f64::from(eo) * f64::from(eo);
            }
        }
        assert!(
            analytic_sq < oracle_sq && analytic_max < oracle_max,
            "{name}: analytic rmse={} max={analytic_max} vs oracle rmse={} max={oracle_max}",
            (analytic_sq / 1024.0).sqrt(),
            (oracle_sq / 1024.0).sqrt()
        );
    }
    Ok(())
}

#[test]
fn analytic_handles_even_odd_fractional_clip_and_alpha_mask() -> Result<(), RasterError> {
    let mut b = PathBuilder::new();
    // Outer square CW and inner square CW: winding 2 in center -> hollow under EvenOdd.
    b.move_to(10.0, 10.0)?;
    b.line_to(80.0, 10.0)?;
    b.line_to(80.0, 80.0)?;
    b.line_to(10.0, 80.0)?;
    b.close();
    b.move_to(25.0, 25.0)?;
    b.line_to(65.0, 25.0)?;
    b.line_to(65.0, 65.0)?;
    b.line_to(25.0, 65.0)?;
    b.close();
    let ring = b.finish();

    let scene = DisplayScene::new(
        100,
        100,
        LinearColor::WHITE,
        vec![
            DisplayCommand::FillPath {
                path: ring,
                fill_rule: FillRule::EvenOdd,
                color: LinearColor::new(0.8, 0.1, 0.1, 1.0)?,
                clip: Some(Rect::new(12.25, 14.5, 78.75, 76.25)?),
            },
            DisplayCommand::FillGradient {
                path: make_triangle((5.0, 70.0), (95.0, 75.0), (50.0, 98.0))?,
                fill_rule: FillRule::NonZero,
                kind: GradientKind::Linear {
                    x0: 5.0,
                    y0: 70.0,
                    x1: 95.0,
                    y1: 98.0,
                },
                stops: vec![
                    GradientStop {
                        offset: 0.0,
                        color: LinearColor::new(1.0, 0.0, 0.0, 1.0)?,
                    },
                    GradientStop {
                        offset: 1.0,
                        color: LinearColor::new(0.0, 0.0, 1.0, 1.0)?,
                    },
                ],
                repeating: false,
                space: GradientSpace::Srgb,
                clip: None,
            },
            DisplayCommand::BeginAlphaMask,
            DisplayCommand::SolidRect {
                rect: Rect::new(0.0, 0.0, 50.0, 100.0)?,
                color: LinearColor::WHITE,
                clip: None,
            },
            DisplayCommand::EndAlphaMask,
        ],
    )?;
    let oracle = CpuRasterizer::new().rasterize(&scene)?;
    let fast = FastCpuRasterizer::with_options(FastRasterOptions {
        tile_size: 32,
        threads: 4,
        format: PixelFormat::RgbaF16,
        simd: SimdBackend::detect(),
        analytic_aa: true,
    })
    .rasterize(&scene)?;
    // Right half (outside alpha mask) must be completely erased in every tile.
    assert_eq!(fast.pixel(80, 50), Some([0, 0, 0, 0]));
    // Center hole stays white in the masked left half.
    assert_eq!(fast.pixel(40, 40), Some([255, 255, 255, 255]));
    // Every pixel outside the triangle's diagonal edge (y < 70) must be within 1 LSB.
    let mut non_edge_max = 0_u8;
    let mut edge_max = 0_u8;
    for y in 0..100_u32 {
        for x in 0..100_u32 {
            let po = oracle.pixel(x, y).unwrap_or([0; 4]);
            let pf = fast.pixel(x, y).unwrap_or([0; 4]);
            let d = po
                .iter()
                .zip(pf)
                .map(|(a, b)| a.abs_diff(b))
                .max()
                .unwrap_or(0);
            if y < 69 {
                non_edge_max = non_edge_max.max(d);
            } else {
                edge_max = edge_max.max(d);
            }
        }
    }
    assert!(
        non_edge_max <= 1,
        "axis-aligned ring + fractional clip exceeded 1 LSB: {non_edge_max}"
    );
    assert!(edge_max <= 10, "diagonal edge diff unexpected: {edge_max}");
    Ok(())
}

#[test]
fn cross_tile_blur_and_backdrop_filter_match_oracle_exactly() -> Result<(), RasterError> {
    let scene = DisplayScene::new(
        96,
        96,
        LinearColor::WHITE,
        vec![
            DisplayCommand::BeginLayer,
            DisplayCommand::SolidRect {
                rect: Rect::new(20.0, 20.0, 76.0, 76.0)?,
                color: LinearColor::new(0.1, 0.5, 0.9, 1.0)?,
                clip: None,
            },
            DisplayCommand::EndLayer {
                opacity: 0.8,
                filter: LayerFilter::Blur { radius: 4.0 },
            },
            DisplayCommand::BackdropFilter {
                rect: Rect::new(16.0, 16.0, 80.0, 80.0)?,
                mask: None,
                filters: vec![LayerFilter::Blur { radius: 2.0 }],
                clip: None,
            },
        ],
    )?;
    let oracle = CpuRasterizer::new().rasterize(&scene)?;
    for analytic_aa in [false, true] {
        let fast = FastCpuRasterizer::with_options(FastRasterOptions {
            analytic_aa,
            ..FastRasterOptions::default()
        })
        .rasterize(&scene)?;
        assert_eq!(oracle.pixels, fast.pixels, "analytic_aa={analytic_aa}");
    }
    Ok(())
}

/// An effect in one corner must not change how an edge elsewhere is anti-aliased,
/// or a partial repaint without the effect would not match the frame around it.
#[test]
fn a_blur_elsewhere_leaves_other_edges_unchanged() -> Result<(), RasterError> {
    let mut circle = Path::builder();
    circle.move_to(60.3, 40.0)?;
    circle.cubic_to(60.3, 51.0, 51.4, 60.2, 40.1, 60.2)?;
    circle.cubic_to(28.8, 60.2, 20.0, 51.0, 20.0, 40.0)?;
    circle.cubic_to(20.0, 28.8, 28.8, 20.1, 40.1, 20.1)?;
    circle.cubic_to(51.4, 20.1, 60.3, 28.8, 60.3, 40.0)?;
    circle.close();
    let edge = DisplayCommand::FillPath {
        path: circle.finish(),
        fill_rule: FillRule::NonZero,
        color: LinearColor::new(0.05, 0.1, 0.4, 1.0)?,
        clip: None,
    };
    let blurred = [
        DisplayCommand::BeginLayer,
        DisplayCommand::SolidRect {
            rect: Rect::new(150.0, 150.0, 170.0, 170.0)?,
            color: LinearColor::BLACK,
            clip: None,
        },
        DisplayCommand::EndLayer {
            opacity: 1.0,
            filter: LayerFilter::Blur { radius: 4.0 },
        },
    ];
    let plain = DisplayScene::new(192, 192, LinearColor::WHITE, vec![edge.clone()])?;
    let mut commands = vec![edge];
    commands.extend(blurred);
    let with_blur = DisplayScene::new(192, 192, LinearColor::WHITE, commands)?;
    let raster = FastCpuRasterizer::new();
    let (plain, with_blur) = (raster.rasterize(&plain)?, raster.rasterize(&with_blur)?);
    for y in 0..96 {
        for x in 0..96 {
            assert_eq!(plain.pixel(x, y), with_blur.pixel(x, y), "at {x},{y}");
        }
    }
    assert_ne!(with_blur.pixel(160, 160), plain.pixel(160, 160));
    Ok(())
}

/// Moving a scene by whole pixels, or cutting it into other tiles, must not change
/// one pixel: damage repaints, sprites, and compositor tiles are all built on it.
#[test]
fn coverage_is_invariant_under_whole_pixel_moves_and_tile_cuts() -> Result<(), RasterError> {
    let draw = |dx: f32, dy: f32, tile_size: u32| -> Result<Image, RasterError> {
        let mut commands = Vec::new();
        // Exact binary fractions, so that the move itself does not round.
        for i in 0..24_u8 {
            let i = f32::from(i);
            let (x, y) = (40.0 + i * 5.296_875 + dx, 44.0 + i * 3.671_875 + dy);
            let radius = 6.0 + i * 0.796_875;
            commands.push(DisplayCommand::FillPath {
                path: make_circle(x, y, radius)?,
                fill_rule: FillRule::NonZero,
                color: LinearColor::new(0.9 - i * 0.03, 0.1 + i * 0.02, 0.3, 0.7)?,
                clip: (i > 12.0).then_some(Rect::new(
                    60.25 + dx,
                    50.5 + dy,
                    170.75 + dx,
                    150.125 + dy,
                )?),
            });
            commands.push(DisplayCommand::FillPath {
                path: make_triangle((x, y), (x + 31.28125, y + 7.40625), (x - 9.5, y + 40.09375))?,
                fill_rule: FillRule::EvenOdd,
                color: LinearColor::new(0.1, 0.2 + i * 0.03, 0.8, 0.4)?,
                clip: None,
            });
        }
        let scene = DisplayScene::new(512, 512, LinearColor::WHITE, commands)?;
        FastCpuRasterizer::with_options(FastRasterOptions {
            tile_size,
            ..FastRasterOptions::default()
        })
        .rasterize(&scene)
    };
    let base = draw(0.0, 0.0, 64)?;
    for (dx, dy, tile_size) in [
        (0, 0, 16),
        (0, 0, 61),
        (0, 0, 512),
        (1, 0, 64),
        (173, 211, 64),
        (255, 3, 37),
    ] {
        let moved = draw(exact_u32_to_f32(dx), exact_u32_to_f32(dy), tile_size)?;
        for y in 0..240 {
            for x in 0..240 {
                assert_eq!(
                    base.pixel(x, y),
                    moved.pixel(x + dx, y + dy),
                    "at {x},{y} moved by {dx},{dy} with {tile_size} px tiles"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn sprite_surface_quantizes_to_the_rasterized_image() -> Result<(), RasterError> {
    let scene = mixed_tile_scene()?;
    let raster = FastCpuRasterizer::new();
    let sprite = raster.rasterize_sprite_surface(&scene)?;
    assert_eq!(sprite.rgba, raster.rasterize(&scene)?.pixels);
    assert_eq!(sprite.srgb.len() * 4, sprite.rgba.len());
    Ok(())
}

#[test]
fn fast_rejects_invalid_tile_size() -> Result<(), RasterError> {
    let scene = DisplayScene::new(16, 16, LinearColor::WHITE, vec![])?;
    let bad = FastCpuRasterizer::with_options(FastRasterOptions {
        tile_size: 8,
        ..FastRasterOptions::default()
    });
    assert!(bad.rasterize(&scene).is_err());
    Ok(())
}
