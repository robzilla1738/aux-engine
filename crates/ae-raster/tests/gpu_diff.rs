//! Comprehensive R20a differential harness: randomized scenes covering every
//! `DisplayCommand` variant, nested layers, filters, repeating/clamped gradients,
//! glyph atlas growth/reuse, `>64` rect batches, masked backdrop filters, empty
//! layers, and §8.2.4.5 plain strips-to-GPU render pass vs compute strips.

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::sync::Arc;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use ae_gpu::{Extent3d, PixelFormat, TextureUsage};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use ae_raster::{
    AffineTransform, ColorSpace, CpuRasterizer, DisplayCommand, DisplayScene, FillRule, GlyphMask,
    GlyphPlacement, GradientKind, GradientSpace, GradientStop, HybridRasterizer, Image,
    LayerFilter, LineGeometry, LinePosition, LineSet, LineSpan, LineStroke, LineStyle, LinearColor,
    LinearGradient, Path, RasterError, Rect,
};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
struct Rng(u64);

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn unit(&mut self) -> f32 {
        #[allow(clippy::cast_precision_loss)]
        let v = ((self.next_u64() >> 40) as f32) / ((1_u32 << 24) as f32);
        v
    }

    fn range_f(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.unit()
    }

    fn range_u(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }

    fn color(&mut self, alpha_lo: f32) -> Result<LinearColor, RasterError> {
        LinearColor::new(
            self.unit(),
            self.unit(),
            self.unit(),
            self.range_f(alpha_lo, 1.0),
        )
    }

    fn rect(&mut self, max_dim: f32) -> Result<Rect, RasterError> {
        let x0 = self.range_f(0.0, max_dim - 2.0);
        let y0 = self.range_f(0.0, max_dim - 2.0);
        let x1 = self.range_f(x0 + 1.0, max_dim);
        let y1 = self.range_f(y0 + 1.0, max_dim);
        Rect::new(x0, y0, x1, y1)
    }

    fn curve_path(&mut self, max_dim: f32) -> Result<Path, RasterError> {
        let mut b = Path::builder();
        let x0 = self.range_f(1.0, max_dim - 1.0);
        let y0 = self.range_f(1.0, max_dim - 1.0);
        b.move_to(x0, y0)?;
        for _ in 0..3 {
            let cx = self.range_f(1.0, max_dim - 1.0);
            let cy = self.range_f(1.0, max_dim - 1.0);
            let x = self.range_f(1.0, max_dim - 1.0);
            let y = self.range_f(1.0, max_dim - 1.0);
            b.quad_to(cx, cy, x, y)?;
        }
        b.close();
        Ok(b.finish())
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn assert_within_one_lsb(cpu: &Image, gpu: &Image, label: &str) {
    assert_eq!(cpu.width, gpu.width, "{label} width");
    assert_eq!(cpu.height, gpu.height, "{label} height");
    let mut max_d = 0_u8;
    let mut sample = String::new();
    for (idx, (&c, &g)) in cpu.pixels.iter().zip(&gpu.pixels).enumerate() {
        let d = c.abs_diff(g);
        if d > max_d {
            max_d = d;
            if d > 1 {
                let px = idx / 4;
                let ch = idx % 4;
                let x = px % (cpu.width as usize);
                let y = px / (cpu.width as usize);
                sample = format!("({x},{y}) ch={ch} cpu={c} gpu={g}");
            }
        }
    }
    assert!(max_d <= 1, "{label}: max_delta={max_d} LSB > 1 at {sample}");
}

// Straight RGB on pixels whose quantized alpha is 0 is invisible and can
// diverge sharply due to tiny positive alpha values (e.g., `cpu/filter.rs`
// sliding-window box blur leaves ~1e-8 cancellation residue that `to_straight()`
// amplifies on empty rows/columns, and both backends legitimately produce
// `0 < a < 0.5/255` near soft blur tails). Enforce strict `<= 1 LSB` on alpha
// everywhere and on all 4 channels for every pixel with non-zero alpha.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn assert_visible_within_one_lsb(cpu: &Image, gpu: &Image, label: &str) {
    assert_eq!(cpu.width, gpu.width, "{label} width");
    assert_eq!(cpu.height, gpu.height, "{label} height");
    let width = cpu.width as usize;
    let pixel_count = width * (cpu.height as usize);
    for px in 0..pixel_count {
        let off = px * 4;
        let cp = &cpu.pixels[off..off + 4];
        let gp = &gpu.pixels[off..off + 4];
        let x = px % width;
        let y = px / width;
        assert!(
            cp[3].abs_diff(gp[3]) <= 1,
            "{label}: alpha delta > 1 at ({x},{y}) cpu={cp:?} gpu={gp:?}"
        );
        if cp[3] == 0 && gp[3] == 0 {
            continue;
        }
        for ch in 0..4 {
            assert!(
                cp[ch].abs_diff(gp[ch]) <= 1,
                "{label}: max_delta > 1 at ({x},{y}) ch={ch} cpu={cp:?} gpu={gp:?}"
            );
        }
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[allow(clippy::too_many_lines)]
#[test]
fn gpu_randomized_differential_all_features_within_one_lsb() -> Result<(), RasterError> {
    let mut rng = Rng(0x2026_1222_820A_0001);
    let cpu = CpuRasterizer::new();
    let gpu = HybridRasterizer::new()?;
    let mut retained = gpu.create_target(32, 32)?;

    let glyph_a = Arc::new(GlyphMask {
        left: -1,
        top: -2,
        width: 5,
        height: 5,
        coverage: (0..25_u8).map(|i| i.saturating_mul(10)).collect(),
    });
    let glyph_b = Arc::new(GlyphMask {
        left: 0,
        top: 0,
        width: 3,
        height: 4,
        coverage: vec![0, 200, 50, 255, 255, 100, 128, 255, 64, 16, 80, 0],
    });
    let img = Arc::new(Image::new(
        3,
        2,
        vec![
            240, 20, 40, 255, 10, 220, 60, 180, 20, 80, 250, 255, 250, 240, 10, 120, 140, 10, 210,
            255, 100, 100, 100, 0,
        ],
    )?);

    for case in 0..40_usize {
        let bg = if case % 2 == 0 {
            LinearColor::WHITE
        } else {
            LinearColor::TRANSPARENT
        };
        let mut cmds = Vec::new();
        for _ in 0..6 {
            let clip = (rng.range_u(2) == 0).then(|| rng.rect(32.0)).transpose()?;
            match rng.range_u(8) {
                0 => cmds.push(DisplayCommand::SolidRect {
                    rect: rng.rect(32.0)?,
                    color: rng.color(0.2)?,
                    clip,
                }),
                1 => {
                    let r = rng.rect(32.0)?;
                    cmds.push(DisplayCommand::LinearGradientRect {
                        rect: r,
                        gradient: LinearGradient {
                            x0: r.x0,
                            y0: r.y0,
                            x1: r.x1 + 1.0,
                            y1: r.y1,
                            start_color: rng.color(0.2)?,
                            end_color: rng.color(0.2)?,
                            start_pos: 0.0,
                            end_pos: 1.0,
                            interpolation: if rng.range_u(2) == 0 {
                                ColorSpace::Srgb
                            } else {
                                ColorSpace::LinearSrgb
                            },
                        },
                        clip,
                    });
                }
                2 => cmds.push(DisplayCommand::FillPath {
                    path: rng.curve_path(32.0)?,
                    fill_rule: if rng.range_u(2) == 0 {
                        FillRule::NonZero
                    } else {
                        FillRule::EvenOdd
                    },
                    color: rng.color(0.2)?,
                    clip,
                }),
                3 => {
                    let kind = match rng.range_u(3) {
                        0 => GradientKind::Linear {
                            x0: rng.range_f(0.0, 20.0),
                            y0: rng.range_f(0.0, 20.0),
                            x1: rng.range_f(21.0, 32.0),
                            y1: rng.range_f(21.0, 32.0),
                        },
                        1 => GradientKind::Radial {
                            cx: rng.range_f(4.0, 28.0),
                            cy: rng.range_f(4.0, 28.0),
                            rx: rng.range_f(2.0, 14.0),
                            ry: rng.range_f(2.0, 14.0),
                        },
                        _ => GradientKind::Conic {
                            cx: rng.range_f(4.0, 28.0),
                            cy: rng.range_f(4.0, 28.0),
                            angle_rad: rng.range_f(0.0, core::f32::consts::TAU),
                        },
                    };
                    let space = match rng.range_u(3) {
                        0 => GradientSpace::Srgb,
                        1 => GradientSpace::LinearSrgb,
                        _ => GradientSpace::Oklab,
                    };
                    let stops = if rng.range_u(4) == 0 {
                        vec![GradientStop {
                            offset: 0.4,
                            color: rng.color(0.3)?,
                        }]
                    } else {
                        vec![
                            GradientStop {
                                offset: 0.1,
                                color: rng.color(0.3)?,
                            },
                            GradientStop {
                                offset: 0.5,
                                color: rng.color(0.3)?,
                            },
                            GradientStop {
                                offset: 0.9,
                                color: rng.color(0.3)?,
                            },
                        ]
                    };
                    cmds.push(DisplayCommand::FillGradient {
                        path: rng.curve_path(32.0)?,
                        fill_rule: FillRule::NonZero,
                        kind,
                        stops,
                        repeating: rng.range_u(2) == 0,
                        space,
                        clip,
                    });
                }
                4 => cmds.push(DisplayCommand::GlyphRun {
                    glyphs: vec![
                        GlyphPlacement {
                            mask: Arc::clone(&glyph_a),
                            x: rng.range_f(2.0, 26.0),
                            y: rng.range_f(2.0, 26.0),
                        },
                        GlyphPlacement {
                            mask: Arc::clone(&glyph_b),
                            x: rng.range_f(2.0, 26.0),
                            y: rng.range_f(2.0, 26.0),
                        },
                    ],
                    color: rng.color(0.3)?,
                    clip,
                }),
                5 => cmds.push(DisplayCommand::RepeatedImage {
                    rect: rng.rect(32.0)?,
                    tile: Rect::new(0.0, 0.0, 7.0, 5.0)?,
                    image: Arc::clone(&img),
                    opacity: rng.range_f(0.1, 1.0),
                    clip,
                }),
                6 => cmds.push(DisplayCommand::BackdropFilter {
                    rect: rng.rect(32.0)?,
                    mask: (rng.range_u(2) == 0)
                        .then(|| rng.curve_path(32.0))
                        .transpose()?,
                    filters: vec![
                        LayerFilter::Blur { radius: 1.0 },
                        LayerFilter::Invert { amount: 0.7 },
                    ],
                    clip,
                }),
                _ => {
                    cmds.push(DisplayCommand::BeginLayer);
                    cmds.push(DisplayCommand::SolidRect {
                        rect: rng.rect(32.0)?,
                        color: rng.color(0.2)?,
                        clip,
                    });
                    cmds.push(DisplayCommand::BeginClipLayer);
                    cmds.push(DisplayCommand::Image {
                        rect: rng.rect(32.0)?,
                        image: Arc::clone(&img),
                        opacity: rng.range_f(0.2, 1.0),
                        clip: None,
                    });
                    cmds.push(DisplayCommand::EndClipLayer {
                        path: rng.curve_path(32.0)?,
                        fill_rule: FillRule::NonZero,
                        clip: None,
                    });
                    cmds.push(DisplayCommand::EndLayer {
                        opacity: rng.range_f(0.2, 1.0),
                        filter: LayerFilter::Sepia { amount: 0.6 },
                    });
                }
            }
        }
        let scene = DisplayScene::new(32, 32, bg, cmds)?;
        let cpu_img = cpu.rasterize(&scene)?;
        gpu.rasterize_to_target(&scene, &mut retained)?;
        let gpu_img = gpu.readback_target(&retained)?;
        assert_visible_within_one_lsb(&cpu_img, &gpu_img, &format!("random_case_{case}"));
    }
    Ok(())
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn gpu_handles_large_rect_batch_empty_layers_and_mismatched_target() -> Result<(), RasterError> {
    let gpu = HybridRasterizer::new()?;
    let cpu = CpuRasterizer::new();

    // > 64 overlapping rects forcing multiple flush_rects batches.
    let mut cmds = Vec::new();
    for i in 0..80_u16 {
        let f = f32::from(i);
        let x0 = (f * 0.25).min(24.0);
        let y0 = (f * 0.2).min(24.0);
        cmds.push(DisplayCommand::SolidRect {
            rect: Rect::new(x0, y0, x0 + 6.0, y0 + 6.0)?,
            color: LinearColor::new(f32::from(i % 5) * 0.2, 0.3, 0.7, 0.15)?,
            clip: None,
        });
    }
    // Empty opacity layer + empty alpha mask layer (tests src_w=src_h=0 sentinel).
    cmds.push(DisplayCommand::BeginLayer);
    cmds.push(DisplayCommand::EndLayer {
        opacity: 0.5,
        filter: LayerFilter::Blur { radius: 2.0 },
    });
    cmds.push(DisplayCommand::BeginAlphaMask);
    cmds.push(DisplayCommand::EndAlphaMask);

    let scene = DisplayScene::new(32, 32, LinearColor::WHITE, cmds)?;
    let cpu_img = cpu.rasterize(&scene)?;
    let gpu_img = gpu.rasterize(&scene)?;
    assert_within_one_lsb(&cpu_img, &gpu_img, "large_batch_and_empty_layers");

    let mut wrong_target = gpu.create_target(16, 16)?;
    assert!(gpu.rasterize_to_target(&scene, &mut wrong_target).is_err());
    Ok(())
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn gpu_plain_strips_render_pass_matches_compute_strips_and_cpu() -> Result<(), RasterError> {
    let mut donut = Path::builder();
    donut.move_to(64.0, 8.0)?;
    donut.cubic_to(120.0, 8.0, 120.0, 120.0, 64.0, 120.0)?;
    donut.cubic_to(8.0, 120.0, 8.0, 8.0, 64.0, 8.0)?;
    donut.close();
    donut.move_to(64.0, 32.0)?;
    donut.cubic_to(96.0, 32.0, 96.0, 96.0, 64.0, 96.0)?;
    donut.cubic_to(32.0, 96.0, 32.0, 32.0, 64.0, 32.0)?;
    donut.close();
    let scene = DisplayScene::new(
        128,
        128,
        LinearColor::WHITE,
        vec![DisplayCommand::FillPath {
            path: donut.finish(),
            fill_rule: FillRule::EvenOdd,
            color: LinearColor::new(0.1, 0.4, 0.85, 0.75)?,
            clip: Some(Rect::new(4.25, 4.5, 123.75, 123.25)?),
        }],
    )?;
    let cpu = CpuRasterizer::new().rasterize(&scene)?;
    let hybrid = HybridRasterizer::new()?;

    let mut retained = hybrid.create_target(scene.width, scene.height)?;
    hybrid.rasterize_to_target(&scene, &mut retained)?;
    let gpu_compute = hybrid.readback_target(&retained)?;
    assert_within_one_lsb(&cpu, &gpu_compute, "compute_strips");

    let mut tex = hybrid
        .device()
        .create_texture(
            Extent3d::new(scene.width, scene.height, 1),
            PixelFormat::Rgba32Float,
            TextureUsage::RENDER_TARGET
                .union(TextureUsage::COPY_SRC)
                .union(TextureUsage::COPY_DST),
        )
        .map_err(RasterError::Gpu)?;
    hybrid.rasterize_strips_render_pass(&scene, &mut tex)?;
    let raw = hybrid
        .device()
        .read_texture(&tex)
        .map_err(RasterError::Gpu)?;
    let mut pixels = Vec::with_capacity((scene.width as usize) * (scene.height as usize) * 4);
    for chunk in raw.as_chunks::<16>().0 {
        let red = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let green = f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        let blue = f32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]);
        let alpha =
            f32::from_le_bytes([chunk[12], chunk[13], chunk[14], chunk[15]]).clamp(0.0, 1.0);
        let straight = if alpha <= 0.0 {
            [0.0, 0.0, 0.0]
        } else {
            [red / alpha, green / alpha, blue / alpha]
        };
        for channel in [straight[0], straight[1], straight[2], alpha] {
            pixels.push(ae_raster::color::quantize_u8(channel.clamp(0.0, 1.0)));
        }
    }
    let gpu_rp = Image::new(scene.width, scene.height, pixels)?;
    assert_within_one_lsb(&cpu, &gpu_rp, "render_pass_strips");
    Ok(())
}

/// The rectangles and paths one decoration line command stands for, one command
/// each.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn expanded(
    scene: &DisplayScene,
    lines: &LineSet,
    span: &LineSpan,
) -> Result<DisplayScene, RasterError> {
    let mut commands = Vec::new();
    lines.draw(span, None, scene.bounds(), |geometry, paints| {
        for paint in paints {
            for _ in 0..paint.count {
                match geometry {
                    LineGeometry::Rects(rects) => {
                        commands.extend(rects.iter().map(|&rect| DisplayCommand::SolidRect {
                            rect,
                            color: paint.color,
                            clip: None,
                        }));
                    }
                    LineGeometry::Paths(paths) => {
                        commands.extend(paths.iter().map(|path| DisplayCommand::FillPath {
                            path: path.clone(),
                            fill_rule: FillRule::NonZero,
                            color: paint.color,
                            clip: None,
                        }));
                    }
                }
            }
        }
        Ok::<(), RasterError>(())
    })?;
    DisplayScene::new(scene.width, scene.height, scene.background, commands)
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn gpu_decoration_lines_match_their_expansion_and_the_cpu() -> Result<(), RasterError> {
    let gpu = HybridRasterizer::new()?;
    let cpu = CpuRasterizer::new();
    let opaque = LinearColor::new(0.8, 0.1, 0.1, 1.0)?;
    let veil = LinearColor::new(0.1, 0.3, 0.9, 0.4)?;
    let upright = AffineTransform::IDENTITY;
    let turned = AffineTransform {
        a: 0.96,
        b: 0.28,
        c: -0.28,
        d: 0.96,
        e: 6.0,
        f: -12.0,
    };
    for style in [
        LineStyle::Solid,
        LineStyle::Double,
        LineStyle::Dotted,
        LineStyle::Dashed,
        LineStyle::Wavy,
    ] {
        let line = |position, color| LineStroke {
            position: LinePosition::At(position),
            thickness: 3.0,
            style,
            color,
            above: false,
        };
        let lines = std::sync::Arc::new(LineSet::new([
            line(2.0, veil),
            line(2.0, opaque),
            line(2.0, veil),
            line(2.0, veil),
            line(-12.0, opaque),
        ])?);
        for (transform, vertical) in [(upright, false), (turned, false), (upright, true)] {
            let span = LineSpan {
                x0: 3.5,
                x1: 90.25,
                origin: 40.0,
                transform,
                vertical,
                offset: (0.0, 0.0),
            };
            let command = DisplayCommand::TextLines {
                lines: std::sync::Arc::clone(&lines),
                span,
                clip: None,
            };
            let scene = DisplayScene::new(96, 96, LinearColor::WHITE, vec![command])?;
            let apart = expanded(&scene, &lines, &span)?;
            let label = format!("{style:?} {transform:?} vertical {vertical}");
            let cpu_image = cpu.rasterize(&scene)?;
            assert_eq!(cpu_image, cpu.rasterize(&apart)?, "{label}: CPU");
            let gpu_image = gpu.rasterize(&scene)?;
            assert_eq!(gpu_image, gpu.rasterize(&apart)?, "{label}: GPU");
            assert_eq!(cpu_image, gpu_image, "{label}: CPU against GPU");
        }
    }
    Ok(())
}
