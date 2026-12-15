//! Vector icon and pill rasterization for the native browser chrome using
//! [`ae_raster::CpuRasterizer`].
//!
//! All icons are designed on a clean 16x16 logical grid and transformed by
//! `dpr` so every button, tab close mark, lock indicator, spinner, and rounded
//! scrollbar thumb renders with crisp anti-aliasing at both 1x and 2x Retina.

use ae_raster::{
    AffineTransform, CpuRasterizer, DisplayCommand, DisplayScene, FillRule, Image, LinearColor,
    Path, PathBuilder, PathCommand, RasterError,
};

/// Icon geometry kind drawn onto the chrome buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    /// Left navigation arrow.
    Back,
    /// Right navigation arrow.
    Forward,
    /// Circular reload arrow.
    Reload,
    /// Stop loading cross.
    Stop,
    /// New tab plus.
    Plus,
    /// Tab / find close cross.
    Close,
    /// Padlock (HTTPS).
    Lock,
    /// Info / insecure / local badge.
    Info,
    /// Magnifying glass (Find / Search).
    Search,
    /// Up chevron.
    ChevronUp,
    /// Down chevron.
    ChevronDown,
    /// Left chevron.
    ChevronLeft,
    /// Right chevron.
    ChevronRight,
    /// Minimal geometric Aux Engine emblem.
    AuxMark,
}

/// Geometry and color for drawing a circular loading arc.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpinnerArc {
    /// Center X in device pixels.
    pub cx: f32,
    /// Center Y in device pixels.
    pub cy: f32,
    /// Midline radius in device pixels.
    pub radius: f32,
    /// Stroke thickness in device pixels.
    pub thickness: f32,
    /// Start angle in radians.
    pub start_rad: f32,
    /// Angular sweep in radians.
    pub sweep_rad: f32,
    /// sRGB color `[r, g, b, a]`.
    pub color: [u8; 4],
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn f32_to_u32_clamped(val: f32, min: u32, max: u32) -> u32 {
    if !val.is_finite() || val <= 0.0 {
        return min;
    }
    (val.ceil() as u32).clamp(min, max)
}

#[allow(clippy::cast_possible_truncation)]
fn f32_to_i32(val: f32) -> i32 {
    if !val.is_finite() {
        return 0;
    }
    val.round().clamp(-1_000_000.0, 1_000_000.0) as i32
}

#[allow(clippy::cast_precision_loss)]
const fn usize_to_f32(val: usize) -> f32 {
    val as f32
}

/// Converts an sRGB `[r, g, b, a]` color to [`LinearColor`].
#[must_use]
pub fn srgb_to_linear(rgba: [u8; 4]) -> LinearColor {
    let to_lin = |c: u8| -> f32 {
        let s = f32::from(c) / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    LinearColor {
        r: to_lin(rgba[0]),
        g: to_lin(rgba[1]),
        b: to_lin(rgba[2]),
        a: f32::from(rgba[3]) / 255.0,
    }
}

/// Blends an antialiased `Path` (defined in a 16x16 logical box) onto `target`
/// at top-left `(dst_x, dst_y)` with size `box_px` and `color` (sRGB RGBA).
pub fn draw_icon(
    target: &mut Image,
    kind: IconKind,
    dst_x: f32,
    dst_y: f32,
    box_px: f32,
    color: [u8; 4],
) {
    let scale = box_px / 16.0;
    if !scale.is_finite() || scale <= 0.0 {
        return;
    }
    let Ok(paths) = icon_paths(kind) else {
        return;
    };
    let size = f32_to_u32_clamped(box_px, 1, 512);
    let transform = AffineTransform::scale(scale, scale);
    let linear = srgb_to_linear(color);
    let commands: Vec<DisplayCommand> = paths
        .into_iter()
        .map(|(path, fill_rule)| DisplayCommand::FillPath {
            path: path.transformed(transform),
            fill_rule,
            color: linear,
            clip: None,
        })
        .collect();
    let Ok(scene) = DisplayScene::new(size, size, LinearColor::TRANSPARENT, commands) else {
        return;
    };
    let Ok(raster) = CpuRasterizer::new().rasterize(&scene) else {
        return;
    };
    blit_over(target, &raster, f32_to_i32(dst_x), f32_to_i32(dst_y));
}

/// Draws a filled rounded capsule pill onto `target` in device pixels.
pub fn draw_rounded_pill(
    target: &mut Image,
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    radius: f32,
    color: [u8; 4],
) {
    let rad = radius.min(width * 0.5).min(height * 0.5).max(0.0);
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    let bw = f32_to_u32_clamped(width, 1, 4096);
    let bh = f32_to_u32_clamped(height, 1, 4096);
    let Ok(path) = rounded_rect_path(0.0, 0.0, width, height, rad) else {
        return;
    };
    let Ok(scene) = DisplayScene::new(
        bw,
        bh,
        LinearColor::TRANSPARENT,
        vec![DisplayCommand::FillPath {
            path,
            fill_rule: FillRule::NonZero,
            color: srgb_to_linear(color),
            clip: None,
        }],
    ) else {
        return;
    };
    let Ok(raster) = CpuRasterizer::new().rasterize(&scene) else {
        return;
    };
    blit_over(target, &raster, f32_to_i32(left), f32_to_i32(top));
}

/// Draws a circular loading arc segment described by [`SpinnerArc`].
pub fn draw_spinner_arc(target: &mut Image, arc: SpinnerArc) {
    let outer = arc.radius + arc.thickness * 0.5;
    let inner = (arc.radius - arc.thickness * 0.5).max(0.5);
    let steps = 20_usize;
    let mut builder = Path::builder();
    for idx in 0..=steps {
        let frac = usize_to_f32(idx) / usize_to_f32(steps);
        let ang = arc.start_rad + frac * arc.sweep_rad;
        let px = outer + 1.0 + outer * ang.cos();
        let py = outer + 1.0 + outer * ang.sin();
        if idx == 0 {
            if builder.move_to(px, py).is_err() {
                return;
            }
        } else if builder.line_to(px, py).is_err() {
            return;
        }
    }
    for idx in (0..=steps).rev() {
        let frac = usize_to_f32(idx) / usize_to_f32(steps);
        let ang = arc.start_rad + frac * arc.sweep_rad;
        if builder
            .line_to(
                outer + 1.0 + inner * ang.cos(),
                outer + 1.0 + inner * ang.sin(),
            )
            .is_err()
        {
            return;
        }
    }
    builder.close();
    let box_sz = f32_to_u32_clamped((outer + 1.0) * 2.0, 1, 512);
    let Ok(scene) = DisplayScene::new(
        box_sz,
        box_sz,
        LinearColor::TRANSPARENT,
        vec![DisplayCommand::FillPath {
            path: builder.finish(),
            fill_rule: FillRule::NonZero,
            color: srgb_to_linear(arc.color),
            clip: None,
        }],
    ) else {
        return;
    };
    let Ok(raster) = CpuRasterizer::new().rasterize(&scene) else {
        return;
    };
    let dst_x = f32_to_i32(arc.cx - (outer + 1.0));
    let dst_y = f32_to_i32(arc.cy - (outer + 1.0));
    blit_over(target, &raster, dst_x, dst_y);
}

fn rounded_rect_path(
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    rad: f32,
) -> Result<Path, RasterError> {
    let ctrl = 0.552_284_8 * rad;
    let mut builder = Path::builder();
    builder.move_to(left + rad, top)?;
    builder.line_to(left + width - rad, top)?;
    builder.cubic_to(
        left + width - rad + ctrl,
        top,
        left + width,
        top + rad - ctrl,
        left + width,
        top + rad,
    )?;
    builder.line_to(left + width, top + height - rad)?;
    builder.cubic_to(
        left + width,
        top + height - rad + ctrl,
        left + width - rad + ctrl,
        top + height,
        left + width - rad,
        top + height,
    )?;
    builder.line_to(left + rad, top + height)?;
    builder.cubic_to(
        left + rad - ctrl,
        top + height,
        left,
        top + height - rad + ctrl,
        left,
        top + height - rad,
    )?;
    builder.line_to(left, top + rad)?;
    builder.cubic_to(
        left,
        top + rad - ctrl,
        left + rad - ctrl,
        top,
        left + rad,
        top,
    )?;
    builder.close();
    Ok(builder.finish())
}

fn blit_over(target: &mut Image, src: &Image, dst_x: i32, dst_y: i32) {
    let Ok(tw) = i32::try_from(target.width) else {
        return;
    };
    let Ok(th) = i32::try_from(target.height) else {
        return;
    };
    for src_row in 0..src.height {
        let Ok(row_offset) = i32::try_from(src_row) else {
            continue;
        };
        let target_y = dst_y + row_offset;
        let Ok(dest_row) = usize::try_from(target_y) else {
            continue;
        };
        if target_y >= th {
            continue;
        }
        for src_col in 0..src.width {
            let Ok(col_offset) = i32::try_from(src_col) else {
                continue;
            };
            let target_x = dst_x + col_offset;
            let Ok(dest_col) = usize::try_from(target_x) else {
                continue;
            };
            if target_x >= tw {
                continue;
            }
            let Some(sc) = src.pixel(src_col, src_row) else {
                continue;
            };
            if sc[3] == 0 {
                continue;
            }
            let idx = (dest_row * usize::try_from(target.width).unwrap_or(0) + dest_col) * 4;
            let Some(dst) = target.pixels.get_mut(idx..idx + 4) else {
                continue;
            };
            blend_rgba(dst, sc);
        }
    }
}

fn blend_rgba(dst: &mut [u8], src: [u8; 4]) {
    let sa = f32::from(src[3]) / 255.0;
    let da = f32::from(dst[3]) / 255.0;
    let oa = sa + da * (1.0 - sa);
    if oa <= 0.0 {
        return;
    }
    for ch in 0..3 {
        let s_val = f32::from(src[ch]) / 255.0;
        let d_val = f32::from(dst[ch]) / 255.0;
        let out = (s_val * sa + d_val * da * (1.0 - sa)) / oa;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            dst[ch] = (out.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        dst[3] = (oa.clamp(0.0, 1.0) * 255.0).round() as u8;
    }
}

fn icon_paths(kind: IconKind) -> Result<Vec<(Path, FillRule)>, RasterError> {
    match kind {
        IconKind::Back
        | IconKind::Forward
        | IconKind::Reload
        | IconKind::Stop
        | IconKind::Plus
        | IconKind::Close => nav_icon_paths(kind),
        IconKind::Lock
        | IconKind::Info
        | IconKind::Search
        | IconKind::ChevronUp
        | IconKind::ChevronDown
        | IconKind::ChevronLeft
        | IconKind::ChevronRight
        | IconKind::AuxMark => symbol_icon_paths(kind),
    }
}

fn nav_icon_paths(kind: IconKind) -> Result<Vec<(Path, FillRule)>, RasterError> {
    match kind {
        IconKind::Back => Ok(vec![(
            poly(&[
                (13.2, 7.25),
                (5.4, 7.25),
                (8.6, 4.05),
                (7.55, 3.0),
                (2.55, 8.0),
                (7.55, 13.0),
                (8.6, 11.95),
                (5.4, 8.75),
                (13.2, 8.75),
            ])?,
            FillRule::NonZero,
        )]),
        IconKind::Forward => Ok(vec![(
            poly(&[
                (2.8, 7.25),
                (10.6, 7.25),
                (7.4, 4.05),
                (8.45, 3.0),
                (13.45, 8.0),
                (8.45, 13.0),
                (7.4, 11.95),
                (10.6, 8.75),
                (2.8, 8.75),
            ])?,
            FillRule::NonZero,
        )]),
        IconKind::Reload => reload_paths(),
        IconKind::Stop | IconKind::Close => Ok(vec![(
            poly(&[
                (4.2, 3.2),
                (8.0, 7.0),
                (11.8, 3.2),
                (12.8, 4.2),
                (9.0, 8.0),
                (12.8, 11.8),
                (11.8, 12.8),
                (8.0, 9.0),
                (4.2, 12.8),
                (3.2, 11.8),
                (7.0, 8.0),
                (3.2, 4.2),
            ])?,
            FillRule::NonZero,
        )]),
        IconKind::Plus => Ok(vec![(
            poly(&[
                (7.25, 3.0),
                (8.75, 3.0),
                (8.75, 7.25),
                (13.0, 7.25),
                (13.0, 8.75),
                (8.75, 8.75),
                (8.75, 13.0),
                (7.25, 13.0),
                (7.25, 8.75),
                (3.0, 8.75),
                (3.0, 7.25),
                (7.25, 7.25),
            ])?,
            FillRule::NonZero,
        )]),
        _ => Ok(Vec::new()),
    }
}

fn symbol_icon_paths(kind: IconKind) -> Result<Vec<(Path, FillRule)>, RasterError> {
    match kind {
        IconKind::Lock => lock_paths(),
        IconKind::Info => info_paths(),
        IconKind::Search => search_paths(),
        IconKind::ChevronUp => Ok(vec![(
            poly(&[
                (8.0, 5.2),
                (13.0, 10.2),
                (11.95, 11.25),
                (8.0, 7.3),
                (4.05, 11.25),
                (3.0, 10.2),
            ])?,
            FillRule::NonZero,
        )]),
        IconKind::ChevronDown => Ok(vec![(
            poly(&[
                (8.0, 10.8),
                (3.0, 5.8),
                (4.05, 4.75),
                (8.0, 8.7),
                (11.95, 4.75),
                (13.0, 5.8),
            ])?,
            FillRule::NonZero,
        )]),
        IconKind::ChevronLeft => Ok(vec![(
            poly(&[
                (5.2, 8.0),
                (10.2, 3.0),
                (11.25, 4.05),
                (7.3, 8.0),
                (11.25, 11.95),
                (10.2, 13.0),
            ])?,
            FillRule::NonZero,
        )]),
        IconKind::ChevronRight => Ok(vec![(
            poly(&[
                (10.8, 8.0),
                (5.8, 13.0),
                (4.75, 11.95),
                (8.7, 8.0),
                (4.75, 4.05),
                (5.8, 3.0),
            ])?,
            FillRule::NonZero,
        )]),
        IconKind::AuxMark => aux_mark_paths(),
        _ => Ok(Vec::new()),
    }
}

fn poly(pts: &[(f32, f32)]) -> Result<Path, RasterError> {
    let mut builder = Path::builder();
    for (idx, &(px, py)) in pts.iter().enumerate() {
        if idx == 0 {
            builder.move_to(px, py)?;
        } else {
            builder.line_to(px, py)?;
        }
    }
    builder.close();
    Ok(builder.finish())
}

fn reload_paths() -> Result<Vec<(Path, FillRule)>, RasterError> {
    let cx = 8.0_f32;
    let cy = 8.0_f32;
    let r_out = 5.35_f32;
    let r_in = 3.85_f32;
    let start = -0.35_f32;
    let end = 4.65_f32;
    let steps = 24_usize;
    let mut builder = Path::builder();
    for idx in 0..=steps {
        let ang = start + (end - start) * usize_to_f32(idx) / usize_to_f32(steps);
        let (px, py) = (cx + r_out * ang.cos(), cy + r_out * ang.sin());
        if idx == 0 {
            builder.move_to(px, py)?;
        } else {
            builder.line_to(px, py)?;
        }
    }
    for idx in (0..=steps).rev() {
        let ang = start + (end - start) * usize_to_f32(idx) / usize_to_f32(steps);
        builder.line_to(cx + r_in * ang.cos(), cy + r_in * ang.sin())?;
    }
    builder.close();
    let arrow = poly(&[(13.2, 2.8), (13.6, 6.4), (9.9, 6.0)])?;
    Ok(vec![
        (builder.finish(), FillRule::NonZero),
        (arrow, FillRule::NonZero),
    ])
}

fn lock_paths() -> Result<Vec<(Path, FillRule)>, RasterError> {
    let body = rounded_rect_path(3.5, 7.2, 9.0, 6.3, 1.4)?;
    let mut shackle = Path::builder();
    shackle.move_to(5.2, 7.2)?;
    shackle.line_to(5.2, 5.2)?;
    shackle.cubic_to(5.2, 3.0, 10.8, 3.0, 10.8, 5.2)?;
    shackle.line_to(10.8, 7.2)?;
    shackle.line_to(9.4, 7.2)?;
    shackle.line_to(9.4, 5.3)?;
    shackle.cubic_to(9.4, 4.3, 6.6, 4.3, 6.6, 5.3)?;
    shackle.line_to(6.6, 7.2)?;
    shackle.close();
    Ok(vec![
        (body, FillRule::NonZero),
        (shackle.finish(), FillRule::NonZero),
    ])
}

fn add_circle_path(
    builder: &mut PathBuilder,
    cx: f32,
    cy: f32,
    rad: f32,
) -> Result<(), RasterError> {
    let ctrl = 0.552_284_8 * rad;
    builder.move_to(cx + rad, cy)?;
    builder.cubic_to(cx + rad, cy + ctrl, cx + ctrl, cy + rad, cx, cy + rad)?;
    builder.cubic_to(cx - ctrl, cy + rad, cx - rad, cy + ctrl, cx - rad, cy)?;
    builder.cubic_to(cx - rad, cy - ctrl, cx - ctrl, cy - rad, cx, cy - rad)?;
    builder.cubic_to(cx + ctrl, cy - rad, cx + rad, cy - ctrl, cx + rad, cy)?;
    builder.close();
    Ok(())
}

fn info_paths() -> Result<Vec<(Path, FillRule)>, RasterError> {
    let mut ring = Path::builder();
    add_circle_path(&mut ring, 8.0, 8.0, 6.0)?;
    add_circle_path(&mut ring, 8.0, 8.0, 4.7)?;
    let dot = rounded_rect_path(7.2, 4.5, 1.6, 1.6, 0.8)?;
    let stem = rounded_rect_path(7.25, 7.2, 1.5, 4.3, 0.7)?;
    Ok(vec![
        (ring.finish(), FillRule::EvenOdd),
        (dot, FillRule::NonZero),
        (stem, FillRule::NonZero),
    ])
}

fn search_paths() -> Result<Vec<(Path, FillRule)>, RasterError> {
    let mut ring = Path::builder();
    add_circle_path(&mut ring, 6.8, 6.8, 4.5)?;
    add_circle_path(&mut ring, 6.8, 6.8, 3.1)?;
    let handle = poly(&[(9.6, 10.6), (10.6, 9.6), (13.8, 12.8), (12.8, 13.8)])?;
    Ok(vec![
        (ring.finish(), FillRule::EvenOdd),
        (handle, FillRule::NonZero),
    ])
}

fn aux_mark_paths() -> Result<Vec<(Path, FillRule)>, RasterError> {
    let frame = rounded_rect_path(2.0, 2.0, 12.0, 12.0, 3.2)?;
    let inner = poly(&[
        (8.0, 4.3),
        (11.7, 11.4),
        (9.9, 11.4),
        (8.0, 7.4),
        (6.1, 11.4),
        (4.3, 11.4),
    ])?;
    let mut combined = Path::builder();
    for cmd in frame.commands().iter().chain(inner.commands().iter()) {
        match *cmd {
            PathCommand::MoveTo(pt) => combined.move_to(pt.x, pt.y)?,
            PathCommand::LineTo(pt) => combined.line_to(pt.x, pt.y)?,
            PathCommand::QuadTo { control, end } => {
                combined.quad_to(control.x, control.y, end.x, end.y)?;
            }
            PathCommand::CubicTo {
                control1,
                control2,
                end,
            } => {
                combined.cubic_to(control1.x, control1.y, control2.x, control2.y, end.x, end.y)?;
            }
            PathCommand::Close => combined.close(),
        }
    }
    Ok(vec![(combined.finish(), FillRule::EvenOdd)])
}

#[cfg(test)]
mod tests {
    use super::{IconKind, draw_icon, draw_rounded_pill};
    use ae_raster::Image;

    #[test]
    fn all_icons_rasterize_nonzero_ink_at_retina_scale() -> Result<(), Box<dyn std::error::Error>> {
        let kinds = [
            IconKind::Back,
            IconKind::Forward,
            IconKind::Reload,
            IconKind::Stop,
            IconKind::Plus,
            IconKind::Close,
            IconKind::Lock,
            IconKind::Info,
            IconKind::Search,
            IconKind::ChevronUp,
            IconKind::ChevronDown,
            IconKind::ChevronLeft,
            IconKind::ChevronRight,
            IconKind::AuxMark,
        ];
        for kind in kinds {
            let mut img = Image::new(32, 32, vec![0; 32 * 32 * 4])?;
            draw_icon(&mut img, kind, 0.0, 0.0, 32.0, [24, 24, 27, 255]);
            let ink = img
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[3] > 0)
                .count();
            assert!(ink > 20, "icon {kind:?} painted no ink");
        }
        let mut pill = Image::new(40, 20, vec![0; 40 * 20 * 4])?;
        draw_rounded_pill(&mut pill, 2.0, 2.0, 36.0, 16.0, 8.0, [59, 130, 246, 255]);
        assert!(
            pill.pixels
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[3] > 0)
                .count()
                > 200
        );
        Ok(())
    }
}
