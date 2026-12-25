use super::REFERENCE_FLATTEN_TOLERANCE;
use super::SrgbBlender;
use super::composite_srgb;
use super::filter::apply_drop_shadow;
use super::filter::apply_layer_filter;
use super::filter::blur_box_radius;
use super::filter::blur_layer;
use super::glyph::place_glyph;
use super::glyph::union_span;
use super::path::visit_path_coverage;
use crate::RasterError;
use crate::color::PremulLinearColor;
use crate::color::blend_srgb;
use crate::color::srgb_decode;
use crate::color::srgb_encode;
use crate::decoration::{LineSet, LineSpan};
use crate::geometry::{Rect, exact_u32_to_f32};
use crate::path::FillRule;
use crate::path::Path;
use crate::scene::BlendMode;
use crate::scene::DisplayCommand;
#[derive(Debug, Clone, Copy)]
pub(super) struct PixelBounds {
    pub(super) x0: u32,
    pub(super) y0: u32,
    pub(super) x1: u32,
    pub(super) y1: u32,
}

impl PixelBounds {
    pub(super) fn new(x0: u32, y0: u32, x1: u32, y1: u32) -> Option<Self> {
        (x1 > x0 && y1 > y0).then_some(Self { x0, y0, x1, y1 })
    }

    fn union(self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    /// The same pixels as a rectangle.
    pub(super) fn to_rect(self) -> Rect {
        Rect {
            x0: exact_u32_to_f32(self.x0),
            y0: exact_u32_to_f32(self.y0),
            x1: exact_u32_to_f32(self.x1),
            y1: exact_u32_to_f32(self.y1),
        }
    }

    pub(super) fn intersection(self, other: Self) -> Option<Self> {
        Self::new(
            self.x0.max(other.x0),
            self.y0.max(other.y0),
            self.x1.min(other.x1),
            self.y1.min(other.y1),
        )
    }

    fn expand(self, pad: u32, width: u32, height: u32) -> Self {
        Self {
            x0: self.x0.saturating_sub(pad),
            y0: self.y0.saturating_sub(pad),
            x1: self.x1.saturating_add(pad).min(width),
            y1: self.y1.saturating_add(pad).min(height),
        }
    }

    fn expand_sides(
        self,
        left: u32,
        top: u32,
        right: u32,
        bottom: u32,
        width: u32,
        height: u32,
    ) -> Self {
        Self {
            x0: self.x0.saturating_sub(left),
            y0: self.y0.saturating_sub(top),
            x1: self.x1.saturating_add(right).min(width),
            y1: self.y1.saturating_add(bottom).min(height),
        }
    }
}

pub(super) struct LayerSurface {
    pub(super) ox: u32,
    pub(super) oy: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) pixels: Vec<PremulLinearColor>,
}

impl LayerSurface {
    fn empty() -> Self {
        Self {
            ox: 0,
            oy: 0,
            width: 0,
            height: 0,
            pixels: Vec::new(),
        }
    }

    pub(super) fn new(
        bounds: Option<PixelBounds>,
        fill: PremulLinearColor,
    ) -> Result<Self, RasterError> {
        let Some(bounds) = bounds else {
            return Ok(Self::empty());
        };
        let width = bounds.x1 - bounds.x0;
        let height = bounds.y1 - bounds.y0;
        let pixel_count = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok()?.checked_mul(w))
            .ok_or_else(|| RasterError::Validation("layer pixel count overflows usize".into()))?;
        Ok(Self {
            ox: bounds.x0,
            oy: bounds.y0,
            width,
            height,
            pixels: vec![fill; pixel_count],
        })
    }

    pub(super) fn bounds(&self) -> Option<PixelBounds> {
        PixelBounds::new(
            self.ox,
            self.oy,
            self.ox.saturating_add(self.width),
            self.oy.saturating_add(self.height),
        )
    }

    pub(super) fn clamp_region(
        &self,
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
    ) -> Option<(u32, u32, u32, u32)> {
        let bounds = self
            .bounds()?
            .intersection(PixelBounds { x0, y0, x1, y1 })?;
        Some((bounds.x0, bounds.y0, bounds.x1, bounds.y1))
    }

    fn index(&self, x: u32, y: u32) -> Option<usize> {
        let lx = x.checked_sub(self.ox)?;
        let ly = y.checked_sub(self.oy)?;
        if lx >= self.width || ly >= self.height {
            return None;
        }
        Some((ly as usize) * (self.width as usize) + (lx as usize))
    }

    pub(super) fn pixel(&self, x: u32, y: u32) -> Option<PremulLinearColor> {
        let idx = self.index(x, y)?;
        self.pixels.get(idx).copied()
    }

    pub(super) fn set_pixel(&mut self, x: u32, y: u32, color: PremulLinearColor) {
        if let Some(idx) = self.index(x, y) {
            self.pixels[idx] = color;
        }
    }

    pub(super) fn blend_pixel(&mut self, x: u32, y: u32, color: PremulLinearColor) {
        if let Some(idx) = self.index(x, y) {
            self.pixels[idx] = composite_srgb(color, self.pixels[idx]);
        }
    }

    #[inline]
    pub(super) fn blend_pixel_with(
        &mut self,
        x: u32,
        y: u32,
        color: PremulLinearColor,
        blender: &mut SrgbBlender,
    ) {
        if let Some(idx) = self.index(x, y) {
            self.pixels[idx] = blender.blend(color, self.pixels[idx]);
        }
    }
}

fn union_bounds(slot: &mut Option<PixelBounds>, add: Option<PixelBounds>) {
    if let Some(add) = add {
        *slot = Some(match *slot {
            Some(existing) => existing.union(add),
            None => add,
        });
    }
}

fn effective_rect_bounds(
    rect: Rect,
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Option<PixelBounds> {
    if rect.is_empty() {
        return None;
    }
    let effective = if let Some(clip) = clip {
        rect.intersection(clip)?
    } else {
        rect
    };
    let (x0, y0, x1, y1) = effective.pixel_bounds(width, height)?;
    PixelBounds::new(x0, y0, x1, y1)
}

/// Pixels decoration lines can touch, with a pixel around them for
/// anti-aliased edges.
pub(super) fn text_line_bounds(
    lines: &LineSet,
    span: &LineSpan,
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Option<PixelBounds> {
    let bounds = lines.bounds(span)?;
    let padded = Rect {
        x0: bounds.x0 - 1.0,
        y0: bounds.y0 - 1.0,
        x1: bounds.x1 + 1.0,
        y1: bounds.y1 + 1.0,
    };
    effective_rect_bounds(padded, clip, width, height)
}

fn path_pixel_bounds(
    path: &Path,
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Option<PixelBounds> {
    let bounds = path.control_bounds()?;
    // Guard against 1-ULP De Casteljau subdivision rounding at bounds edges.
    let padded = Rect {
        x0: bounds.x0 - 1.0,
        y0: bounds.y0 - 1.0,
        x1: bounds.x1 + 1.0,
        y1: bounds.y1 + 1.0,
    };
    let effective = if let Some(clip) = clip {
        padded.intersection(clip)?
    } else {
        padded
    };
    let (x0, y0, x1, y1) = effective.pixel_bounds(width, height)?;
    PixelBounds::new(x0, y0, x1, y1)
}

pub(super) fn backdrop_bounds(
    rect: Rect,
    filters: &[crate::scene::LayerFilter],
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Option<(PixelBounds, PixelBounds)> {
    if rect.is_empty() || filters.is_empty() {
        return None;
    }
    let dst = effective_rect_bounds(rect, clip, width, height)?;
    let max_blur = filters
        .iter()
        .filter_map(|f| match f {
            crate::scene::LayerFilter::Blur { radius } => Some(*radius),
            _ => None,
        })
        .fold(0.0_f32, f32::max);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let pad = if max_blur >= 0.5 {
        (max_blur * 1.5).ceil().min(96.0) as u32
    } else {
        0
    };
    Some((dst, dst.expand(pad, width, height)))
}

pub(super) fn command_pixel_bounds(
    command: &DisplayCommand,
    width: u32,
    height: u32,
) -> Result<(Option<PixelBounds>, bool), RasterError> {
    match command {
        DisplayCommand::SolidRect { rect, color, clip } => {
            let bounds = (color.a > 0.0)
                .then(|| effective_rect_bounds(*rect, *clip, width, height))
                .flatten();
            Ok((bounds, false))
        }
        DisplayCommand::TextLines { lines, span, clip } => {
            Ok((text_line_bounds(lines, span, *clip, width, height), false))
        }
        DisplayCommand::LinearGradientRect { rect, clip, .. } => {
            Ok((effective_rect_bounds(*rect, *clip, width, height), false))
        }
        DisplayCommand::FillPath {
            path, color, clip, ..
        } => {
            let bounds = (color.a > 0.0)
                .then(|| path_pixel_bounds(path, *clip, width, height))
                .flatten();
            Ok((bounds, false))
        }
        DisplayCommand::FillGradient { path, clip, .. } => {
            Ok((path_pixel_bounds(path, *clip, width, height), false))
        }
        DisplayCommand::GlyphRun {
            glyphs,
            color,
            clip,
        } => {
            if color.a <= 0.0 {
                return Ok((None, false));
            }
            let mut placed = Vec::new();
            for glyph in glyphs {
                if let Some(span) = place_glyph(glyph, *clip, width, height)? {
                    placed.push(span);
                }
            }
            let bounds =
                union_span(&placed).and_then(|(x0, y0, x1, y1)| PixelBounds::new(x0, y0, x1, y1));
            Ok((bounds, false))
        }
        DisplayCommand::Image {
            rect,
            opacity,
            clip,
            ..
        }
        | DisplayCommand::RepeatedImage {
            rect,
            opacity,
            clip,
            ..
        }
        | DisplayCommand::ProjectedImage {
            rect,
            opacity,
            clip,
            ..
        } => {
            let bounds = (*opacity > 0.0)
                .then(|| effective_rect_bounds(*rect, *clip, width, height))
                .flatten();
            Ok((bounds, false))
        }
        DisplayCommand::BackdropFilter {
            rect,
            filters,
            clip,
            ..
        } => {
            let read_bounds =
                backdrop_bounds(*rect, filters, *clip, width, height).map(|(_, src)| src);
            Ok((read_bounds, true))
        }
        DisplayCommand::BeginLayer
        | DisplayCommand::EndLayer { .. }
        | DisplayCommand::EndBlendLayer { .. }
        | DisplayCommand::BeginClipLayer
        | DisplayCommand::EndClipLayer { .. }
        | DisplayCommand::BeginAlphaMask
        | DisplayCommand::EndAlphaMask => Ok((None, false)),
    }
}

/// Computes the minimal document-space pixel bounds for each offscreen layer
/// so offscreen allocation and box blurs scale with each layer's content
/// rather than the full viewport canvas.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingLayerKind {
    Effect,
    Clip,
    AlphaMask,
}

struct PendingLayer {
    begin_idx: usize,
    kind: PendingLayerKind,
    drawn: Option<PixelBounds>,
    has_backdrop: bool,
}

fn push_pending_layer(stack: &mut Vec<PendingLayer>, begin_idx: usize, kind: PendingLayerKind) {
    stack.push(PendingLayer {
        begin_idx,
        kind,
        drawn: None,
        has_backdrop: false,
    });
}

fn pop_pending_layer(
    stack: &mut Vec<PendingLayer>,
    expected: PendingLayerKind,
    label: &str,
) -> Result<PendingLayer, RasterError> {
    let Some(top) = stack.pop() else {
        return Err(RasterError::Validation(format!(
            "{label} layer ended before it began"
        )));
    };
    if top.kind != expected {
        return Err(RasterError::Validation(format!(
            "{label} layer ended a mismatched layer"
        )));
    }
    Ok(top)
}

pub(super) fn compute_layer_bounds(
    commands: &[DisplayCommand],
    width: u32,
    height: u32,
) -> Result<Vec<Option<PixelBounds>>, RasterError> {
    let mut result = vec![None; commands.len()];
    let mut stack: Vec<PendingLayer> = Vec::new();
    for (idx, command) in commands.iter().enumerate() {
        match command {
            DisplayCommand::BeginLayer => {
                push_pending_layer(&mut stack, idx, PendingLayerKind::Effect);
            }
            DisplayCommand::BeginClipLayer => {
                push_pending_layer(&mut stack, idx, PendingLayerKind::Clip);
            }
            DisplayCommand::BeginAlphaMask => {
                push_pending_layer(&mut stack, idx, PendingLayerKind::AlphaMask);
            }
            DisplayCommand::EndLayer { opacity, filter }
            | DisplayCommand::EndBlendLayer {
                opacity, filter, ..
            } => {
                let top = pop_pending_layer(&mut stack, PendingLayerKind::Effect, "opacity")?;
                let (left, top_pad, right, bottom) = match *filter {
                    crate::scene::LayerFilter::Blur { radius } => {
                        let box_radius = blur_box_radius(radius)?;
                        let pad = u32::try_from(box_radius.saturating_mul(3)).unwrap_or(u32::MAX);
                        (pad, pad, pad, pad)
                    }
                    crate::scene::LayerFilter::DropShadow { dx, dy, blur, .. } => {
                        let box_radius = blur_box_radius(blur)?;
                        let pad = u32::try_from(box_radius.saturating_mul(3)).unwrap_or(u32::MAX);
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let lx = (-dx).max(0.0).ceil() as u32;
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let rx = dx.max(0.0).ceil() as u32;
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let ty = (-dy).max(0.0).ceil() as u32;
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let by = dy.max(0.0).ceil() as u32;
                        (
                            pad.saturating_add(lx),
                            pad.saturating_add(ty),
                            pad.saturating_add(rx),
                            pad.saturating_add(by),
                        )
                    }
                    _ => (0, 0, 0, 0),
                };
                let mut effective = if *opacity <= 0.0 {
                    None
                } else {
                    top.drawn
                        .map(|b| b.expand_sides(left, top_pad, right, bottom, width, height))
                };
                // An operator that erases the backdrop outside its source
                // composites over everything the backdrop has drawn.
                if let DisplayCommand::EndBlendLayer { blend_mode, .. } = command
                    && blend_mode.erases_uncovered_backdrop()
                    && let Some(parent) = stack.last()
                {
                    union_bounds(&mut effective, parent.drawn);
                }
                result[top.begin_idx] = effective;
                if let Some(parent) = stack.last_mut() {
                    union_bounds(&mut parent.drawn, effective);
                }
            }
            DisplayCommand::EndClipLayer { path, clip, .. } => {
                let top = pop_pending_layer(&mut stack, PendingLayerKind::Clip, "clip")?;
                let clip_bounds = path_pixel_bounds(path, *clip, width, height);
                let clipped = top
                    .drawn
                    .and_then(|d| clip_bounds.and_then(|c| d.intersection(c)));
                result[top.begin_idx] = if top.has_backdrop { top.drawn } else { clipped };
                if let Some(parent) = stack.last_mut() {
                    union_bounds(&mut parent.drawn, clipped);
                }
            }
            DisplayCommand::EndAlphaMask => {
                let top = pop_pending_layer(&mut stack, PendingLayerKind::AlphaMask, "alpha mask")?;
                result[top.begin_idx] = top.drawn;
            }
            drawn_cmd => {
                if let Some(top) = stack.last_mut() {
                    let (bounds, is_backdrop) = command_pixel_bounds(drawn_cmd, width, height)?;
                    union_bounds(&mut top.drawn, bounds);
                    top.has_backdrop |= is_backdrop;
                }
            }
        }
    }
    if !stack.is_empty() {
        return Err(RasterError::Validation(
            "opacity layer was not closed".into(),
        ));
    }
    Ok(result)
}
pub(super) fn current_frame(stack: &mut [LayerSurface]) -> Result<&mut LayerSurface, RasterError> {
    stack
        .last_mut()
        .ok_or_else(|| RasterError::Validation("raster framebuffer is missing".into()))
}

pub(super) fn composite_clip_layer(
    stack: &mut Vec<LayerSurface>,
    path: &crate::path::Path,
    fill_rule: FillRule,
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Result<(), RasterError> {
    if stack.len() < 2 {
        return Err(RasterError::Validation(
            "clip layer ended before it began".into(),
        ));
    }
    let Some(layer) = stack.pop() else {
        return Err(RasterError::Validation(
            "clip layer ended before it began".into(),
        ));
    };
    let Some(parent) = stack.last_mut() else {
        return Err(RasterError::Validation(
            "clip layer ended before it began".into(),
        ));
    };
    let Some(region) = layer
        .bounds()
        .and_then(|lb| lb.intersection(parent.bounds()?))
    else {
        return Ok(());
    };
    let segments = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
    visit_path_coverage(
        &segments,
        fill_rule,
        clip,
        width,
        height,
        Some(region),
        |x, y, coverage| {
            let src = layer.pixel(x, y).unwrap_or_else(transparent);
            if src.a > 0.0 {
                parent.blend_pixel(x, y, src.scaled_coverage(coverage));
            }
            Ok(())
        },
    )
}

pub(super) fn composite_alpha_mask(stack: &mut Vec<LayerSurface>) -> Result<(), RasterError> {
    if stack.len() < 2 {
        return Err(RasterError::Validation(
            "alpha mask layer ended before it began".into(),
        ));
    }
    let Some(mask) = stack.pop() else {
        return Err(RasterError::Validation(
            "alpha mask layer ended before it began".into(),
        ));
    };
    let Some(target) = stack.last_mut() else {
        return Err(RasterError::Validation(
            "alpha mask layer ended before it began".into(),
        ));
    };
    let Some(tb) = target.bounds() else {
        return Ok(());
    };
    for y in tb.y0..tb.y1 {
        for x in tb.x0..tb.x1 {
            let ma = mask.pixel(x, y).map_or(0.0, |p| p.a.clamp(0.0, 1.0));
            if let Some(src) = target.pixel(x, y) {
                target.set_pixel(
                    x,
                    y,
                    PremulLinearColor {
                        r: src.r * ma,
                        g: src.g * ma,
                        b: src.b * ma,
                        a: src.a * ma,
                    },
                );
            }
        }
    }
    Ok(())
}

pub(super) fn composite_top_layer(
    stack: &mut Vec<LayerSurface>,
    opacity: f32,
    filter: crate::scene::LayerFilter,
    blend_mode: BlendMode,
    blender: &mut SrgbBlender,
) -> Result<(), RasterError> {
    if stack.len() < 2 {
        return Err(RasterError::Validation(
            "opacity layer ended before it began".into(),
        ));
    }
    let Some(mut layer) = stack.pop() else {
        return Err(RasterError::Validation(
            "opacity layer ended before it began".into(),
        ));
    };
    let Some(parent) = stack.last_mut() else {
        return Err(RasterError::Validation(
            "opacity layer ended before it began".into(),
        ));
    };
    if opacity <= 0.0 {
        return Ok(());
    }
    let Some(region) = layer
        .bounds()
        .and_then(|lb| lb.intersection(parent.bounds()?))
    else {
        return Ok(());
    };
    // Layer-wide filters (`blur()`, `drop-shadow()`) read the whole composited
    // layer before the per-pixel composite (Filter Effects 1 §§8.3, 9).
    let per_pixel_filter = match filter {
        crate::scene::LayerFilter::Blur { radius } => {
            blur_layer(&mut layer.pixels, layer.width, layer.height, radius)?;
            crate::scene::LayerFilter::None
        }
        crate::scene::LayerFilter::DropShadow {
            dx,
            dy,
            blur,
            color,
        } => {
            apply_drop_shadow(&mut layer, dx, dy, blur, color)?;
            crate::scene::LayerFilter::None
        }
        other => other,
    };
    let region_w = (region.x1 - region.x0) as usize;
    let src_stride = layer.width as usize;
    let dst_stride = parent.width as usize;
    let src_x_off = (region.x0 - layer.ox) as usize;
    let dst_x_off = (region.x0 - parent.ox) as usize;
    let no_filter = per_pixel_filter == crate::scene::LayerFilter::None;
    for y in region.y0..region.y1 {
        let src_start = ((y - layer.oy) as usize) * src_stride + src_x_off;
        let dst_start = ((y - parent.oy) as usize) * dst_stride + dst_x_off;
        let src_row = &layer.pixels[src_start..src_start + region_w];
        let dst_row = &mut parent.pixels[dst_start..dst_start + region_w];
        for (&src, dst) in src_row.iter().zip(dst_row.iter_mut()) {
            let filtered = if no_filter {
                src
            } else {
                apply_layer_filter(src, per_pixel_filter)
            };
            if filtered.a <= 0.0 && !blend_mode.erases_uncovered_backdrop() {
                continue;
            }
            let scaled = PremulLinearColor {
                r: filtered.r * opacity,
                g: filtered.g * opacity,
                b: filtered.b * opacity,
                a: filtered.a * opacity,
            };
            *dst = if blend_mode == BlendMode::Normal {
                blender.blend(scaled, *dst)
            } else if let Some(factors) = blend_mode.porter_duff(scaled.a, dst.a) {
                composite_porter_duff(scaled, *dst, factors)
            } else {
                composite_blend_srgb(scaled, *dst, blend_mode)
            };
        }
    }
    Ok(())
}

/// Adds `src` and `dst` in the fractions a Porter-Duff operator keeps of each,
/// on premultiplied gamma-encoded sRGB as source-over composites here.
///
/// Spec: Compositing and Blending Level 1 §9.1.
fn composite_porter_duff(
    src: PremulLinearColor,
    dst: PremulLinearColor,
    (source_part, backdrop_part): (f32, f32),
) -> PremulLinearColor {
    let sa = src.a.clamp(0.0, 1.0);
    let da = dst.a.clamp(0.0, 1.0);
    let out_a = (sa * source_part + da * backdrop_part).min(1.0);
    if out_a <= 0.0 {
        return transparent();
    }
    let premultiplied = |channel: f32, alpha: f32| {
        if alpha <= 0.0 {
            0.0
        } else {
            srgb_encode(channel / alpha).clamp(0.0, 1.0) * alpha
        }
    };
    let mix = |source: f32, backdrop: f32| {
        let sum =
            premultiplied(source, sa) * source_part + premultiplied(backdrop, da) * backdrop_part;
        srgb_decode((sum / out_a).clamp(0.0, 1.0)) * out_a
    };
    PremulLinearColor {
        r: mix(src.r, dst.r),
        g: mix(src.g, dst.g),
        b: mix(src.b, dst.b),
        a: out_a,
    }
}

/// Composites `src` over `dst` in gamma-encoded sRGB using CSS Compositing and
/// Blending Level 1 §5.1 general blend compositing:
/// `Cr = (1 - ab) * Cs + ab * B(Cb, Cs)`.
fn composite_blend_srgb(
    src: PremulLinearColor,
    dst: PremulLinearColor,
    mode: BlendMode,
) -> PremulLinearColor {
    if src.a <= 0.0 {
        return dst;
    }
    if dst.a <= 0.0 {
        let sa = src.a.clamp(0.0, 1.0);
        return PremulLinearColor {
            r: src.r.clamp(0.0, sa),
            g: src.g.clamp(0.0, sa),
            b: src.b.clamp(0.0, sa),
            a: sa,
        };
    }
    let sa = src.a.clamp(0.0, 1.0);
    let da = dst.a.clamp(0.0, 1.0);
    let inv_src_a = 1.0 / sa;
    let inv_dst_a = 1.0 / da;
    let cs = (
        srgb_encode(src.r * inv_src_a).clamp(0.0, 1.0),
        srgb_encode(src.g * inv_src_a).clamp(0.0, 1.0),
        srgb_encode(src.b * inv_src_a).clamp(0.0, 1.0),
    );
    let cb = (
        srgb_encode(dst.r * inv_dst_a).clamp(0.0, 1.0),
        srgb_encode(dst.g * inv_dst_a).clamp(0.0, 1.0),
        srgb_encode(dst.b * inv_dst_a).clamp(0.0, 1.0),
    );
    let b = blend_srgb(cb, cs, mode);
    let cr = (
        (1.0 - da) * cs.0 + da * b.0,
        (1.0 - da) * cs.1 + da * b.1,
        (1.0 - da) * cs.2 + da * b.2,
    );
    let dst_weight = da * (1.0 - sa);
    let out_a = sa + dst_weight;
    if out_a <= 0.0 {
        return transparent();
    }
    let inv_out_a = 1.0 / out_a;
    let out_r = (cr.0 * sa + cb.0 * dst_weight) * inv_out_a;
    let out_g = (cr.1 * sa + cb.1 * dst_weight) * inv_out_a;
    let out_b = (cr.2 * sa + cb.2 * dst_weight) * inv_out_a;
    PremulLinearColor {
        r: srgb_decode(out_r.clamp(0.0, 1.0)) * out_a,
        g: srgb_decode(out_g.clamp(0.0, 1.0)) * out_a,
        b: srgb_decode(out_b.clamp(0.0, 1.0)) * out_a,
        a: out_a,
    }
}

/// A transparent premultiplied linear color.
pub(super) fn transparent() -> PremulLinearColor {
    PremulLinearColor {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    }
}
