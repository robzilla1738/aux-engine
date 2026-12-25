//! Projective 3D lowering, backface culling, near-plane clipping, and
//! `preserve-3d` BSP plane-splitting depth sorting.
//!
//! Spec: CSS Transforms Module Level 2 §§3–4, §10.

use std::sync::Arc;

use ae_raster::{
    AffineTransform, DisplayCommand, FillRule, GradientKind, Image, LayerFilter, LinearColor, Path,
    Point, Projection, Rect,
};

use crate::PaintError;
use crate::builder::{FilterPass, FilteredContent, lower_filtered_local};
use crate::display::{DisplayItem, DisplayItemKind, PaintPropertyTrees};
use crate::lower::{ColorTransfer, DirectPaint, TextProvider, scale_opacity, transfer_color};
use crate::properties::{Matrix4, TransformNodeId};

/// Minimum homogeneous `w` coordinate retained by near-plane clipping.
const W_EPS: f32 = 1.0e-3;
/// Coplanar classification tolerance in post-perspective space.
const PLANE_EPS: f32 = 1.0e-3;
/// Bounded BSP recursion depth to guard against adversarial intersecting planes.
const MAX_BSP_DEPTH: usize = 32;
/// Maximum total polygon fragments produced by BSP plane splitting.
const MAX_BSP_FRAGMENTS: usize = 1024;
/// A single item participating in a `preserve-3d` rendering context.
pub(crate) struct SceneItem3d<'a> {
    pub(crate) orig_idx: usize,
    pub(crate) item: &'a DisplayItem,
    pub(crate) world: Matrix4,
    pub(crate) scale_f32: f32,
    pub(crate) opacity: f32,
    pub(crate) clip: Option<Rect>,
    pub(crate) transfers: Vec<ColorTransfer>,
    pub(crate) poly: Vec<[f32; 3]>,
    pub(crate) split: bool,
}

/// Clips a homogeneous `(x, y, z, w)` polygon against the near eye plane
/// `w >= W_EPS` (Sutherland–Hodgman).
fn clip_polygon_w(poly: &[[f32; 4]]) -> Vec<[f32; 4]> {
    if poly.len() < 3 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(poly.len() + 2);
    let mut prev = poly[poly.len() - 1];
    let mut prev_in = prev[3] >= W_EPS;
    for &curr in poly {
        let curr_in = curr[3] >= W_EPS;
        if curr_in != prev_in {
            let denom = curr[3] - prev[3];
            if denom.abs() > 1.0e-9 {
                let t = ((W_EPS - prev[3]) / denom).clamp(0.0, 1.0);
                out.push([
                    prev[0] + t * (curr[0] - prev[0]),
                    prev[1] + t * (curr[1] - prev[1]),
                    prev[2] + t * (curr[2] - prev[2]),
                    W_EPS,
                ]);
            }
        }
        if curr_in {
            out.push(curr);
        }
        prev = curr;
        prev_in = curr_in;
    }
    if out.len() < 3 { Vec::new() } else { out }
}

/// Transforms a CSS-space rectangle through `world`, clips against `w >= W_EPS`,
/// and returns post-perspective `(sx, sy, sz)` vertices.
pub(crate) fn rect_poly_3d(rect: Rect, world: Matrix4) -> Vec<[f32; 3]> {
    let corners = [
        world.transform_point4(rect.x0, rect.y0, 0.0),
        world.transform_point4(rect.x1, rect.y0, 0.0),
        world.transform_point4(rect.x1, rect.y1, 0.0),
        world.transform_point4(rect.x0, rect.y1, 0.0),
    ];
    clip_polygon_w(&corners)
        .into_iter()
        .filter_map(|v| {
            let inv = 1.0 / v[3];
            let p = [v[0] * inv, v[1] * inv, v[2] * inv];
            (p[0].is_finite() && p[1].is_finite() && p[2].is_finite()).then_some(p)
        })
        .collect()
}

/// Returns the CSS-space bounding rect of a display item for 3D plane/backface checks.
pub(crate) fn item_local_rect(item: &DisplayItem) -> Option<Rect> {
    match &item.kind {
        DisplayItemKind::SolidRect { rect, .. }
        | DisplayItemKind::LinearGradientRect { rect, .. }
        | DisplayItemKind::RepeatedImage { rect, .. }
        | DisplayItemKind::BackdropFilter { rect, .. } => Some(*rect),
        DisplayItemKind::Image(tile) => Some(tile.rect),
        DisplayItemKind::FillPath { path, .. } | DisplayItemKind::FillGradient { path, .. } => {
            path.control_bounds()
        }
        DisplayItemKind::Filtered(content) => content.bounds(),
        DisplayItemKind::GlyphRun(_)
        | DisplayItemKind::ClippedTextBackground { .. }
        | DisplayItemKind::AlphaMaskedGroup { .. } => None,
    }
}

/// Returns whether an item should be culled due to `backface-visibility: hidden`.
pub(crate) fn is_culled_backface(item: &DisplayItem, trees: &PaintPropertyTrees) -> bool {
    let (cx, cy) = item_local_rect(item).map_or((0.0, 0.0), |r| {
        (r.x0 + r.width() * 0.5, r.y0 + r.height() * 0.5)
    });
    trees
        .transforms
        .is_hidden_backface_at(item.transform, cx, cy)
        .unwrap_or(false)
}

/// Computes the unit plane `(nx, ny, nz, d)` oriented toward the viewer (`nz >= 0`).
fn plane_equation(poly: &[[f32; 3]]) -> Option<[f32; 4]> {
    if poly.len() < 3 {
        return None;
    }
    // Newell's method handles collinear leading edges cleanly.
    let (mut nx, mut ny, mut nz) = (0.0_f32, 0.0_f32, 0.0_f32);
    for i in 0..poly.len() {
        let a = poly[i];
        let b = poly[(i + 1) % poly.len()];
        nx += (a[1] - b[1]) * (a[2] + b[2]);
        ny += (a[2] - b[2]) * (a[0] + b[0]);
        nz += (a[0] - b[0]) * (a[1] + b[1]);
    }
    let len = (nx * nx + ny * ny + nz * nz).sqrt();
    if !len.is_finite() || len <= 1.0e-6 {
        return None;
    }
    let sign = if nz < 0.0 { -1.0 } else { 1.0 };
    let ux = (nx / len) * sign;
    let uy = (ny / len) * sign;
    let uz = (nz / len) * sign;
    let d = -(ux * poly[0][0] + uy * poly[0][1] + uz * poly[0][2]);
    Some([ux, uy, uz, d])
}

fn signed_dist(plane: [f32; 4], p: [f32; 3]) -> f32 {
    plane[0] * p[0] + plane[1] * p[1] + plane[2] * p[2] + plane[3]
}

fn split_polygon_by_plane(poly: &[[f32; 3]], plane: [f32; 4]) -> (Vec<[f32; 3]>, Vec<[f32; 3]>) {
    let mut back = Vec::new();
    let mut front = Vec::new();
    if poly.len() < 3 {
        return (back, front);
    }
    let mut prev = poly[poly.len() - 1];
    let mut prev_d = signed_dist(plane, prev);
    for &curr in poly {
        let curr_d = signed_dist(plane, curr);
        let prev_front = prev_d > PLANE_EPS;
        let prev_back = prev_d < -PLANE_EPS;
        let curr_front = curr_d > PLANE_EPS;
        let curr_back = curr_d < -PLANE_EPS;
        if (prev_front && curr_back) || (prev_back && curr_front) {
            let denom = curr_d - prev_d;
            if denom.abs() > 1.0e-9 {
                let t = (-prev_d / denom).clamp(0.0, 1.0);
                let mid = [
                    prev[0] + t * (curr[0] - prev[0]),
                    prev[1] + t * (curr[1] - prev[1]),
                    prev[2] + t * (curr[2] - prev[2]),
                ];
                back.push(mid);
                front.push(mid);
            }
        }
        if curr_front {
            front.push(curr);
        } else if curr_back {
            back.push(curr);
        } else {
            front.push(curr);
            back.push(curr);
        }
        prev = curr;
        prev_d = curr_d;
    }
    if back.len() < 3 {
        back.clear();
    }
    if front.len() < 3 {
        front.clear();
    }
    (back, front)
}

fn poly_aabb_2d(poly: &[[f32; 3]]) -> Option<(f32, f32, f32, f32)> {
    if poly.is_empty() {
        return None;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    );
    for p in poly {
        x0 = x0.min(p[0]);
        y0 = y0.min(p[1]);
        x1 = x1.max(p[0]);
        y1 = y1.max(p[1]);
    }
    Some((x0, y0, x1, y1))
}

fn aabbs_overlap(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> bool {
    a.0 < b.2 && a.2 > b.0 && a.1 < b.3 && a.3 > b.1
}

/// Orders and splits a batch of `preserve-3d` items back-to-front using a
/// bounded 3D BSP tree (CSS Transforms 2 §4.1).
pub(crate) fn sort_and_split_preserve_3d(items: Vec<SceneItem3d<'_>>) -> Vec<SceneItem3d<'_>> {
    let mut out = Vec::with_capacity(items.len());
    let mut budget = MAX_BSP_FRAGMENTS;
    bsp_traverse(items, 0, &mut budget, &mut out);
    out
}

fn bsp_traverse<'a>(
    mut items: Vec<SceneItem3d<'a>>,
    depth: usize,
    budget: &mut usize,
    out: &mut Vec<SceneItem3d<'a>>,
) {
    if items.len() <= 1 || depth >= MAX_BSP_DEPTH {
        items.sort_by_key(|it| it.orig_idx);
        out.extend(items);
        return;
    }
    let Some(pivot) = items
        .iter()
        .position(|it| plane_equation(&it.poly).is_some())
    else {
        items.sort_by_key(|it| it.orig_idx);
        out.extend(items);
        return;
    };
    let root = items.swap_remove(pivot);
    let Some(plane) = plane_equation(&root.poly) else {
        out.push(root);
        items.sort_by_key(|it| it.orig_idx);
        out.extend(items);
        return;
    };
    let root_aabb = poly_aabb_2d(&root.poly);
    let root_tx = root.item.transform;
    let mut back = Vec::new();
    let mut coplanar = vec![root];
    let mut front = Vec::new();
    for entry in items {
        classify_bsp_entry(
            entry,
            root_tx,
            plane,
            root_aabb,
            budget,
            &mut back,
            &mut coplanar,
            &mut front,
        );
    }
    bsp_traverse(back, depth + 1, budget, out);
    coplanar.sort_by_key(|it| it.orig_idx);
    out.extend(coplanar);
    bsp_traverse(front, depth + 1, budget, out);
}

#[allow(clippy::too_many_arguments, clippy::cast_precision_loss)]
fn classify_bsp_entry<'a>(
    entry: SceneItem3d<'a>,
    root_tx: TransformNodeId,
    plane: [f32; 4],
    root_aabb: Option<(f32, f32, f32, f32)>,
    budget: &mut usize,
    back: &mut Vec<SceneItem3d<'a>>,
    coplanar: &mut Vec<SceneItem3d<'a>>,
    front: &mut Vec<SceneItem3d<'a>>,
) {
    if entry.item.transform == root_tx {
        coplanar.push(entry);
        return;
    }
    let mut has_front = false;
    let mut has_back = false;
    for &p in &entry.poly {
        let d = signed_dist(plane, p);
        if d > PLANE_EPS {
            has_front = true;
        } else if d < -PLANE_EPS {
            has_back = true;
        }
    }
    if !has_front && !has_back {
        coplanar.push(entry);
    } else if has_front && !has_back {
        front.push(entry);
    } else if has_back && !has_front {
        back.push(entry);
    } else if *budget > 0
        && let (Some(ra), Some(ea)) = (root_aabb, poly_aabb_2d(&entry.poly))
        && aabbs_overlap(ra, ea)
    {
        let (b_poly, f_poly) = split_polygon_by_plane(&entry.poly, plane);
        if !b_poly.is_empty() && !f_poly.is_empty() {
            *budget = budget.saturating_sub(1);
            front.push(SceneItem3d {
                orig_idx: entry.orig_idx,
                item: entry.item,
                world: entry.world,
                scale_f32: entry.scale_f32,
                opacity: entry.opacity,
                clip: entry.clip,
                transfers: entry.transfers.clone(),
                poly: f_poly,
                split: true,
            });
            back.push(SceneItem3d {
                orig_idx: entry.orig_idx,
                item: entry.item,
                world: entry.world,
                scale_f32: entry.scale_f32,
                opacity: entry.opacity,
                clip: entry.clip,
                transfers: entry.transfers,
                poly: b_poly,
                split: true,
            });
        } else if !f_poly.is_empty() {
            front.push(entry);
        } else {
            back.push(entry);
        }
    } else {
        let avg_d = if entry.poly.is_empty() {
            0.0
        } else {
            entry
                .poly
                .iter()
                .map(|&p| signed_dist(plane, p))
                .sum::<f32>()
                / entry.poly.len() as f32
        };
        if avg_d >= 0.0 {
            front.push(entry);
        } else {
            back.push(entry);
        }
    }
}

fn tone(color: LinearColor, paint: DirectPaint<'_>) -> LinearColor {
    scale_opacity(transfer_color(color, paint.transfers), paint.opacity)
}

fn poly_to_path_scaled(poly: &[[f32; 3]], scale: f32) -> Option<Path> {
    let first = *poly.first()?;
    let mut builder = Path::builder();
    builder.move_to(first[0] * scale, first[1] * scale).ok()?;
    for p in &poly[1..] {
        builder.line_to(p[0] * scale, p[1] * scale).ok()?;
    }
    builder.close();
    let path = builder.finish();
    (!path.is_empty()).then_some(path)
}

fn project_local_path(path: &Path, world: Matrix4, scale: f32) -> Option<Path> {
    let mut builder = Path::builder();
    let mut current: Vec<[f32; 4]> = Vec::new();
    let flush = |pts: &mut Vec<[f32; 4]>, dst: &mut ae_raster::PathBuilder| {
        if pts.len() >= 3 {
            let clipped = clip_polygon_w(pts);
            if let Some(first) = clipped.first() {
                let inv = 1.0 / first[3];
                if dst
                    .move_to(first[0] * inv * scale, first[1] * inv * scale)
                    .is_ok()
                {
                    for v in &clipped[1..] {
                        let s = 1.0 / v[3];
                        let _ = dst.line_to(v[0] * s * scale, v[1] * s * scale);
                    }
                    dst.close();
                }
            }
        }
        pts.clear();
    };
    let mut cursor = Point { x: 0.0, y: 0.0 };
    for cmd in path.commands() {
        match *cmd {
            ae_raster::PathCommand::MoveTo(p) => {
                flush(&mut current, &mut builder);
                cursor = p;
                current.push(world.transform_point4(p.x, p.y, 0.0));
            }
            ae_raster::PathCommand::LineTo(p) => {
                cursor = p;
                current.push(world.transform_point4(p.x, p.y, 0.0));
            }
            ae_raster::PathCommand::QuadTo { control, end } => {
                for step in 1..=6_u8 {
                    let t = f32::from(step) / 6.0;
                    let mt = 1.0 - t;
                    let qx = mt * mt * cursor.x + 2.0 * mt * t * control.x + t * t * end.x;
                    let qy = mt * mt * cursor.y + 2.0 * mt * t * control.y + t * t * end.y;
                    current.push(world.transform_point4(qx, qy, 0.0));
                }
                cursor = end;
            }
            ae_raster::PathCommand::CubicTo {
                control1,
                control2,
                end,
            } => {
                for step in 1..=8_u8 {
                    let t = f32::from(step) / 8.0;
                    let mt = 1.0 - t;
                    let qx = mt * mt * mt * cursor.x
                        + 3.0 * mt * mt * t * control1.x
                        + 3.0 * mt * t * t * control2.x
                        + t * t * t * end.x;
                    let qy = mt * mt * mt * cursor.y
                        + 3.0 * mt * mt * t * control1.y
                        + 3.0 * mt * t * t * control2.y
                        + t * t * t * end.y;
                    current.push(world.transform_point4(qx, qy, 0.0));
                }
                cursor = end;
            }
            ae_raster::PathCommand::Close => {
                flush(&mut current, &mut builder);
            }
        }
    }
    flush(&mut current, &mut builder);
    let out = builder.finish();
    (!out.is_empty()).then_some(out)
}

fn project_pt_scaled(world: Matrix4, x: f32, y: f32, scale: f32) -> Point {
    let (sx, sy, _) = world.project_point(x, y).unwrap_or((x, y, 0.0));
    Point {
        x: sx * scale,
        y: sy * scale,
    }
}

/// The affine map that agrees with the projection at the origin and along both
/// axes, for a gradient whose geometry has no exact projected form.
fn projected_axes(world: Matrix4, scale: f32) -> AffineTransform {
    let origin = project_pt_scaled(world, 0.0, 0.0, scale);
    let along_x = project_pt_scaled(world, 1.0, 0.0, scale);
    let along_y = project_pt_scaled(world, 0.0, 1.0, scale);
    AffineTransform {
        a: along_x.x - origin.x,
        b: along_x.y - origin.y,
        c: along_y.x - origin.x,
        d: along_y.y - origin.y,
        e: origin.x,
        f: origin.y,
    }
}

/// Lowers one 3D-transformed item into projected `ae-raster` commands.
#[allow(clippy::too_many_arguments)]
pub(crate) fn lower_item_3d(
    scene: &SceneItem3d<'_>,
    scene_w: u32,
    scene_h: u32,
    text: &mut dyn TextProvider,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    let clip_path = if scene.split {
        poly_to_path_scaled(&scene.poly, scene.scale_f32)
    } else {
        None
    };
    if let Some(ref cp) = clip_path {
        commands.push(DisplayCommand::BeginClipLayer);
        emit_kind_3d(scene, &scene.item.kind, scene_w, scene_h, text, commands)?;
        commands.push(DisplayCommand::EndClipLayer {
            path: cp.clone(),
            fill_rule: FillRule::NonZero,
            clip: scene.clip,
        });
        return Ok(());
    }
    emit_kind_3d(scene, &scene.item.kind, scene_w, scene_h, text, commands)
}

#[allow(clippy::too_many_lines)]
fn emit_kind_3d(
    scene: &SceneItem3d<'_>,
    kind: &DisplayItemKind,
    scene_w: u32,
    scene_h: u32,
    text: &mut dyn TextProvider,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    let paint = DirectPaint {
        opacity: scene.opacity,
        transfers: &scene.transfers,
    };
    match kind {
        DisplayItemKind::SolidRect { rect, color } => {
            let poly = rect_poly_3d(*rect, scene.world);
            if let Some(path) = poly_to_path_scaled(&poly, scene.scale_f32) {
                commands.push(DisplayCommand::FillPath {
                    path,
                    fill_rule: FillRule::NonZero,
                    color: tone(*color, paint),
                    clip: scene.clip,
                });
            }
        }
        DisplayItemKind::FillPath {
            path,
            fill_rule,
            color,
        } => {
            if let Some(projected) = project_local_path(path, scene.world, scene.scale_f32) {
                commands.push(DisplayCommand::FillPath {
                    path: projected,
                    fill_rule: *fill_rule,
                    color: tone(*color, paint),
                    clip: scene.clip,
                });
            }
        }
        DisplayItemKind::LinearGradientRect { rect, gradient } => {
            let poly = rect_poly_3d(*rect, scene.world);
            if let Some(path) = poly_to_path_scaled(&poly, scene.scale_f32) {
                let p0 = project_pt_scaled(scene.world, gradient.x0, gradient.y0, scene.scale_f32);
                let p1 = project_pt_scaled(scene.world, gradient.x1, gradient.y1, scene.scale_f32);
                let stops = vec![
                    ae_raster::GradientStop {
                        offset: 0.0,
                        color: tone(gradient.start_color, paint),
                    },
                    ae_raster::GradientStop {
                        offset: 1.0,
                        color: tone(gradient.end_color, paint),
                    },
                ];
                commands.push(DisplayCommand::FillGradient {
                    path,
                    fill_rule: FillRule::NonZero,
                    kind: GradientKind::Linear {
                        x0: p0.x,
                        y0: p0.y,
                        x1: p1.x,
                        y1: p1.y,
                    },
                    stops,
                    repeating: false,
                    space: ae_raster::GradientSpace::LinearSrgb,
                    clip: scene.clip,
                });
            }
        }
        DisplayItemKind::FillGradient {
            path,
            fill_rule,
            kind,
            stops,
            repeating,
            space,
        } => {
            if let Some(projected) = project_local_path(path, scene.world, scene.scale_f32) {
                let new_kind = match *kind {
                    GradientKind::Linear { x0, y0, x1, y1 } => {
                        let p0 = project_pt_scaled(scene.world, x0, y0, scene.scale_f32);
                        let p1 = project_pt_scaled(scene.world, x1, y1, scene.scale_f32);
                        GradientKind::Linear {
                            x0: p0.x,
                            y0: p0.y,
                            x1: p1.x,
                            y1: p1.y,
                        }
                    }
                    GradientKind::Radial { cx, cy, rx, ry } => {
                        let c = project_pt_scaled(scene.world, cx, cy, scene.scale_f32);
                        let ex = project_pt_scaled(scene.world, cx + rx, cy, scene.scale_f32);
                        let ey = project_pt_scaled(scene.world, cx, cy + ry, scene.scale_f32);
                        let nr_x = (ex.x - c.x).hypot(ex.y - c.y);
                        let nr_y = (ey.x - c.x).hypot(ey.y - c.y);
                        GradientKind::Radial {
                            cx: c.x,
                            cy: c.y,
                            rx: nr_x.max(0.01),
                            ry: nr_y.max(0.01),
                        }
                    }
                    GradientKind::TwoCircle {
                        transform,
                        start,
                        end,
                    } => GradientKind::TwoCircle {
                        transform: projected_axes(scene.world, scene.scale_f32).multiply(transform),
                        start,
                        end,
                    },
                    GradientKind::Conic { cx, cy, angle_rad } => {
                        let c = project_pt_scaled(scene.world, cx, cy, scene.scale_f32);
                        GradientKind::Conic {
                            cx: c.x,
                            cy: c.y,
                            angle_rad,
                        }
                    }
                };
                let new_stops = stops
                    .iter()
                    .map(|s| ae_raster::GradientStop {
                        offset: s.offset,
                        color: tone(s.color, paint),
                    })
                    .collect();
                commands.push(DisplayCommand::FillGradient {
                    path: projected,
                    fill_rule: *fill_rule,
                    kind: new_kind,
                    stops: new_stops,
                    repeating: *repeating,
                    space: *space,
                    clip: scene.clip,
                });
            }
        }
        DisplayItemKind::Image(tile) => {
            commands.extend(project_image(
                scene,
                (scene_w, scene_h),
                &tile.image,
                tile.rect,
                tile.rect,
                false,
            ));
        }
        DisplayItemKind::RepeatedImage { rect, tile } => {
            commands.extend(project_image(
                scene,
                (scene_w, scene_h),
                &tile.image,
                *rect,
                tile.rect,
                true,
            ));
        }
        DisplayItemKind::GlyphRun(run) => {
            if !run.face.glyph_size_px().is_finite() || run.face.glyph_size_px() <= 0.0 {
                return Ok(());
            }
            let Some(face_key) = text.face_key(&run.face) else {
                return Ok(());
            };
            let color = tone(run.color, paint);
            for glyph in &run.glyphs {
                if glyph.missing || glyph.glyph_id == u32::MAX {
                    continue;
                }
                let Some(outline) =
                    text.glyph_outline(face_key, glyph.glyph_id, run.face.glyph_size_px())?
                else {
                    continue;
                };
                let mut placed = Path::builder();
                let shift = ae_raster::AffineTransform::translation(glyph.x, glyph.y);
                for cmd in outline.commands() {
                    match *cmd {
                        ae_raster::PathCommand::MoveTo(p) => {
                            let q = shift.transform_point(p);
                            let _ = placed.move_to(q.x, q.y);
                        }
                        ae_raster::PathCommand::LineTo(p) => {
                            let q = shift.transform_point(p);
                            let _ = placed.line_to(q.x, q.y);
                        }
                        ae_raster::PathCommand::QuadTo { control, end } => {
                            let qc = shift.transform_point(control);
                            let qe = shift.transform_point(end);
                            let _ = placed.quad_to(qc.x, qc.y, qe.x, qe.y);
                        }
                        ae_raster::PathCommand::CubicTo {
                            control1,
                            control2,
                            end,
                        } => {
                            let q1 = shift.transform_point(control1);
                            let q2 = shift.transform_point(control2);
                            let qe = shift.transform_point(end);
                            let _ = placed.cubic_to(q1.x, q1.y, q2.x, q2.y, qe.x, qe.y);
                        }
                        ae_raster::PathCommand::Close => placed.close(),
                    }
                }
                if let Some(proj) =
                    project_local_path(&placed.finish(), scene.world, scene.scale_f32)
                {
                    commands.push(DisplayCommand::FillPath {
                        path: proj,
                        fill_rule: FillRule::NonZero,
                        color,
                        clip: scene.clip,
                    });
                }
            }
        }
        DisplayItemKind::BackdropFilter {
            rect,
            mask,
            filters,
        } => {
            // Spec: CSS Filter Effects 2 §2 — the backdrop region is the
            // element's projected footprint, near-plane clipped.
            let region = match mask {
                Some(path) => project_local_path(path, scene.world, scene.scale_f32),
                None => poly_to_path_scaled(&rect_poly_3d(*rect, scene.world), scene.scale_f32),
            };
            let Some(region) = region else {
                return Ok(());
            };
            let bounds = region.control_bounds().unwrap_or(*rect);
            commands.push(DisplayCommand::BackdropFilter {
                rect: bounds,
                mask: Some(region),
                filters: filters.clone(),
                clip: scene.clip,
            });
        }
        DisplayItemKind::ClippedTextBackground { layers, mask } => {
            // Mirror the 2D structure: paint the layers in a group, then
            // alpha-mask them by the projected glyph run (CSS Backgrounds 3
            // `background-clip: text`).
            commands.push(DisplayCommand::BeginLayer);
            for layer in layers {
                emit_kind_3d(scene, layer, scene_w, scene_h, text, commands)?;
            }
            commands.push(DisplayCommand::BeginAlphaMask);
            let mut alpha_mask = mask.clone();
            alpha_mask.color = LinearColor::WHITE;
            alpha_mask.decorations.clear();
            emit_kind_3d(
                scene,
                &DisplayItemKind::GlyphRun(alpha_mask),
                scene_w,
                scene_h,
                text,
                commands,
            )?;
            commands.push(DisplayCommand::EndAlphaMask);
            commands.push(DisplayCommand::EndLayer {
                opacity: 1.0,
                filter: LayerFilter::None,
            });
        }
        DisplayItemKind::AlphaMaskedGroup {
            layers,
            mask_layers,
            ..
        } => {
            // Spec: CSS Masking 1 §7 — the group and its mask both project
            // through the same world matrix before the mask multiplies alpha.
            commands.push(DisplayCommand::BeginLayer);
            for layer in layers {
                emit_kind_3d(scene, layer, scene_w, scene_h, text, commands)?;
            }
            commands.push(DisplayCommand::BeginAlphaMask);
            for mask_layer in mask_layers {
                emit_kind_3d(scene, mask_layer, scene_w, scene_h, text, commands)?;
            }
            commands.push(DisplayCommand::EndAlphaMask);
            commands.push(DisplayCommand::EndLayer {
                opacity: 1.0,
                filter: LayerFilter::None,
            });
        }
        DisplayItemKind::Filtered(content) => {
            emit_filtered_3d(scene, content, scene_w, scene_h, text, commands)?;
        }
    }
    Ok(())
}

/// Projects an SVG filtered group in 3D: its filter runs in the group's local
/// plane, and each resulting tile is sampled through the plane homography.
/// Falls back to projecting the unfiltered content when the filter cannot run,
/// matching the 2D lowering's never-drop behavior.
#[allow(clippy::too_many_arguments, clippy::cast_possible_truncation)]
fn emit_filtered_3d(
    scene: &SceneItem3d<'_>,
    content: &FilteredContent,
    scene_w: u32,
    scene_h: u32,
    text: &mut dyn TextProvider,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    let direct = if scene.transfers.is_empty() {
        scene.opacity
    } else {
        1.0
    };
    let mut body = Vec::new();
    if let Some(bounds) = content.bounds() {
        if let Some((width, height, transform)) = local_filter_view(bounds, scene.scale_f32) {
            let mut filters = FilterPass::new(width, height);
            if let Some(tiles) = lower_filtered_local(content, transform, &mut filters) {
                for (rect, image) in tiles {
                    let local_rect = Rect {
                        x0: bounds.x0 + rect.x0 / scene.scale_f32,
                        y0: bounds.y0 + rect.y0 / scene.scale_f32,
                        x1: bounds.x0 + rect.x1 / scene.scale_f32,
                        y1: bounds.y0 + rect.y1 / scene.scale_f32,
                    };
                    if local_rect.is_empty() {
                        continue;
                    }
                    let image_opacity = direct * content_opacity(content);
                    let tile_scene = SceneItem3d {
                        orig_idx: scene.orig_idx,
                        item: scene.item,
                        world: scene.world,
                        scale_f32: scene.scale_f32,
                        opacity: image_opacity,
                        clip: scene.clip,
                        transfers: Vec::new(),
                        poly: Vec::new(),
                        split: false,
                    };
                    if let Some(command) = project_image(
                        &tile_scene,
                        (scene_w, scene_h),
                        &image,
                        local_rect,
                        local_rect,
                        false,
                    ) {
                        body.push(command);
                    }
                }
                emit_transferred(scene, body, commands);
                return Ok(());
            }
        }
    } else {
        return Ok(());
    }
    let (layers, [x, y], element_opacity) = content.unfiltered();
    let world = scene
        .world
        .multiply(Matrix4::translation(x as f32, y as f32, 0.0));
    let fallback = SceneItem3d {
        orig_idx: scene.orig_idx,
        item: scene.item,
        world,
        scale_f32: scene.scale_f32,
        opacity: direct * element_opacity,
        clip: scene.clip,
        transfers: Vec::new(),
        poly: Vec::new(),
        split: false,
    };
    for layer in layers {
        emit_kind_3d(&fallback, layer, scene_w, scene_h, text, &mut body)?;
    }
    emit_transferred(scene, body, commands);
    Ok(())
}

fn content_opacity(content: &FilteredContent) -> f32 {
    content.unfiltered().2
}

/// Wraps projected body commands in the item's direct color-transfer layers.
fn emit_transferred(
    scene: &SceneItem3d<'_>,
    body: Vec<DisplayCommand>,
    commands: &mut Vec<DisplayCommand>,
) {
    if body.is_empty() {
        return;
    }
    if scene.transfers.is_empty() {
        commands.extend(body);
        return;
    }
    for _ in &scene.transfers {
        commands.push(DisplayCommand::BeginLayer);
    }
    commands.extend(body);
    for (index, transfer) in scene.transfers.iter().enumerate() {
        commands.push(DisplayCommand::EndLayer {
            opacity: if index + 1 == scene.transfers.len() {
                scene.opacity
            } else {
                1.0
            },
            filter: transfer.layer_filter(),
        });
    }
}

/// The local rasterizing view of a filtered group at device `scale`.
fn local_filter_view(bounds: Rect, scale: f32) -> Option<(u32, u32, AffineTransform)> {
    let s = f64::from(scale);
    if !(s > 0.0 && s.is_finite()) {
        return None;
    }
    let width = (f64::from(bounds.width()) * s).ceil();
    let height = (f64::from(bounds.height()) * s).ceil();
    if !(width >= 1.0 && height >= 1.0)
        || width > f64::from(u32::MAX)
        || height > f64::from(u32::MAX)
    {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    let e = (-f64::from(bounds.x0) * s) as f32;
    #[allow(clippy::cast_possible_truncation)]
    let f = (-f64::from(bounds.y0) * s) as f32;
    if !e.is_finite() || !f.is_finite() {
        return None;
    }
    let transform = AffineTransform::new(scale, 0.0, 0.0, scale, e, f).ok()?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some((width as u32, height as u32, transform))
}

/// The command drawing `image` over `area` of the item's plane, one copy
/// covering `tile`; `None` when nothing of it reaches the screen.
fn project_image(
    scene: &SceneItem3d<'_>,
    (scene_w, scene_h): (u32, u32),
    image: &Arc<Image>,
    area: Rect,
    tile: Rect,
    repeating: bool,
) -> Option<DisplayCommand> {
    if area.is_empty() || tile.is_empty() || scene.opacity <= 0.0 {
        return None;
    }
    let world = scene.world;
    let (x0, y0, x1, y1) = poly_aabb_2d(&rect_poly_3d(area, world))?;
    #[allow(clippy::cast_precision_loss)]
    let mut rect = Rect {
        x0: (x0 * scene.scale_f32).floor().max(0.0),
        y0: (y0 * scene.scale_f32).floor().max(0.0),
        x1: (x1 * scene.scale_f32).ceil().min(scene_w as f32),
        y1: (y1 * scene.scale_f32).ceil().min(scene_h as f32),
    };
    if let Some(clip) = scene.clip {
        rect = rect.intersection(clip)?;
    }
    if rect.is_empty() {
        return None;
    }
    let mut to_plane = world.inverse_planar_homography()?;
    // From device pixels rather than CSS pixels.
    for index in [0, 1, 3, 4, 6, 7] {
        to_plane[index] /= scene.scale_f32;
    }
    Some(DisplayCommand::ProjectedImage {
        rect,
        image: Arc::clone(image),
        projection: Projection {
            to_plane,
            depth: [world.m[3], world.m[7], world.m[15]],
            area,
            tile,
            repeating,
        },
        opacity: scene.opacity,
        clip: scene.clip,
    })
}

/// Returns whether a 3D context root id changes across a contiguous slice.
pub(crate) fn item_context_root(
    item: &DisplayItem,
    trees: &PaintPropertyTrees,
) -> Result<Option<TransformNodeId>, PaintError> {
    trees.transforms.preserve_3d_context_root(item.transform)
}
