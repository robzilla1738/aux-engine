//! CSS `border-image` 9-slice resolution and painting.
//!
//! Spec: CSS Backgrounds and Borders Module Level 3 §6 (`border-image-source`,
//! `border-image-slice`, `border-image-width`, `border-image-outset`,
//! `border-image-repeat`, and `border-image` shorthand).

use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::ComponentValue;
use ae_css::parser::trim_whitespace_slice;
use ae_css::tokenizer::Token;
use ae_css::values::{LengthPercentage, ValueContext};
use ae_raster::{Image, LinearColor};
use ae_style::ComputedStyle;
use ae_style::computed::PropertyValue;

use super::super::BuildDiagnostics;
use super::Edges;
use super::background::{first_url, resolve_bg_len_pct};
use super::border::BorderSide;
use super::mask::local_gradient_command;
use super::{BoxRect, Corners, gradient};
use crate::display::{DisplayItem, DisplayItemKind, ImagePaintStore, ImageTile};
use crate::properties::{EffectNodeId, ScrollNodeId, TransformNodeId};

const MAX_BORDER_IMAGE_GRAD_DIM: u32 = 512;
const MAX_EDGE_TILES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepeatMode {
    Stretch,
    Repeat,
    Round,
    Space,
}

#[derive(Debug, Clone, Copy)]
enum SliceValue {
    Number(f64),
    Percent(f64),
}

#[derive(Debug, Clone, Copy)]
enum WidthValue {
    Auto,
    Number(f64),
    Length(f64),
    Percent(f64),
}

#[derive(Debug, Clone, Copy)]
enum OutsetValue {
    Number(f64),
    Length(f64),
}

struct BorderImageSpec {
    source: Arc<Image>,
    slices: [SliceValue; 4],
    fill: bool,
    widths: [WidthValue; 4],
    outsets: [OutsetValue; 4],
    repeat_x: RepeatMode,
    repeat_y: RepeatMode,
}

/// Emits 9-slice `border-image` tiles if `border-image-source` (or the
/// `border-image` shorthand) resolves to an image or gradient.
///
/// Returns `true` when `border-image` replaced regular border painting
/// (CSS Backgrounds 3 §6.1), or `false` to fall back to regular border styles.
pub(super) fn emit_border_image(
    rect: BoxRect,
    sides: Edges<Option<BorderSide>>,
    computed: &ComputedStyle,
    slot: NodeSlot,
    images: Option<&ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) -> bool {
    if rect.is_empty() {
        return false;
    }
    let Some(spec) = resolve_spec(rect, computed, images) else {
        return false;
    };
    let border_widths = [
        sides.top.map_or(0.0, |s| s.width),
        sides.right.map_or(0.0, |s| s.width),
        sides.bottom.map_or(0.0, |s| s.width),
        sides.left.map_or(0.0, |s| s.width),
    ];
    let outsets = [
        resolve_outset(spec.outsets[0], border_widths[0]),
        resolve_outset(spec.outsets[1], border_widths[1]),
        resolve_outset(spec.outsets[2], border_widths[2]),
        resolve_outset(spec.outsets[3], border_widths[3]),
    ];
    let area = BoxRect {
        x0: rect.x0 - outsets[3],
        y0: rect.y0 - outsets[0],
        x1: rect.x1 + outsets[1],
        y1: rect.y1 + outsets[2],
    };
    let iw = spec.source.width;
    let ih = spec.source.height;
    let mut st = resolve_slice(spec.slices[0], ih).min(ih);
    let mut sr = resolve_slice(spec.slices[1], iw).min(iw);
    let mut sb = resolve_slice(spec.slices[2], ih).min(ih);
    let mut sl = resolve_slice(spec.slices[3], iw).min(iw);
    // Clamp overlapping opposite slices proportionally (CSS Backgrounds 3 §6.2).
    if sl + sr > iw {
        let scale = f64::from(iw) / f64::from(sl + sr);
        sl = (f64::from(sl) * scale).floor() as u32;
        sr = iw.saturating_sub(sl);
    }
    if st + sb > ih {
        let scale = f64::from(ih) / f64::from(st + sb);
        st = (f64::from(st) * scale).floor() as u32;
        sb = ih.saturating_sub(st);
    }
    let mut wt = resolve_width(spec.widths[0], border_widths[0], area.height(), st);
    let mut wr = resolve_width(spec.widths[1], border_widths[1], area.width(), sr);
    let mut wb = resolve_width(spec.widths[2], border_widths[2], area.height(), sb);
    let mut wl = resolve_width(spec.widths[3], border_widths[3], area.width(), sl);
    // Scale overlapping border-image widths proportionally (CSS Backgrounds 3 §6.3).
    let mut wf = 1.0_f64;
    if wl + wr > area.width() && wl + wr > 0.0 {
        wf = wf.min(area.width() / (wl + wr));
    }
    if wt + wb > area.height() && wt + wb > 0.0 {
        wf = wf.min(area.height() / (wt + wb));
    }
    wt *= wf;
    wr *= wf;
    wb *= wf;
    wl *= wf;

    let mid_src_w = iw.saturating_sub(sl + sr);
    let mid_src_h = ih.saturating_sub(st + sb);
    let mid_left = area.x0 + wl;
    let mid_top = area.y0 + wt;
    let mid_right = area.x1 - wr;
    let mid_bottom = area.y1 - wb;

    // Corners (never tiled).
    emit_crop_tile(
        &spec.source,
        0,
        0,
        sl,
        st,
        BoxRect {
            x0: area.x0,
            y0: area.y0,
            x1: mid_left,
            y1: mid_top,
        },
        slot,
        diagnostics,
        items,
    );
    emit_crop_tile(
        &spec.source,
        iw - sr,
        0,
        sr,
        st,
        BoxRect {
            x0: mid_right,
            y0: area.y0,
            x1: area.x1,
            y1: mid_top,
        },
        slot,
        diagnostics,
        items,
    );
    emit_crop_tile(
        &spec.source,
        iw - sr,
        ih - sb,
        sr,
        sb,
        BoxRect {
            x0: mid_right,
            y0: mid_bottom,
            x1: area.x1,
            y1: area.y1,
        },
        slot,
        diagnostics,
        items,
    );
    emit_crop_tile(
        &spec.source,
        0,
        ih - sb,
        sl,
        sb,
        BoxRect {
            x0: area.x0,
            y0: mid_bottom,
            x1: mid_left,
            y1: area.y1,
        },
        slot,
        diagnostics,
        items,
    );

    // Top and bottom edges.
    emit_tiled_edge(
        &spec.source,
        sl,
        0,
        mid_src_w,
        st,
        BoxRect {
            x0: mid_left,
            y0: area.y0,
            x1: mid_right,
            y1: mid_top,
        },
        true,
        spec.repeat_x,
        slot,
        diagnostics,
        items,
    );
    emit_tiled_edge(
        &spec.source,
        sl,
        ih - sb,
        mid_src_w,
        sb,
        BoxRect {
            x0: mid_left,
            y0: mid_bottom,
            x1: mid_right,
            y1: area.y1,
        },
        true,
        spec.repeat_x,
        slot,
        diagnostics,
        items,
    );
    // Left and right edges.
    emit_tiled_edge(
        &spec.source,
        0,
        st,
        sl,
        mid_src_h,
        BoxRect {
            x0: area.x0,
            y0: mid_top,
            x1: mid_left,
            y1: mid_bottom,
        },
        false,
        spec.repeat_y,
        slot,
        diagnostics,
        items,
    );
    emit_tiled_edge(
        &spec.source,
        iw - sr,
        st,
        sr,
        mid_src_h,
        BoxRect {
            x0: mid_right,
            y0: mid_top,
            x1: area.x1,
            y1: mid_bottom,
        },
        false,
        spec.repeat_y,
        slot,
        diagnostics,
        items,
    );
    // Optional center fill.
    if spec.fill {
        emit_crop_tile(
            &spec.source,
            sl,
            st,
            mid_src_w,
            mid_src_h,
            BoxRect {
                x0: mid_left,
                y0: mid_top,
                x1: mid_right,
                y1: mid_bottom,
            },
            slot,
            diagnostics,
            items,
        );
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn emit_crop_tile(
    source: &Image,
    sx: u32,
    sy: u32,
    sw: u32,
    sh: u32,
    dst: BoxRect,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    if sw == 0 || sh == 0 || dst.is_empty() {
        return;
    }
    if let Some(sub) = crop_image(source, sx, sy, sw, sh)
        && let Some(r) = dst.raster()
    {
        items.push(DisplayItem {
            node: slot,
            kind: DisplayItemKind::Image(ImageTile {
                rect: r,
                image: Arc::new(sub),
            }),
            transform: TransformNodeId::ROOT,
            clip: None,
            effect: EffectNodeId::ROOT,
            scroll: ScrollNodeId::ROOT,
        });
        diagnostics.border_items += 1;
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_tiled_edge(
    source: &Image,
    sx: u32,
    sy: u32,
    sw: u32,
    sh: u32,
    dst: BoxRect,
    horizontal: bool,
    mode: RepeatMode,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    if sw == 0 || sh == 0 || dst.is_empty() {
        return;
    }
    let Some(sub) = crop_image(source, sx, sy, sw, sh) else {
        return;
    };
    let tile = Arc::new(sub);
    let span = if horizontal {
        dst.width()
    } else {
        dst.height()
    };
    let cross = if horizontal {
        dst.height()
    } else {
        dst.width()
    };
    let natural = if horizontal {
        cross * (f64::from(sw) / f64::from(sh))
    } else {
        cross * (f64::from(sh) / f64::from(sw))
    };
    if mode == RepeatMode::Stretch || !natural.is_finite() || natural <= 0.5 {
        if let Some(r) = dst.raster() {
            items.push(DisplayItem {
                node: slot,
                kind: DisplayItemKind::Image(ImageTile {
                    rect: r,
                    image: tile,
                }),
                transform: TransformNodeId::ROOT,
                clip: None,
                effect: EffectNodeId::ROOT,
                scroll: ScrollNodeId::ROOT,
            });
            diagnostics.border_items += 1;
        }
        return;
    }
    let (count, step, tile_size) = match mode {
        RepeatMode::Round => {
            let n = (span / natural).round().max(1.0).min(MAX_EDGE_TILES as f64);
            let s = span / n;
            (n as usize, s, s)
        }
        RepeatMode::Space => {
            let n = (span / natural).floor().max(1.0).min(MAX_EDGE_TILES as f64);
            if n <= 1.0 {
                (1, span, natural.min(span))
            } else {
                let gap = ((span - n * natural) / (n - 1.0)).max(0.0);
                (n as usize, natural + gap, natural)
            }
        }
        RepeatMode::Repeat => {
            let n = (span / natural).ceil().clamp(1.0, MAX_EDGE_TILES as f64);
            (n as usize, natural, natural)
        }
        RepeatMode::Stretch => (1, span, span),
    };
    let start_off = if matches!(mode, RepeatMode::Repeat) {
        (span - (count as f64) * tile_size) * 0.5
    } else {
        0.0
    };
    for i in 0..count {
        let pos = start_off + (i as f64) * step;
        let tile_rect = if horizontal {
            let x0 = (dst.x0 + pos).max(dst.x0);
            let x1 = (dst.x0 + pos + tile_size).min(dst.x1);
            BoxRect {
                x0,
                y0: dst.y0,
                x1,
                y1: dst.y1,
            }
        } else {
            let y0 = (dst.y0 + pos).max(dst.y0);
            let y1 = (dst.y0 + pos + tile_size).min(dst.y1);
            BoxRect {
                x0: dst.x0,
                y0,
                x1: dst.x1,
                y1,
            }
        };
        if !tile_rect.is_empty()
            && let Some(r) = tile_rect.raster()
        {
            items.push(DisplayItem {
                node: slot,
                kind: DisplayItemKind::Image(ImageTile {
                    rect: r,
                    image: Arc::clone(&tile),
                }),
                transform: TransformNodeId::ROOT,
                clip: None,
                effect: EffectNodeId::ROOT,
                scroll: ScrollNodeId::ROOT,
            });
            diagnostics.border_items += 1;
        }
    }
}

fn resolve_spec(
    rect: BoxRect,
    computed: &ComputedStyle,
    images: Option<&ImagePaintStore>,
) -> Option<BorderImageSpec> {
    let ctx = gradient::gradient_value_context(computed);
    let source = resolve_source(rect, computed, images, &ctx)?;
    let (slices, fill) = resolve_slices(computed);
    let widths = resolve_widths(computed, &ctx);
    let outsets = resolve_outsets(computed, &ctx);
    let (repeat_x, repeat_y) = resolve_repeats(computed);
    Some(BorderImageSpec {
        source,
        slices,
        fill,
        widths,
        outsets,
        repeat_x,
        repeat_y,
    })
}

fn resolve_source(
    rect: BoxRect,
    computed: &ComputedStyle,
    images: Option<&ImagePaintStore>,
    ctx: &ValueContext,
) -> Option<Arc<Image>> {
    for prop in ["border-image-source", "border-image"] {
        let Some(val) = computed.get(prop) else {
            continue;
        };
        if let PropertyValue::Keyword(kw) = val
            && kw.eq_ignore_ascii_case("none")
        {
            return None;
        }
        if let PropertyValue::Tokens(tokens) = val {
            if let Some(url) = first_url(tokens) {
                let store = images?;
                let key = store.resolve_url.as_ref()?(&url)?;
                let img = store.pixels(&key, computed)?;
                return (img.width > 0 && img.height > 0).then(|| Arc::clone(img));
            }
            for comp in tokens {
                if let ComponentValue::Function { name, .. } = comp
                    && gradient::is_image_function(name)
                {
                    let rw = rect
                        .width()
                        .round()
                        .clamp(1.0, f64::from(MAX_BORDER_IMAGE_GRAD_DIM))
                        as u32;
                    let rh = rect
                        .height()
                        .round()
                        .clamp(1.0, f64::from(MAX_BORDER_IMAGE_GRAD_DIM))
                        as u32;
                    let local_box = BoxRect {
                        x0: 0.0,
                        y0: 0.0,
                        x1: f64::from(rw),
                        y1: f64::from(rh),
                    };
                    let layer = std::slice::from_ref(comp);
                    if let gradient::LayerResult::Gradient(resolved) =
                        gradient::resolve_single_layer(
                            layer,
                            false,
                            local_box,
                            computed.current_color(),
                            ctx,
                        )
                    {
                        let cmd = local_gradient_command(
                            local_box,
                            Corners::default(),
                            resolved,
                            rw,
                            rh,
                            1.0,
                            1.0,
                        )?;
                        let scene = ae_raster::DisplayScene::new(
                            rw,
                            rh,
                            LinearColor::TRANSPARENT,
                            vec![cmd],
                        )
                        .ok()?;
                        let img = ae_raster::CpuRasterizer::new().rasterize(&scene).ok()?;
                        return Some(Arc::new(img));
                    }
                }
            }
        }
    }
    None
}

fn resolve_slices(computed: &ComputedStyle) -> ([SliceValue; 4], bool) {
    let default = ([SliceValue::Percent(100.0); 4], false);
    let Some(val) = computed.get("border-image-slice") else {
        return default;
    };
    let tokens = match val {
        PropertyValue::Number(n) => {
            return ([SliceValue::Number((*n).max(0.0)); 4], false);
        }
        PropertyValue::Percentage(p) => {
            return ([SliceValue::Percent((*p).max(0.0)); 4], false);
        }
        PropertyValue::Tokens(t) => t,
        _ => return default,
    };
    let mut fill = false;
    let mut vals = Vec::new();
    for comp in trim_whitespace_slice(tokens) {
        match comp {
            ComponentValue::PreservedToken(Token::Ident(kw)) if kw.eq_ignore_ascii_case("fill") => {
                fill = true;
            }
            ComponentValue::PreservedToken(Token::Number { value, .. }) if *value >= 0.0 => {
                vals.push(SliceValue::Number(*value));
            }
            ComponentValue::PreservedToken(Token::Percentage { value, .. }) if *value >= 0.0 => {
                vals.push(SliceValue::Percent(*value));
            }
            _ => {}
        }
    }
    (expand_four_vals(&vals, SliceValue::Percent(100.0)), fill)
}

fn resolve_widths(computed: &ComputedStyle, ctx: &ValueContext) -> [WidthValue; 4] {
    let default = [WidthValue::Number(1.0); 4];
    let Some(val) = computed.get("border-image-width") else {
        return default;
    };
    let tokens = match val {
        PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("auto") => {
            return [WidthValue::Auto; 4];
        }
        PropertyValue::Number(n) if *n >= 0.0 => return [WidthValue::Number(*n); 4],
        PropertyValue::Percentage(p) if *p >= 0.0 => return [WidthValue::Percent(*p); 4],
        PropertyValue::LengthPercentage(lp) => {
            return [lp.resolve(ctx).map_or(WidthValue::Number(1.0), |px| {
                WidthValue::Length(px.max(0.0))
            }); 4];
        }
        PropertyValue::Tokens(t) => t,
        _ => return default,
    };
    let mut vals = Vec::new();
    for comp in trim_whitespace_slice(tokens) {
        match comp {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Ident(kw)) if kw.eq_ignore_ascii_case("auto") => {
                vals.push(WidthValue::Auto);
            }
            ComponentValue::PreservedToken(Token::Number { value, .. }) if *value >= 0.0 => {
                vals.push(WidthValue::Number(*value));
            }
            ComponentValue::PreservedToken(Token::Percentage { value, .. }) if *value >= 0.0 => {
                vals.push(WidthValue::Percent(*value));
            }
            other => {
                if let Some(px) = resolve_bg_len_pct(other, 100.0, ctx) {
                    vals.push(WidthValue::Length(px.max(0.0)));
                }
            }
        }
    }
    expand_four_vals(&vals, WidthValue::Number(1.0))
}

fn resolve_outsets(computed: &ComputedStyle, ctx: &ValueContext) -> [OutsetValue; 4] {
    let default = [OutsetValue::Length(0.0); 4];
    let Some(val) = computed.get("border-image-outset") else {
        return default;
    };
    let tokens = match val {
        PropertyValue::Number(n) if *n >= 0.0 => return [OutsetValue::Number(*n); 4],
        PropertyValue::LengthPercentage(lp) => {
            return [lp.resolve(ctx).map_or(OutsetValue::Length(0.0), |px| {
                OutsetValue::Length(px.max(0.0))
            }); 4];
        }
        PropertyValue::Tokens(t) => t,
        _ => return default,
    };
    let mut vals = Vec::new();
    for comp in trim_whitespace_slice(tokens) {
        match comp {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Number { value, .. }) if *value >= 0.0 => {
                vals.push(OutsetValue::Number(*value));
            }
            other => {
                if let Ok(lp) = LengthPercentage::parse(std::slice::from_ref(other))
                    && !matches!(lp, LengthPercentage::Percentage(_))
                    && let Some(px) = lp.resolve(ctx)
                {
                    vals.push(OutsetValue::Length(px.max(0.0)));
                }
            }
        }
    }
    expand_four_vals(&vals, OutsetValue::Length(0.0))
}

fn resolve_repeats(computed: &ComputedStyle) -> (RepeatMode, RepeatMode) {
    let parse_kw = |kw: &str| match kw.to_ascii_lowercase().as_str() {
        "stretch" => Some(RepeatMode::Stretch),
        "repeat" => Some(RepeatMode::Repeat),
        "round" => Some(RepeatMode::Round),
        "space" => Some(RepeatMode::Space),
        _ => None,
    };
    let Some(val) = computed.get("border-image-repeat") else {
        return (RepeatMode::Stretch, RepeatMode::Stretch);
    };
    match val {
        PropertyValue::Keyword(kw) => {
            let m = parse_kw(kw).unwrap_or(RepeatMode::Stretch);
            (m, m)
        }
        PropertyValue::Tokens(tokens) => {
            let modes: Vec<RepeatMode> = trim_whitespace_slice(tokens)
                .iter()
                .filter_map(|c| match c {
                    ComponentValue::PreservedToken(Token::Ident(kw)) => parse_kw(kw),
                    _ => None,
                })
                .collect();
            match modes.as_slice() {
                [h] => (*h, *h),
                [h, v, ..] => (*h, *v),
                [] => (RepeatMode::Stretch, RepeatMode::Stretch),
            }
        }
        _ => (RepeatMode::Stretch, RepeatMode::Stretch),
    }
}

fn expand_four_vals<T: Copy>(vals: &[T], default: T) -> [T; 4] {
    match vals {
        [] => [default; 4],
        [a] => [*a, *a, *a, *a],
        [a, b] => [*a, *b, *a, *b],
        [a, b, c] => [*a, *b, *c, *b],
        [a, b, c, d, ..] => [*a, *b, *c, *d],
    }
}

fn resolve_slice(slice: SliceValue, extent: u32) -> u32 {
    let raw = match slice {
        SliceValue::Number(n) => n,
        SliceValue::Percent(p) => f64::from(extent) * p / 100.0,
    };
    raw.round().clamp(0.0, f64::from(extent)) as u32
}

fn resolve_width(w: WidthValue, border_w: f64, area_extent: f64, slice_px: u32) -> f64 {
    match w {
        WidthValue::Auto => f64::from(slice_px),
        WidthValue::Number(n) => (n * border_w).max(0.0),
        WidthValue::Length(px) => px.max(0.0),
        WidthValue::Percent(p) => (area_extent * p / 100.0).max(0.0),
    }
}

fn resolve_outset(o: OutsetValue, border_w: f64) -> f64 {
    match o {
        OutsetValue::Number(n) => (n * border_w).max(0.0),
        OutsetValue::Length(px) => px.max(0.0),
    }
}

fn crop_image(source: &Image, x: u32, y: u32, w: u32, h: u32) -> Option<Image> {
    if w == 0 || h == 0 || x.checked_add(w)? > source.width || y.checked_add(h)? > source.height {
        return None;
    }
    let sw = source.width as usize;
    let cw = w as usize;
    let mut pixels = Vec::with_capacity(cw.saturating_mul(h as usize).saturating_mul(4));
    for row in y..y + h {
        let off = ((row as usize) * sw + (x as usize)) * 4;
        pixels.extend_from_slice(&source.pixels[off..off + cw * 4]);
    }
    Image::new(w, h, pixels).ok()
}
