use super::super::BuildDiagnostics;
use super::BoxRect;
use super::Corners;
use super::Edges;
use super::ItemClip;
use super::ItemTransform;
use super::Radius;
use super::fill_item;
use super::gradient;
use super::linear_color;
use super::mask::emit_gradient_masked_background;
use super::mask::emit_masked_background;
use super::mask::emit_masked_gradient_layer;
use super::mask::mask_image_url;
use super::rect_path;
use super::rounded_rect_path;
use super::shadow::shrink_corners_by_edges;
use super::svg;
use crate::display::DisplayItem;
use crate::display::DisplayItemKind;
use crate::properties::ClipShape;
use crate::properties::EffectNodeId;
use crate::properties::ScrollNodeId;
use crate::properties::TransformNodeId;
use ae_base::NodeSlot;
use ae_css::ComponentValue;
use ae_css::color::Rgba;
use ae_css::parser::split_top_level_commas;
use ae_css::parser::trim_whitespace_slice;
use ae_css::tokenizer::Token;
use ae_css::values::LengthPercentage;
use ae_css::values::ValueContext;
use ae_layout::Fragment;
use ae_raster::FillRule;
use ae_raster::Path;
use ae_raster::PathBuilder;
use ae_raster::Rect;
use ae_style::ComputedStyle;
use ae_style::computed::PropertyValue;
/// Emits the background item for a box.
///
/// Spec: CSS Backgrounds 3 §3.7 — the initial `background-clip` is `border-box`,
/// so the background covers the border box, clipped by the corner radii. The
/// caller passes the already-resolved background painting area.
#[allow(clippy::too_many_arguments)]
pub(in crate::builder) fn emit_background(
    rect: BoxRect,
    corners: Corners,
    computed: &ComputedStyle,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    clips: &mut Vec<ItemClip>,
    items: &mut Vec<DisplayItem>,
    group_masked: bool,
) {
    let rgba = match background_color(computed) {
        BackgroundColor::Resolved(color) => color,
        BackgroundColor::Transparent => return,
        BackgroundColor::Unresolved => {
            diagnostics.unresolved_backgrounds += 1;
            return;
        }
    };
    if rect.is_empty() {
        diagnostics.empty_backgrounds += 1;
        return;
    }
    let Some(color) = linear_color(rgba) else {
        diagnostics.unresolved_backgrounds += 1;
        return;
    };
    if !group_masked {
        if let Some(mask_url) = mask_image_url(computed) {
            if emit_masked_background(
                rect,
                computed,
                rgba,
                &mask_url,
                slot,
                images,
                diagnostics,
                items,
            ) {
                return;
            }
            diagnostics.unresolved_images += 1;
            return;
        }
        if emit_gradient_masked_background(
            rect,
            corners,
            computed,
            color,
            slot,
            diagnostics,
            clips,
            items,
        ) {
            return;
        }
    }
    if corners.is_zero() {
        let Some(raster) = rect.raster() else {
            diagnostics.invalid_rects += 1;
            return;
        };
        items.push(DisplayItem {
            node: slot,
            kind: DisplayItemKind::SolidRect {
                rect: raster,
                color,
            },
            transform: TransformNodeId::ROOT,
            clip: None,
            effect: EffectNodeId::ROOT,
            scroll: ScrollNodeId::ROOT,
        });
    } else {
        let mut builder = Path::builder();
        if rounded_rect_path(&mut builder, rect, corners, true).is_err() {
            diagnostics.invalid_rects += 1;
            return;
        }
        items.push(fill_item(slot, builder.finish(), color));
    }
    diagnostics.background_items += 1;
}

pub(super) enum BackgroundColor {
    /// Resolved sRGB channels, possibly fully transparent.
    Resolved(Rgba),
    /// `background-color` is absent or explicitly transparent.
    Transparent,
    /// Present but not a resolvable color in this paint phase.
    Unresolved,
}

/// Emits the content image for a replaced box. Resources are keyed by
/// DOM node, while emitted display items retain the fragment slot.
/// Converts a raster rectangle and normalized corner radii into a [`ClipShape`].
///
/// Spec: CSS Backgrounds 3 §5.3 (Corner Clipping).
fn clip_shape_for_corners(rect: Rect, corners: Corners) -> ClipShape {
    if corners.is_zero() {
        return ClipShape::Rect(rect);
    }
    let tl = (corners.top_left.x as f32, corners.top_left.y as f32);
    let tr = (corners.top_right.x as f32, corners.top_right.y as f32);
    let br = (corners.bottom_right.x as f32, corners.bottom_right.y as f32);
    let bl = (corners.bottom_left.x as f32, corners.bottom_left.y as f32);
    if (tl.0 - tl.1).abs() <= f32::EPSILON && tl == tr && tl == br && tl == bl {
        ClipShape::RoundedRect { rect, radius: tl.0 }
    } else {
        ClipShape::EllipticalRoundedRect {
            rect,
            radii: [tl, tr, br, bl],
        }
    }
}

/// Computes the content box and inner content-edge corner radii of a replaced element.
///
/// Spec: CSS Images 3 §4.3 & CSS Backgrounds 3 §5.3.
fn content_box_and_corners(
    rect: BoxRect,
    corners: Corners,
    fragment: &Fragment,
    computed: &ComputedStyle,
    ctx: &ValueContext,
) -> (BoxRect, Corners) {
    let pct_ctx = ValueContext {
        percentage_basis: Some(rect.width()),
        ..*ctx
    };
    let pad = |prop: &str| match computed.get(prop) {
        Some(PropertyValue::LengthPercentage(lp)) => lp.resolve(&pct_ctx).unwrap_or(0.0).max(0.0),
        Some(PropertyValue::Percentage(p)) => (rect.width() * p / 100.0).max(0.0),
        _ => 0.0,
    };
    let inset = Edges {
        top: fragment.border.top + pad("padding-top"),
        right: fragment.border.right + pad("padding-right"),
        bottom: fragment.border.bottom + pad("padding-bottom"),
        left: fragment.border.left + pad("padding-left"),
    };
    let content = rect.inset(inset);
    let content_corners = if corners.is_zero() || content.is_empty() {
        Corners::default()
    } else {
        shrink_corners_by_edges(corners, inset).normalize(content.width(), content.height())
    };
    (content, content_corners)
}

/// Resolves the concrete object size under `object-fit`.
///
/// Spec: CSS Images 3 §4.5.2 (`object-fit`).
fn object_fit_size(
    computed: &ComputedStyle,
    content_w: f64,
    content_h: f64,
    nat_w: f64,
    nat_h: f64,
) -> (f64, f64) {
    let keyword = match computed.get("object-fit") {
        Some(PropertyValue::Keyword(kw)) => kw.as_str(),
        _ => "fill",
    };
    if keyword.eq_ignore_ascii_case("contain") {
        let scale = (content_w / nat_w).min(content_h / nat_h);
        (nat_w * scale, nat_h * scale)
    } else if keyword.eq_ignore_ascii_case("cover") {
        let scale = (content_w / nat_w).max(content_h / nat_h);
        (nat_w * scale, nat_h * scale)
    } else if keyword.eq_ignore_ascii_case("none") {
        (nat_w, nat_h)
    } else if keyword.eq_ignore_ascii_case("scale-down") {
        let scale = (content_w / nat_w).min(content_h / nat_h).min(1.0);
        (nat_w * scale, nat_h * scale)
    } else {
        (content_w, content_h)
    }
}

/// Emits a replaced image (`<img>`) sized by `object-fit` / `object-position`
/// and clipped to the content-box curve.
///
/// Spec: CSS Images 3 §4.5 (`object-fit`, `object-position`), §5 (paint order),
/// and CSS Backgrounds 3 §5.3 (replaced content is always trimmed to the
/// content edge `border-radius` curve).
#[allow(clippy::too_many_arguments)]
pub(in crate::builder) fn emit_element_image(
    rect: BoxRect,
    corners: Corners,
    fragment: &Fragment,
    computed: &ComputedStyle,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
    clips: &mut Vec<ItemClip>,
) {
    let Some(store) = images else {
        return;
    };
    let Some(key) = fragment.node.and_then(|node| store.by_slot.get(&node)) else {
        return;
    };
    let Some(image) = store.by_url.get(key) else {
        diagnostics.unresolved_images += 1;
        return;
    };
    if image.width == 0 || image.height == 0 {
        diagnostics.unresolved_images += 1;
        return;
    }
    let ctx = gradient::gradient_value_context(computed);
    let (content, content_corners) =
        content_box_and_corners(rect, corners, fragment, computed, &ctx);
    if content.is_empty() {
        return;
    }
    let content_w = content.width();
    let content_h = content.height();
    let (dest_w, dest_h) = object_fit_size(
        computed,
        content_w,
        content_h,
        f64::from(image.width),
        f64::from(image.height),
    );
    let default_pos = (0.5 * (content_w - dest_w), 0.5 * (content_h - dest_h));
    let (pos_x, pos_y) = resolve_position_property(
        computed,
        "object-position",
        0,
        default_pos,
        content_w,
        content_h,
        dest_w,
        dest_h,
        &ctx,
    )
    .unwrap_or(default_pos);
    let dest = BoxRect {
        x0: content.x0 + pos_x,
        y0: content.y0 + pos_y,
        x1: content.x0 + pos_x + dest_w,
        y1: content.y0 + pos_y + dest_h,
    };
    let Some(area) = dest.raster() else {
        diagnostics.invalid_rects += 1;
        return;
    };
    let idx = items.len();
    diagnostics.image_items += 1;
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::Image(crate::display::ImageTile {
            rect: area,
            image: std::sync::Arc::clone(image),
        }),
        transform: crate::properties::TransformNodeId::ROOT,
        clip: None,
        effect: crate::properties::EffectNodeId::ROOT,
        scroll: crate::properties::ScrollNodeId::ROOT,
    });
    let overflows = dest.x0 < content.x0 - 1e-3
        || dest.y0 < content.y0 - 1e-3
        || dest.x1 > content.x1 + 1e-3
        || dest.y1 > content.y1 + 1e-3;
    if (!content_corners.is_zero() || overflows)
        && let Some(clip_bounds) = content.raster()
    {
        clips.push(ItemClip {
            shape: clip_shape_for_corners(clip_bounds, content_corners),
            items: idx..idx + 1,
        });
    }
}

/// Spec: SVG 2 §13.4, CSS Masking 1 §5.1, and CSS Backgrounds 3 §5.3. Emit one
/// nonzero path for each shape's clipped area and trim to `border-radius` when
/// rounded. Paint order and opacity remain those of the viewport's existing
/// display-list context.
#[allow(clippy::too_many_arguments)]
pub(in crate::builder) fn emit_svg(
    viewport: BoxRect,
    corners: Corners,
    draws: &[ae_layout::SvgDraw],
    slot: NodeSlot,
    text: &mut super::text::TextDiagnostics,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
    transforms: &mut Vec<ItemTransform>,
) -> Option<ItemClip> {
    let Some(bounds) = viewport.raster() else {
        diagnostics.invalid_rects += 1;
        return None;
    };
    let start = items.len();
    let mut overflows = false;
    let mut draw_idx = 0;
    while draw_idx < draws.len() {
        let fill = match &draws[draw_idx] {
            ae_layout::SvgDraw::Fill(fill) => {
                draw_idx += 1;
                fill
            }
            ae_layout::SvgDraw::Path(path_draw) => {
                if let Some(mask) = &path_draw.mask {
                    let mut group = vec![path_draw.as_ref()];
                    let mut next_idx = draw_idx + 1;
                    while next_idx < draws.len() {
                        if let ae_layout::SvgDraw::Path(next_path) = &draws[next_idx]
                            && next_path.mask.as_ref().is_some_and(|other| {
                                std::sync::Arc::ptr_eq(mask, other) || mask == other
                            })
                        {
                            group.push(next_path.as_ref());
                            next_idx += 1;
                        } else {
                            break;
                        }
                    }
                    if svg::emit_masked_path_group(
                        viewport,
                        bounds,
                        &group,
                        mask,
                        slot,
                        diagnostics,
                        items,
                    ) {
                        overflows = true;
                    }
                    draw_idx = next_idx;
                    continue;
                }
                if svg::emit_path_draw(viewport, path_draw, slot, diagnostics, items) {
                    overflows = true;
                }
                draw_idx += 1;
                continue;
            }
            ae_layout::SvgDraw::Text(run) => {
                // Glyph ink can extend outside its typographic bounds.
                overflows = true;
                let text_start = items.len();
                let fragment = run.placed(viewport.x0, viewport.y0);
                super::text::emit_text(
                    &fragment,
                    slot,
                    Some(&run.style),
                    false,
                    false,
                    false,
                    super::text::Ancestry {
                        underline_right: false,
                        lines: None,
                        line_baseline: None,
                    },
                    text,
                    items,
                );
                if let Some(([rx, ry], angle)) = run.rotation
                    && angle.abs() > 1e-6
                    && text_start < items.len()
                {
                    let cx = viewport.x0 + rx;
                    let cy = viewport.y0 + ry;
                    let cos = angle.cos();
                    let sin = angle.sin();
                    transforms.push(ItemTransform {
                        local: ae_raster::AffineTransform {
                            a: cos as f32,
                            b: sin as f32,
                            c: (-sin) as f32,
                            d: cos as f32,
                            e: (cx - cos * cx + sin * cy) as f32,
                            f: (cy - sin * cx - cos * cy) as f32,
                        },
                        items: text_start..items.len(),
                    });
                }
                draw_idx += 1;
                continue;
            }
        };
        let (ae_layout::SvgPaint::Solid(rgba), None) = (&fill.paint, &fill.lighting) else {
            if let Some(item) = svg::surface(viewport, fill, slot, diagnostics) {
                diagnostics.image_items += 1;
                items.push(item);
            } else {
                diagnostics.unsupported_svg_surfaces += 1;
            }
            continue;
        };
        let Some(color) = linear_color(*rgba) else {
            diagnostics.unresolved_images += 1;
            continue;
        };
        let mut path = Path::builder();
        let mut has_regions = false;
        for region in &fill.regions {
            let mut geometry = region.rect;
            geometry.x += viewport.x0;
            geometry.y += viewport.y0;
            let Some(rect) = BoxRect::from_physical(geometry) else {
                diagnostics.invalid_rects += 1;
                continue;
            };
            overflows |= rect.x0 < viewport.x0
                || rect.y0 < viewport.y0
                || rect.x1 > viewport.x1
                || rect.y1 > viewport.y1;
            let corners = Corners::all(Radius {
                x: region.rx,
                y: region.ry,
            });
            let result = if corners.is_zero() {
                rect_path(&mut path, rect, true)
            } else {
                rounded_rect_path(&mut path, rect, corners, true)
            };
            if result.is_err() {
                diagnostics.invalid_rects += 1;
                continue;
            }
            has_regions = true;
        }
        if has_regions {
            items.push(fill_item(slot, path.finish(), color));
            diagnostics.image_items += 1;
        }
    }
    ((overflows || !corners.is_zero()) && start < items.len()).then_some(ItemClip {
        shape: clip_shape_for_corners(bounds, corners),
        items: start..items.len(),
    })
}

/// Emits an HTML `canvas` bitmap over its border box, trimmed to `border-radius`.
///
/// Spec: WHATWG HTML, the `canvas` element, CSS Images 3 §5, and CSS
/// Backgrounds 3 §5.3. The bitmap scales to the CSS border box. A canvas with
/// no bitmap paints nothing here, which is the transparent-black initial
/// contents. The caller assigns the box's effect node afterwards, so element
/// opacity composites the bitmap.
#[allow(clippy::too_many_arguments)]
pub(in crate::builder) fn emit_canvas_bitmap(
    fragment: &Fragment,
    rect: BoxRect,
    corners: Corners,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
    clips: &mut Vec<ItemClip>,
) {
    let Some(store) = images else {
        return;
    };
    let Some(node) = fragment.node else {
        return;
    };
    let Some(image) = store.canvas.get(&node) else {
        return;
    };
    if image.width == 0 || image.height == 0 || rect.is_empty() {
        return;
    }
    let Some(area) = rect.raster() else {
        diagnostics.invalid_rects += 1;
        return;
    };
    let idx = items.len();
    diagnostics.image_items += 1;
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::Image(crate::display::ImageTile {
            rect: area,
            image: std::sync::Arc::clone(image),
        }),
        transform: crate::properties::TransformNodeId::ROOT,
        clip: None,
        effect: crate::properties::EffectNodeId::ROOT,
        scroll: crate::properties::ScrollNodeId::ROOT,
    });
    if !corners.is_zero() {
        clips.push(ItemClip {
            shape: clip_shape_for_corners(area, corners),
            items: idx..idx + 1,
        });
    }
}

/// Emits a nested browsing context (`iframe` / `object`) viewport over the host content box.
///
/// Spec: WHATWG HTML §4.8.5, §4.8.7, §15.4.2, CSS 2.2 §10.3.2, and CSS
/// Backgrounds 3 §5.3.
#[allow(clippy::too_many_arguments)]
pub(in crate::builder) fn emit_frame_bitmap(
    fragment: &Fragment,
    rect: BoxRect,
    corners: Corners,
    computed: &ComputedStyle,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
    clips: &mut Vec<ItemClip>,
) {
    let Some(store) = images else {
        return;
    };
    let Some(node) = fragment.node else {
        return;
    };
    let Some(image) = store.frames.get(&node) else {
        return;
    };
    let ctx = gradient::gradient_value_context(computed);
    let (content, content_corners) =
        content_box_and_corners(rect, corners, fragment, computed, &ctx);
    if image.width == 0 || image.height == 0 || content.is_empty() {
        return;
    }
    let Some(area) = content.raster() else {
        diagnostics.invalid_rects += 1;
        return;
    };
    let idx = items.len();
    diagnostics.image_items += 1;
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::Image(crate::display::ImageTile {
            rect: area,
            image: std::sync::Arc::clone(image),
        }),
        transform: crate::properties::TransformNodeId::ROOT,
        clip: None,
        effect: crate::properties::EffectNodeId::ROOT,
        scroll: crate::properties::ScrollNodeId::ROOT,
    });
    if !content_corners.is_zero() {
        clips.push(ItemClip {
            shape: clip_shape_for_corners(area, content_corners),
            items: idx..idx + 1,
        });
    }
}

/// Whether `background-clip` (or `-webkit-background-clip`) selects `text`.
///
/// Spec: CSS Backgrounds 4 §2 (`background-clip: text`).
pub(in crate::builder) fn has_background_clip_text(computed: &ComputedStyle) -> bool {
    for prop in ["background-clip", "-webkit-background-clip"] {
        let Some(val) = computed.get(prop) else {
            continue;
        };
        let is_text = match val {
            PropertyValue::Keyword(kw) => kw.eq_ignore_ascii_case("text"),
            PropertyValue::Tokens(tokens) => matches!(
                trim_whitespace_slice(tokens),
                [ComponentValue::PreservedToken(Token::Ident(kw))]
                    if kw.eq_ignore_ascii_case("text")
            ),
            _ => false,
        };
        if is_text {
            return true;
        }
    }
    false
}

/// Resolves the background display items for an element using `background-clip: text`.
///
/// Used both for box elements (`<h1>`) and inline text elements (`<span>`).
pub(in crate::builder) fn build_text_clip_background_layers(
    fragment: &Fragment,
    computed: &ComputedStyle,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
) -> Vec<DisplayItemKind> {
    let Some(rect) = BoxRect::from_physical(fragment.rect) else {
        return Vec::new();
    };
    let padding_box = rect.inset(Edges {
        top: fragment.border.top,
        right: fragment.border.right,
        bottom: fragment.border.bottom,
        left: fragment.border.left,
    });
    let corners = Corners::default();
    let mut items = Vec::new();
    let mut clips = Vec::new();
    emit_background(
        rect,
        corners,
        computed,
        slot,
        images,
        diagnostics,
        &mut clips,
        &mut items,
        false,
    );
    emit_background_image_inner(
        rect,
        corners,
        padding_box,
        computed,
        slot,
        images,
        diagnostics,
        &mut items,
        &mut clips,
        true,
        false,
    );
    items.into_iter().map(|item| item.kind).collect()
}

/// Emits `background-image` layers (CSS Backgrounds 3 §3.2) bottom-to-top.
///
/// Supports mixed comma-separated `url()` and gradient layers, `background-repeat`
/// (`repeat`, `no-repeat`, `repeat-x`, `repeat-y`), `background-size` (`auto`,
/// `cover`, `contain`, `<length-percentage>{1,2}`), and `background-position`.
#[allow(clippy::too_many_arguments)]
pub(in crate::builder) fn emit_background_image(
    rect: BoxRect,
    corners: Corners,
    padding_box: BoxRect,
    computed: &ComputedStyle,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
    clips: &mut Vec<ItemClip>,
    group_masked: bool,
) {
    emit_background_image_inner(
        rect,
        corners,
        padding_box,
        computed,
        slot,
        images,
        diagnostics,
        items,
        clips,
        false,
        group_masked,
    );
}

/// One `background-origin`/`background-clip` box keyword.
///
/// Spec: CSS Backgrounds and Borders 3 §3.7 (`background-origin`) and §3.8
/// (`background-clip`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BackgroundBox {
    Border,
    Padding,
    Content,
}

/// Reads the box keyword of one background layer, or `None` when unsupported.
///
/// `background-origin` and `background-clip` are per-layer lists like every
/// other background longhand, so a shorter list repeats and an unsupported
/// keyword makes only its own layer fall back to the diagnostic counter. `None`
/// as the layer index selects the final layer, which is where the spec takes
/// the box for a single-valued `background-color`.
///
/// Spec: CSS Backgrounds and Borders 3 §2.2 (comma-separated layers), §3.7, §3.8.
fn background_box_keyword(
    computed: &ComputedStyle,
    property: &str,
    layer: Option<usize>,
    default: BackgroundBox,
) -> Option<BackgroundBox> {
    fn parse(keyword: &str) -> Option<BackgroundBox> {
        // Spec: CSS Backgrounds and Borders 3 §3.8 — `text` paints inside the
        // border box and masks to the element's own glyphs, which the text
        // background path applies through the recorded glyph runs.
        if keyword.eq_ignore_ascii_case("border-box") || keyword.eq_ignore_ascii_case("text") {
            Some(BackgroundBox::Border)
        } else if keyword.eq_ignore_ascii_case("padding-box") {
            Some(BackgroundBox::Padding)
        } else if keyword.eq_ignore_ascii_case("content-box") {
            Some(BackgroundBox::Content)
        } else {
            None
        }
    }
    let keyword = match computed.get(property) {
        None => return Some(default),
        Some(PropertyValue::Keyword(keyword)) => keyword.clone(),
        Some(PropertyValue::Tokens(_)) => {
            let slice = if let Some(layer_idx) = layer {
                property_layer_slice(computed, property, layer_idx)?
            } else {
                let PropertyValue::Tokens(tokens) = computed.get(property)? else {
                    return None;
                };
                split_top_level_commas(tokens).last().copied()?
            };
            let mut idents = slice.iter().filter_map(|token| match token {
                ComponentValue::PreservedToken(Token::Whitespace | Token::Comma) => None,
                ComponentValue::PreservedToken(Token::Ident(ident)) => Some(ident.as_str()),
                _ => Some(""),
            });
            let first = idents.next()?;
            if idents.next().is_some() {
                return None;
            }
            first.to_owned()
        }
        Some(_) => return None,
    };
    parse(&keyword)
}

/// Resolves one background box keyword to its rectangle and shrunken corners.
///
/// The padding and content boxes inset the border box by the border and padding
/// edges; a radius shrinks by the same insets and is clamped to the smaller box.
///
/// Spec: CSS Backgrounds and Borders 3 §3.7–§3.8 (the three boxes are the
/// border, padding and content boxes of CSS Box Model §2).
pub(super) fn background_area(
    box_kind: BackgroundBox,
    rect: BoxRect,
    corners: Corners,
    padding_box: BoxRect,
    content_box: BoxRect,
) -> (BoxRect, Corners) {
    let shrink = |target: BoxRect| {
        if corners.is_zero() || target.is_empty() {
            return (target, Corners::default());
        }
        let inset = Edges {
            top: target.y0 - rect.y0,
            right: rect.x1 - target.x1,
            bottom: rect.y1 - target.y1,
            left: target.x0 - rect.x0,
        };
        let corners =
            shrink_corners_by_edges(corners, inset).normalize(target.width(), target.height());
        (target, corners)
    };
    match box_kind {
        BackgroundBox::Border => (rect, corners),
        BackgroundBox::Padding => shrink(padding_box),
        BackgroundBox::Content => shrink(content_box),
    }
}

/// Content box of `rect`, resolved from the padding longhands.
///
/// Spec: CSS Box Model §2.1 (content box), CSS Backgrounds 3 §3.8.
fn content_box_of(
    computed: &ComputedStyle,
    rect: BoxRect,
    padding_box: BoxRect,
    ctx: &ValueContext,
) -> BoxRect {
    let pct_ctx = ValueContext {
        percentage_basis: Some(rect.width()),
        ..*ctx
    };
    let pad = |prop: &str| match computed.get(prop) {
        Some(PropertyValue::LengthPercentage(lp)) => lp.resolve(&pct_ctx).unwrap_or(0.0).max(0.0),
        Some(PropertyValue::Percentage(p)) => (rect.width() * p / 100.0).max(0.0),
        _ => 0.0,
    };
    padding_box.inset(Edges {
        top: pad("padding-top"),
        right: pad("padding-right"),
        bottom: pad("padding-bottom"),
        left: pad("padding-left"),
    })
}

#[allow(clippy::too_many_arguments)]
fn emit_background_image_inner(
    rect: BoxRect,
    corners: Corners,
    padding_box: BoxRect,
    computed: &ComputedStyle,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
    clips: &mut Vec<ItemClip>,
    allow_text_clip: bool,
    group_masked: bool,
) {
    let Some((tokens, shorthand)) = background_image_tokens(computed) else {
        return;
    };
    let layers = split_top_level_commas(tokens);
    let ctx = gradient::gradient_value_context(computed);
    let current = computed.current_color();
    let padding_box = if padding_box.is_empty() {
        rect
    } else {
        padding_box
    };
    let content_box = content_box_of(computed, rect, padding_box, &ctx);

    // Spec: CSS Backgrounds 3 §3.2 — layer 0 is topmost; paint from bottom to top.
    for (layer_idx, layer) in layers.iter().enumerate().rev() {
        // Spec: CSS Backgrounds and Borders 3 §3.7 (positioning area defaults to
        // the padding box) and §3.8 (painting area defaults to the border box).
        let Some(origin_kind) = background_box_keyword(
            computed,
            "background-origin",
            Some(layer_idx),
            BackgroundBox::Padding,
        ) else {
            diagnostics.unresolved_images += 1;
            continue;
        };
        let Some(clip_kind) = background_box_keyword(
            computed,
            "background-clip",
            Some(layer_idx),
            BackgroundBox::Border,
        ) else {
            diagnostics.unresolved_images += 1;
            continue;
        };
        let (pos_box, pos_corners) =
            background_area(origin_kind, rect, corners, padding_box, content_box);
        let (clip_box, clip_corners) =
            background_area(clip_kind, rect, corners, padding_box, content_box);
        if pos_box.is_empty() || clip_box.is_empty() {
            continue;
        }
        if gradient::layer_has_url(layer) {
            let Some(url) = first_url(layer) else {
                if images.is_some() {
                    diagnostics.unresolved_images += 1;
                }
                continue;
            };
            emit_url_background_layer(
                &url,
                layer_idx,
                pos_box,
                clip_box,
                clip_corners,
                computed,
                &ctx,
                slot,
                images,
                diagnostics,
                items,
                clips,
            );
            continue;
        }
        match gradient::resolve_single_layer(layer, shorthand, pos_box, current, &ctx) {
            gradient::LayerResult::Skip => {}
            gradient::LayerResult::Unsupported => {
                diagnostics.unresolved_images += 1;
            }
            gradient::LayerResult::Gradient(resolved) => {
                if !gradient_box_supported_inner(computed, allow_text_clip) {
                    diagnostics.unresolved_images += 1;
                    continue;
                }
                if !group_masked && let Some(mask_url) = mask_image_url(computed) {
                    if !emit_masked_gradient_layer(
                        pos_box,
                        pos_corners,
                        computed,
                        resolved,
                        &mask_url,
                        slot,
                        images,
                        diagnostics,
                        items,
                    ) {
                        diagnostics.unresolved_images += 1;
                    }
                    continue;
                }
                emit_gradient_layers(
                    pos_box,
                    pos_corners,
                    clip_box,
                    clip_corners,
                    vec![resolved],
                    slot,
                    diagnostics,
                    clips,
                    items,
                );
            }
        }
    }
}

pub(super) fn background_image_tokens(
    computed: &ComputedStyle,
) -> Option<(&[ComponentValue], bool)> {
    if let Some(value) = computed.get("background-image") {
        return match value {
            PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => None,
            PropertyValue::Tokens(tokens) => Some((tokens, false)),
            _ => None,
        };
    }
    if let Some(PropertyValue::Tokens(tokens)) = computed.get("background") {
        return Some((tokens, true));
    }
    None
}

pub(in crate::builder) fn property_layer_slice<'a>(
    computed: &'a ComputedStyle,
    name: &str,
    layer_idx: usize,
) -> Option<&'a [ComponentValue]> {
    let PropertyValue::Tokens(tokens) = computed.get(name)? else {
        return None;
    };
    let parts = split_top_level_commas(tokens);
    if parts.is_empty() {
        return None;
    }
    Some(parts[layer_idx % parts.len()])
}

fn background_layer_repeat(computed: &ComputedStyle, layer_idx: usize) -> Option<(bool, bool)> {
    let parse_kw = |kw: &str| -> Option<(bool, bool)> {
        if kw.eq_ignore_ascii_case("repeat") {
            Some((true, true))
        } else if kw.eq_ignore_ascii_case("no-repeat") {
            Some((false, false))
        } else if kw.eq_ignore_ascii_case("repeat-x") {
            Some((true, false))
        } else if kw.eq_ignore_ascii_case("repeat-y") {
            Some((false, true))
        } else {
            None
        }
    };
    let parse_axis = |kw: &str| -> Option<bool> {
        if kw.eq_ignore_ascii_case("repeat") {
            Some(true)
        } else if kw.eq_ignore_ascii_case("no-repeat") {
            Some(false)
        } else {
            None
        }
    };
    match computed.get("background-repeat") {
        None => Some((true, true)),
        Some(PropertyValue::Keyword(kw)) => parse_kw(kw),
        Some(PropertyValue::Tokens(tokens)) => {
            let parts = split_top_level_commas(tokens);
            let slice = if parts.is_empty() {
                tokens.as_slice()
            } else {
                parts[layer_idx % parts.len()]
            };
            let idents: Vec<&str> = slice
                .iter()
                .filter_map(|t| match t {
                    ComponentValue::PreservedToken(Token::Whitespace) => None,
                    ComponentValue::PreservedToken(Token::Ident(s)) => Some(s.as_str()),
                    _ => Some(""),
                })
                .collect();
            match idents.as_slice() {
                [] => Some((true, true)),
                [single] => parse_kw(single),
                [rx, ry] => Some((parse_axis(rx)?, parse_axis(ry)?)),
                _ => None,
            }
        }
        Some(_) => None,
    }
}

pub(in crate::builder) fn resolve_bg_len_pct(
    comp: &ComponentValue,
    basis: f64,
    ctx: &ValueContext,
) -> Option<f64> {
    let context = ValueContext {
        percentage_basis: Some(basis),
        ..*ctx
    };
    match comp {
        ComponentValue::PreservedToken(Token::Number { value, .. }) if *value == 0.0 => Some(0.0),
        other => LengthPercentage::parse(std::slice::from_ref(other))
            .ok()?
            .resolve(&context),
    }
}

/// Intrinsic (natural) size of one background image layer.
///
/// A `None` axis means the image has no intrinsic dimension there, which the
/// `auto` sizing keyword resolves with the intrinsic ratio, or to the
/// background positioning area when there is no ratio either.
///
/// Spec: CSS Images 3 §4.3.1 (intrinsic dimensions and ratio),
/// CSS Backgrounds and Borders 3 §3.9.
#[derive(Clone, Copy, Default)]
pub(in crate::builder) struct BackgroundIntrinsic {
    pub(super) width: Option<f64>,
    pub(super) height: Option<f64>,
    /// Authored intrinsic ratio (`viewBox` for SVG).
    pub(super) ratio: Option<f64>,
}

impl BackgroundIntrinsic {
    /// Intrinsic ratio.
    ///
    /// Authored dimensions win over the authored ratio: an SVG with a `viewBox`
    /// and explicit `width`/`height` intrinsic sizes to those dimensions, and
    /// the `viewBox` only supplies the ratio when a dimension is missing.
    ///
    /// Spec: SVG 2 §7.2 (intrinsic dimensions), CSS Images 3 §4.3.1.
    fn ratio(self) -> Option<f64> {
        if let (Some(w), Some(h)) = (self.width, self.height)
            && w > 0.0
            && h > 0.0
        {
            return Some(w / h);
        }
        self.ratio.filter(|r| r.is_finite() && *r > 0.0)
    }

    /// Resolves `auto` axes and ratios for `background-size`.
    ///
    /// `auto` uses the natural dimension; a missing dimension uses the
    /// intrinsic ratio, and only an image with neither falls back to the
    /// positioning area — so an SVG with only a percentage width fills the area
    /// height instead of the decoded fallback bitmap.
    ///
    /// Spec: CSS Backgrounds and Borders 3 §3.9.
    fn size(self, specified: (Option<f64>, Option<f64>), area_w: f64, area_h: f64) -> (f64, f64) {
        let ratio = self.ratio();
        let (width, height) = match (specified.0, specified.1) {
            (Some(width), Some(height)) => (width, height),
            // The specified axis and the intrinsic ratio decide the other one;
            // only a ratio-less image falls back to its dimension, then the area.
            (Some(width), None) => (
                width,
                ratio.map_or_else(|| self.height.unwrap_or(area_h), |ratio| width / ratio),
            ),
            (None, Some(height)) => (
                ratio.map_or_else(|| self.width.unwrap_or(area_w), |ratio| height * ratio),
                height,
            ),
            (None, None) => {
                let height = self
                    .height
                    .or_else(|| ratio.and_then(|ratio| self.width.map(|width| width / ratio)))
                    .unwrap_or(area_h);
                let width = self
                    .width
                    .or_else(|| ratio.map(|ratio| height * ratio))
                    .unwrap_or(area_w);
                (width, height)
            }
        };
        (width.max(0.0), height.max(0.0))
    }

    /// `cover` size: the smallest ratio-preserving rect that covers the area.
    ///
    /// Spec: CSS Backgrounds and Borders 3 §3.9 (`cover`).
    fn cover(area_w: f64, area_h: f64, ratio: Option<f64>) -> (f64, f64) {
        let Some(ratio) = ratio else {
            return (area_w, area_h);
        };
        let width = (area_w).max(area_h * ratio);
        (width, width / ratio)
    }

    /// `contain` size: the largest ratio-preserving rect inside the area.
    ///
    /// Spec: CSS Backgrounds and Borders 3 §3.9 (`contain`).
    fn contain(area_w: f64, area_h: f64, ratio: Option<f64>) -> (f64, f64) {
        let Some(ratio) = ratio else {
            return (area_w, area_h);
        };
        let width = (area_w).min(area_h * ratio);
        (width, width / ratio)
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::builder) fn background_layer_size(
    computed: &ComputedStyle,
    layer_idx: usize,
    area_w: f64,
    area_h: f64,
    intrinsic: BackgroundIntrinsic,
    ctx: &ValueContext,
) -> Option<(f64, f64)> {
    let parse_axis = |comp: &ComponentValue, basis: f64| -> Option<Option<f64>> {
        if let ComponentValue::PreservedToken(Token::Ident(kw)) = comp
            && kw.eq_ignore_ascii_case("auto")
        {
            return Some(None);
        }
        resolve_bg_len_pct(comp, basis, ctx).map(|px| Some(px.max(0.0)))
    };
    let auto_size = || intrinsic.size((None, None), area_w, area_h);
    match computed.get("background-size") {
        None => Some(auto_size()),
        Some(PropertyValue::Keyword(kw)) => {
            if kw.eq_ignore_ascii_case("auto") {
                Some(auto_size())
            } else if kw.eq_ignore_ascii_case("cover") {
                Some(BackgroundIntrinsic::cover(
                    area_w,
                    area_h,
                    intrinsic.ratio(),
                ))
            } else if kw.eq_ignore_ascii_case("contain") {
                Some(BackgroundIntrinsic::contain(
                    area_w,
                    area_h,
                    intrinsic.ratio(),
                ))
            } else {
                None
            }
        }
        // Spec: CSS Backgrounds and Borders 3 §3.9 — a single `<length-percentage>`
        // sets the width and defaults the height to `auto` (preserving the image's
        // intrinsic aspect ratio). `compute_property` stores single-token percentages,
        // lengths, and bare `0` as typed `PropertyValue` variants rather than `Tokens`.
        Some(PropertyValue::Percentage(pct)) => {
            let w = (area_w * *pct / 100.0).max(0.0);
            Some(intrinsic.size((Some(w), None), area_w, area_h))
        }
        Some(PropertyValue::LengthPercentage(lp)) => {
            let context = ValueContext {
                percentage_basis: Some(area_w),
                ..*ctx
            };
            let w = lp.resolve(&context)?.max(0.0);
            Some(intrinsic.size((Some(w), None), area_w, area_h))
        }
        Some(PropertyValue::Number(value)) if *value == 0.0 => Some((0.0, 0.0)),
        Some(PropertyValue::Tokens(_)) => {
            let slice = property_layer_slice(computed, "background-size", layer_idx)?;
            let comps: Vec<&ComponentValue> = slice
                .iter()
                .filter(|t| !matches!(t, ComponentValue::PreservedToken(Token::Whitespace)))
                .collect();
            match comps.as_slice() {
                [] => Some(auto_size()),
                [ComponentValue::PreservedToken(Token::Ident(kw))] => {
                    if kw.eq_ignore_ascii_case("auto") {
                        Some(auto_size())
                    } else if kw.eq_ignore_ascii_case("cover") {
                        Some(BackgroundIntrinsic::cover(
                            area_w,
                            area_h,
                            intrinsic.ratio(),
                        ))
                    } else if kw.eq_ignore_ascii_case("contain") {
                        Some(BackgroundIntrinsic::contain(
                            area_w,
                            area_h,
                            intrinsic.ratio(),
                        ))
                    } else {
                        None
                    }
                }
                [single] => {
                    let w = parse_axis(single, area_w)?;
                    Some(intrinsic.size((w, None), area_w, area_h))
                }
                [first, second] => {
                    let specified = (parse_axis(first, area_w)?, parse_axis(second, area_h)?);
                    Some(intrinsic.size(specified, area_w, area_h))
                }
                _ => None,
            }
        }
        Some(_) => None,
    }
}

pub(in crate::builder) fn background_layer_position(
    computed: &ComputedStyle,
    layer_idx: usize,
    area_w: f64,
    area_h: f64,
    tile_w: f64,
    tile_h: f64,
    ctx: &ValueContext,
) -> Option<(f64, f64)> {
    resolve_position_property(
        computed,
        "background-position",
        layer_idx,
        (0.0, 0.0),
        area_w,
        area_h,
        tile_w,
        tile_h,
        ctx,
    )
}

/// Resolves a `<position>` property (`background-position` or `object-position`).
///
/// Spec: CSS Values 4 §4.2, CSS Backgrounds 3 §3.6, and CSS Images 3 §4.5.3.
#[allow(clippy::too_many_arguments)]
pub(in crate::builder) fn resolve_position_property(
    computed: &ComputedStyle,
    property: &str,
    layer_idx: usize,
    default_pos: (f64, f64),
    area_w: f64,
    area_h: f64,
    tile_w: f64,
    tile_h: f64,
    ctx: &ValueContext,
) -> Option<(f64, f64)> {
    let pct_pos = |pct: f64, area: f64, tile: f64| (area - tile) * pct / 100.0;
    let len_or_pct = |cv: &ComponentValue, area: f64, tile: f64| -> Option<f64> {
        match cv {
            ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
                Some(pct_pos(*value, area, tile))
            }
            ComponentValue::PreservedToken(Token::Number { value, .. }) if *value == 0.0 => {
                Some(0.0)
            }
            other => {
                let lp = LengthPercentage::parse(std::slice::from_ref(other)).ok()?;
                match lp {
                    LengthPercentage::Percentage(p) => Some(pct_pos(p, area, tile)),
                    _ => resolve_bg_len_pct(other, area - tile, ctx),
                }
            }
        }
    };
    let resolve_kw_x = |kw: &str| -> Option<f64> {
        if kw.eq_ignore_ascii_case("left") {
            Some(0.0)
        } else if kw.eq_ignore_ascii_case("center") {
            Some(pct_pos(50.0, area_w, tile_w))
        } else if kw.eq_ignore_ascii_case("right") {
            Some(area_w - tile_w)
        } else {
            None
        }
    };
    let resolve_kw_y = |kw: &str| -> Option<f64> {
        if kw.eq_ignore_ascii_case("top") {
            Some(0.0)
        } else if kw.eq_ignore_ascii_case("center") {
            Some(pct_pos(50.0, area_h, tile_h))
        } else if kw.eq_ignore_ascii_case("bottom") {
            Some(area_h - tile_h)
        } else {
            None
        }
    };
    let slice = match computed.get(property) {
        None => return Some(default_pos),
        Some(PropertyValue::Keyword(kw)) => {
            if let Some(x) = resolve_kw_x(kw) {
                return Some((x, pct_pos(50.0, area_h, tile_h)));
            }
            if let Some(y) = resolve_kw_y(kw) {
                return Some((pct_pos(50.0, area_w, tile_w), y));
            }
            return None;
        }
        // Spec: CSS Values 4 §4.2 / CSS Backgrounds 3 §3.6 — a single non-keyword
        // `<length-percentage>` sets the horizontal position and defaults vertical to `50%`.
        Some(PropertyValue::Percentage(pct)) => {
            return Some((pct_pos(*pct, area_w, tile_w), pct_pos(50.0, area_h, tile_h)));
        }
        Some(PropertyValue::Number(value)) if *value == 0.0 => {
            return Some((0.0, pct_pos(50.0, area_h, tile_h)));
        }
        Some(PropertyValue::LengthPercentage(lp)) => {
            let x = if let LengthPercentage::Percentage(pct) = lp {
                pct_pos(*pct, area_w, tile_w)
            } else {
                let context = ValueContext {
                    percentage_basis: Some(area_w - tile_w),
                    ..*ctx
                };
                lp.resolve(&context)?
            };
            return Some((x, pct_pos(50.0, area_h, tile_h)));
        }
        Some(PropertyValue::Tokens(_)) => property_layer_slice(computed, property, layer_idx)?,
        Some(_) => return None,
    };
    let comps: Vec<&ComponentValue> = slice
        .iter()
        .filter(|t| !matches!(t, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    match comps.as_slice() {
        [] => Some(default_pos),
        [single] => {
            if let ComponentValue::PreservedToken(Token::Ident(kw)) = single {
                if let Some(x) = resolve_kw_x(kw) {
                    return Some((x, pct_pos(50.0, area_h, tile_h)));
                }
                if let Some(y) = resolve_kw_y(kw) {
                    return Some((pct_pos(50.0, area_w, tile_w), y));
                }
                return None;
            }
            Some((
                len_or_pct(single, area_w, tile_w)?,
                pct_pos(50.0, area_h, tile_h),
            ))
        }
        [a, b] => {
            if let (
                ComponentValue::PreservedToken(Token::Ident(ka)),
                ComponentValue::PreservedToken(Token::Ident(kb)),
            ) = (a, b)
            {
                if let (Some(x), Some(y)) = (resolve_kw_x(ka), resolve_kw_y(kb)) {
                    return Some((x, y));
                }
                if let (Some(y), Some(x)) = (resolve_kw_y(ka), resolve_kw_x(kb)) {
                    return Some((x, y));
                }
                return None;
            }
            let x = match a {
                ComponentValue::PreservedToken(Token::Ident(kw)) => resolve_kw_x(kw)?,
                other => len_or_pct(other, area_w, tile_w)?,
            };
            let y = match b {
                ComponentValue::PreservedToken(Token::Ident(kw)) => resolve_kw_y(kw)?,
                other => len_or_pct(other, area_h, tile_h)?,
            };
            Some((x, y))
        }
        [
            ComponentValue::PreservedToken(Token::Ident(ex)),
            ox,
            ComponentValue::PreservedToken(Token::Ident(ey)),
            oy,
        ] => {
            let x_off = resolve_bg_len_pct(ox, area_w - tile_w, ctx)?;
            let y_off = resolve_bg_len_pct(oy, area_h - tile_h, ctx)?;
            let x = if ex.eq_ignore_ascii_case("left") {
                x_off
            } else if ex.eq_ignore_ascii_case("right") {
                area_w - tile_w - x_off
            } else {
                return None;
            };
            let y = if ey.eq_ignore_ascii_case("top") {
                y_off
            } else if ey.eq_ignore_ascii_case("bottom") {
                area_h - tile_h - y_off
            } else {
                return None;
            };
            Some((x, y))
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_url_background_layer(
    url: &str,
    layer_idx: usize,
    pos_area: BoxRect,
    clip_box: BoxRect,
    clip_corners: Corners,
    computed: &ComputedStyle,
    ctx: &ValueContext,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
    clips: &mut Vec<ItemClip>,
) {
    let Some(store) = images else {
        return;
    };
    let Some(resolve) = store.resolve_url.as_ref() else {
        diagnostics.unresolved_images += 1;
        return;
    };
    let Some(key) = resolve(url) else {
        diagnostics.unresolved_images += 1;
        return;
    };
    let Some(image) = store.by_url.get(&key) else {
        diagnostics.unresolved_images += 1;
        return;
    };
    if image.width == 0 || image.height == 0 {
        diagnostics.unresolved_images += 1;
        return;
    }
    let Some((repeat_x, repeat_y)) = background_layer_repeat(computed, layer_idx) else {
        diagnostics.unresolved_images += 1;
        return;
    };
    let area_w = pos_area.width().max(0.0);
    let area_h = pos_area.height().max(0.0);
    // A bitmap's intrinsic size is its pixel size; an asset with an authored
    // intrinsic size (SVG) or with no intrinsic axis overrides it.
    // Spec: CSS Images 3 §4.3.1.
    let intrinsic = store.natural.get(&key).map_or(
        BackgroundIntrinsic {
            width: Some(f64::from(image.width)),
            height: Some(f64::from(image.height)),
            ratio: None,
        },
        |(width, height, ratio)| BackgroundIntrinsic {
            width: *width,
            height: *height,
            ratio: *ratio,
        },
    );
    let Some((tile_w, tile_h)) =
        background_layer_size(computed, layer_idx, area_w, area_h, intrinsic, ctx)
    else {
        diagnostics.unresolved_images += 1;
        return;
    };
    if tile_w <= 0.0 || tile_h <= 0.0 {
        return;
    }
    let Some((pos_x, pos_y)) =
        background_layer_position(computed, layer_idx, area_w, area_h, tile_w, tile_h, ctx)
    else {
        diagnostics.unresolved_images += 1;
        return;
    };
    let Some(clip_area) = clip_box.raster() else {
        diagnostics.invalid_rects += 1;
        return;
    };
    if clip_area.x1 <= clip_area.x0 || clip_area.y1 <= clip_area.y0 {
        return;
    }
    // Spec: CSS Backgrounds and Borders 3 §3.7 — positions and repeated tiles
    // are measured from the background positioning area's own top-left corner.
    let (tile_origin_x, tile_origin_y) = (pos_area.x0, pos_area.y0);
    let tile = Rect {
        x0: (tile_origin_x + pos_x) as f32,
        y0: (tile_origin_y + pos_y) as f32,
        x1: (tile_origin_x + pos_x + tile_w) as f32,
        y1: (tile_origin_y + pos_y + tile_h) as f32,
    };
    if !tile.x0.is_finite() || !tile.y0.is_finite() || tile.x1 <= tile.x0 || tile.y1 <= tile.y0 {
        diagnostics.invalid_rects += 1;
        return;
    }
    let image_tile = crate::display::ImageTile {
        rect: tile,
        image: std::sync::Arc::clone(image),
    };
    let start = items.len();
    match (repeat_x, repeat_y) {
        (true, true) => {
            diagnostics.image_items += 1;
            items.push(DisplayItem {
                node: slot,
                kind: DisplayItemKind::RepeatedImage {
                    rect: clip_area,
                    tile: image_tile,
                },
                transform: TransformNodeId::ROOT,
                clip: None,
                effect: EffectNodeId::ROOT,
                scroll: ScrollNodeId::ROOT,
            });
        }
        (true, false) => {
            let strip = Rect {
                x0: clip_area.x0,
                y0: tile.y0.max(clip_area.y0),
                x1: clip_area.x1,
                y1: tile.y1.min(clip_area.y1),
            };
            if strip.y1 <= strip.y0 {
                return;
            }
            diagnostics.image_items += 1;
            items.push(DisplayItem {
                node: slot,
                kind: DisplayItemKind::RepeatedImage {
                    rect: strip,
                    tile: image_tile,
                },
                transform: TransformNodeId::ROOT,
                clip: None,
                effect: EffectNodeId::ROOT,
                scroll: ScrollNodeId::ROOT,
            });
        }
        (false, true) => {
            let strip = Rect {
                x0: tile.x0.max(clip_area.x0),
                y0: clip_area.y0,
                x1: tile.x1.min(clip_area.x1),
                y1: clip_area.y1,
            };
            if strip.x1 <= strip.x0 {
                return;
            }
            diagnostics.image_items += 1;
            items.push(DisplayItem {
                node: slot,
                kind: DisplayItemKind::RepeatedImage {
                    rect: strip,
                    tile: image_tile,
                },
                transform: TransformNodeId::ROOT,
                clip: None,
                effect: EffectNodeId::ROOT,
                scroll: ScrollNodeId::ROOT,
            });
        }
        (false, false) => {
            diagnostics.image_items += 1;
            items.push(DisplayItem {
                node: slot,
                kind: DisplayItemKind::Image(image_tile),
                transform: TransformNodeId::ROOT,
                clip: None,
                effect: EffectNodeId::ROOT,
                scroll: ScrollNodeId::ROOT,
            });
        }
    }
    if items.len() > start {
        let overflows = !repeat_x
            && !repeat_y
            && (tile.x0 < clip_area.x0
                || tile.y0 < clip_area.y0
                || tile.x1 > clip_area.x1
                || tile.y1 > clip_area.y1);
        if !clip_corners.is_zero() || overflows || clip_box != pos_area {
            clips.push(ItemClip {
                shape: clip_shape_for_corners(clip_area, clip_corners),
                items: start..items.len(),
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::builder) fn emit_gradient_layers(
    box_rect: BoxRect,
    corners: Corners,
    clip_rect: BoxRect,
    clip_corners: Corners,
    layers: Vec<gradient::ResolvedGradient>,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    clips: &mut Vec<ItemClip>,
    items: &mut Vec<DisplayItem>,
) {
    let Some(area) = box_rect.raster() else {
        diagnostics.invalid_rects += 1;
        return;
    };
    let start = items.len();
    let shape_path = if corners.is_zero() {
        None
    } else {
        let mut builder = PathBuilder::new();
        if rounded_rect_path(&mut builder, box_rect, corners, true).is_err() {
            diagnostics.invalid_rects += 1;
            return;
        }
        Some(builder.finish())
    };
    let rect_path = || -> Option<Path> {
        let mut builder = PathBuilder::new();
        builder.move_to(area.x0, area.y0).ok()?;
        builder.line_to(area.x1, area.y0).ok()?;
        builder.line_to(area.x1, area.y1).ok()?;
        builder.line_to(area.x0, area.y1).ok()?;
        builder.close();
        Some(builder.finish())
    };
    for layer in layers {
        match layer {
            gradient::ResolvedGradient::TwoStopLinear(linear) if corners.is_zero() => {
                diagnostics.image_items += 1;
                items.push(DisplayItem {
                    node: slot,
                    kind: DisplayItemKind::LinearGradientRect {
                        rect: area,
                        gradient: linear,
                    },
                    transform: TransformNodeId::ROOT,
                    clip: None,
                    effect: EffectNodeId::ROOT,
                    scroll: ScrollNodeId::ROOT,
                });
            }
            other => {
                let Some(path) = shape_path.clone().or_else(rect_path) else {
                    diagnostics.invalid_rects += 1;
                    return;
                };
                let (kind, stops, repeating, space) = match other {
                    gradient::ResolvedGradient::TwoStopLinear(linear) => (
                        ae_raster::GradientKind::Linear {
                            x0: linear.x0,
                            y0: linear.y0,
                            x1: linear.x1,
                            y1: linear.y1,
                        },
                        vec![
                            ae_raster::GradientStop {
                                offset: linear.start_pos,
                                color: linear.start_color,
                            },
                            ae_raster::GradientStop {
                                offset: linear.end_pos,
                                color: linear.end_color,
                            },
                        ],
                        false,
                        match linear.interpolation {
                            ae_raster::ColorSpace::Srgb => ae_raster::GradientSpace::Srgb,
                            ae_raster::ColorSpace::LinearSrgb
                            | ae_raster::ColorSpace::DisplayP3 => {
                                ae_raster::GradientSpace::LinearSrgb
                            }
                        },
                    ),
                    gradient::ResolvedGradient::Multi {
                        kind,
                        stops,
                        repeating,
                        space,
                    } => (kind, stops, repeating, space),
                };
                diagnostics.image_items += 1;
                items.push(DisplayItem {
                    node: slot,
                    kind: DisplayItemKind::FillGradient {
                        path,
                        fill_rule: FillRule::NonZero,
                        kind,
                        stops,
                        repeating,
                        space,
                    },
                    transform: TransformNodeId::ROOT,
                    clip: None,
                    effect: EffectNodeId::ROOT,
                    scroll: ScrollNodeId::ROOT,
                });
            }
        }
    }
    // Spec: CSS Backgrounds and Borders 3 §3.8 — a layer paints inside its
    // background painting area (`background-clip`), which defaults to the
    // border box and can be the padding or content box. A shape that already
    // follows the painting area needs no second clip.
    if items.len() > start
        && (box_rect != clip_rect || clip_corners != corners)
        && let Some(clip_area) = clip_rect.raster()
    {
        clips.push(ItemClip {
            shape: clip_shape_for_corners(clip_area, clip_corners),
            items: start..items.len(),
        });
    }
}

pub(in crate::builder) fn gradient_box_supported_inner(
    computed: &ComputedStyle,
    allow_text_clip: bool,
) -> bool {
    let box_kw_ok = |prop: &str, allowed: &[&str]| match computed.get(prop) {
        None => true,
        Some(PropertyValue::Keyword(kw)) => allowed.iter().any(|a| kw.eq_ignore_ascii_case(a)),
        Some(PropertyValue::Tokens(tokens)) => tokens.iter().all(|t| match t {
            ComponentValue::PreservedToken(Token::Whitespace | Token::Comma) => true,
            ComponentValue::PreservedToken(Token::Ident(kw)) => {
                allowed.iter().any(|a| kw.eq_ignore_ascii_case(a))
            }
            _ => false,
        }),
        Some(_) => false,
    };
    let clip_allowed: &[&str] = if allow_text_clip {
        &["border-box", "padding-box", "content-box", "text"]
    } else {
        &["border-box", "padding-box", "content-box"]
    };
    if !box_kw_ok("background-clip", clip_allowed)
        || !box_kw_ok(
            "background-origin",
            &["padding-box", "border-box", "content-box"],
        )
    {
        return false;
    }
    if !box_kw_ok(
        "background-repeat",
        &["repeat", "no-repeat", "repeat-x", "repeat-y"],
    ) {
        return false;
    }
    let size_or_pos_full = |prop: &str, allowed_kw: &[&str]| match computed.get(prop) {
        None => true,
        Some(PropertyValue::Keyword(kw)) => allowed_kw.iter().any(|a| kw.eq_ignore_ascii_case(a)),
        Some(PropertyValue::Percentage(value)) => {
            prop == "background-position"
                && (*value == 0.0 || (*value - 50.0).abs() <= f64::EPSILON)
                || prop == "background-size" && (*value - 100.0).abs() <= f64::EPSILON
        }
        Some(PropertyValue::Number(value)) => *value == 0.0,
        Some(PropertyValue::Tokens(tokens)) => tokens.iter().all(|t| match t {
            ComponentValue::PreservedToken(Token::Whitespace | Token::Comma) => true,
            ComponentValue::PreservedToken(Token::Ident(kw)) => {
                allowed_kw.iter().any(|a| kw.eq_ignore_ascii_case(a))
            }
            ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
                prop == "background-position"
                    && (*value == 0.0 || (*value - 50.0).abs() <= f64::EPSILON)
                    || prop == "background-size" && (*value - 100.0).abs() <= f64::EPSILON
            }
            ComponentValue::PreservedToken(Token::Number { value, .. }) => *value == 0.0,
            _ => false,
        }),
        Some(_) => false,
    };
    size_or_pos_full("background-size", &["auto", "cover", "contain"])
        && size_or_pos_full(
            "background-position",
            &["center", "top", "bottom", "left", "right"],
        )
}
/// First URL in a token stream (`url(...)` or `url("...")`).
pub(in crate::builder) fn first_url(tokens: &[ComponentValue]) -> Option<String> {
    for token in tokens {
        match token {
            ComponentValue::PreservedToken(Token::Url(url)) => return Some(url.clone()),
            ComponentValue::Function { name, value } if name.eq_ignore_ascii_case("url") => {
                // The quoted `url("...")` form carries the reference as a
                // string argument instead of a URL token.
                if let [ComponentValue::PreservedToken(Token::String(text))] = value.as_slice() {
                    return Some(text.clone());
                }
                if let Some(url) = first_url(value) {
                    return Some(url);
                }
            }
            ComponentValue::Function { value, .. } | ComponentValue::SimpleBlock { value, .. } => {
                if let Some(url) = first_url(value) {
                    return Some(url);
                }
            }
            ComponentValue::PreservedToken(_) => {}
        }
    }
    None
}

/// Resolves the background painting area and its corner radii from
/// `background-clip` (`border-box`, `padding-box`, or `content-box`).
///
/// Spec: CSS Backgrounds 3 §3.7 (bottom-most layer governs `background-color`)
/// and §5.3 (inner border radii shrink by the border/padding thickness).
pub(in crate::builder) fn background_clip_box(
    rect: BoxRect,
    padding_box: BoxRect,
    corners: Corners,
    fragment: &Fragment,
    computed: &ComputedStyle,
) -> Option<(BoxRect, Corners)> {
    let keyword = match computed.get("background-clip") {
        None => return Some((rect, corners)),
        Some(PropertyValue::Keyword(kw)) => kw.as_str(),
        Some(PropertyValue::Tokens(tokens)) => {
            let layers = split_top_level_commas(tokens);
            let bottom = layers.last().copied().unwrap_or(tokens.as_slice());
            let mut idents = bottom.iter().filter_map(|t| match t {
                ComponentValue::PreservedToken(Token::Whitespace) => None,
                ComponentValue::PreservedToken(Token::Ident(s)) => Some(s.as_str()),
                _ => Some(""),
            });
            let kw = idents.next()?;
            if idents.next().is_some() {
                return None;
            }
            kw
        }
        Some(_) => return None,
    };
    if keyword.eq_ignore_ascii_case("border-box") {
        Some((rect, corners))
    } else if keyword.eq_ignore_ascii_case("padding-box") {
        let border_edges = Edges {
            top: fragment.border.top,
            right: fragment.border.right,
            bottom: fragment.border.bottom,
            left: fragment.border.left,
        };
        let pad_corners = if corners.is_zero() || padding_box.is_empty() {
            Corners::default()
        } else {
            shrink_corners_by_edges(corners, border_edges)
                .normalize(padding_box.width(), padding_box.height())
        };
        Some((padding_box, pad_corners))
    } else if keyword.eq_ignore_ascii_case("content-box") {
        let ctx = gradient::gradient_value_context(computed);
        Some(content_box_and_corners(
            rect, corners, fragment, computed, &ctx,
        ))
    } else {
        None
    }
}

/// Resolves the computed `background-color`.
///
/// Spec: CSS Backgrounds 3 §3.2 — the initial value is `transparent`, and
/// `currentcolor` resolves against the element's computed `color`.
pub(super) fn background_color(computed: &ComputedStyle) -> BackgroundColor {
    match computed.get("background-color") {
        None => BackgroundColor::Transparent,
        Some(PropertyValue::Color(rgba)) if rgba.a <= 0.0 => BackgroundColor::Transparent,
        Some(PropertyValue::Color(rgba)) => BackgroundColor::Resolved(*rgba),
        // Used-value model: live `currentcolor` dynamics resolve against the
        // element's own computed `color` at paint time, so `inherit` and
        // property inheritance re-resolve against the inheriting element.
        Some(PropertyValue::DynamicColor(dynamic)) => {
            let resolved = dynamic.resolve(computed.current_color(), false);
            if resolved.a <= 0.0 {
                BackgroundColor::Transparent
            } else {
                BackgroundColor::Resolved(resolved)
            }
        }
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("currentcolor") => {
            BackgroundColor::Resolved(computed.current_color())
        }
        Some(_) => BackgroundColor::Unresolved,
    }
}
