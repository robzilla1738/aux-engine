//! Layer groups drawn under a 3D transform composite in their element's own
//! plane.
//!
//! A group (`opacity`, `filter`, `mask`, `mix-blend-mode`) is a grouping
//! property value, so its element is one flat plane: filters and masks apply in
//! the element's local coordinates, and the result is projected, depth sorted
//! and split like any other plane. Where that cannot be done on the projected
//! items themselves (blurs, shadows and masks under a 3D transform, and groups
//! of several items inside a 3D rendering context), the group is rasterized in
//! element space here and stands in the display list as image items. A lone
//! drop shadow keeps its source as it is and only rasterizes the shadow.
//!
//! Spec: CSS Transforms 2 §4 (grouping property values force
//! `transform-style: flat`); Filter Effects 1 §5 (filters operate in the
//! element's local coordinate system).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ae_raster::{
    AffineTransform, BlendMode, CpuRasterizer, DisplayCommand, DisplayScene, Image, LayerFilter,
    LinearColor, Point, Rect,
};

use crate::PaintError;
use crate::display::{DisplayItem, DisplayItemKind, DisplayList, ImageTile, PaintPropertyTrees};
use crate::lower::{DecorationCache, TextProvider, isolation_layers, lower_surface};
use crate::pass::SurfaceBudget;
use crate::properties::{
    ClipNodeId, ClipShape, ClipTree, EffectNode, EffectNodeId, EffectTree, FilterEffect, GroupMask,
    Matrix4, ScrollNodeId, TransformNodeId, TransformTree,
};

/// Surfaces nested deeper than this composite in place, bounding recursion on
/// adversarial documents; their nested effect layers are scaled by the
/// [`SurfaceBudget`] pixel budget.
const MAX_SURFACE_DEPTH: u32 = 32;
/// How far past its own size a surface is rasterized to stay sharp where the
/// projection magnifies it, and how coarse where it shrinks.
const MAX_MAGNIFICATION: f32 = 4.0;
const MIN_MAGNIFICATION: f32 = 1.0 / 32.0;
/// Side of one surface tile in pixels, and how often a region is halved to
/// reach it.
const TILE_PIXELS: f32 = 1024.0;
const MAX_TILE_SPLITS: u32 = 8;
/// Nearest the horizon a plane is painted, as a perspective divisor: past this
/// a whole screen pixel covers dozens of the element's.
const MAX_DEPTH_DIVISOR: f32 = 8.0;
/// The near plane, matching the projection of unfiltered content.
const MIN_DEPTH_DIVISOR: f32 = 1.0e-3;

/// The size and scale of the scene the groups are drawn into.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SceneExtent {
    /// Device pixel width.
    pub(crate) width: u32,
    /// Device pixel height.
    pub(crate) height: u32,
    /// Device pixels per CSS pixel.
    pub(crate) scale: f32,
    /// Surfaces already enclosing this scene.
    pub(crate) depth: u32,
}

/// A contiguous run of items forming one layer group.
struct Group<'a> {
    items: &'a [DisplayItem],
    effect: EffectNodeId,
    /// Transform node of the element that owns the group.
    space: TransformNodeId,
}

/// The group's own property trees, rooted in the element's plane.
struct Surface {
    items: Vec<DisplayItem>,
    trees: PaintPropertyTrees,
    /// Node mapping element coordinates to surface coordinates.
    origin: TransformNodeId,
    /// Innermost clip outside the element, applied to the projected result.
    outer_clip: Option<ClipNodeId>,
}

/// A display list with its surfaces in place, and what lowering it needs.
pub(crate) struct Flattened {
    pub(crate) list: DisplayList,
    pub(crate) trees: PaintPropertyTrees,
    /// Effects that still composite as layers.
    pub(crate) layers: HashSet<EffectNodeId>,
}

/// Replaces each layer group that cannot be composited from its projected items
/// with image planes.
/// `None` when the list has no such group.
pub(crate) fn flatten_planes(
    list: &DisplayList,
    trees: &PaintPropertyTrees,
    layers: &HashSet<EffectNodeId>,
    extent: SceneExtent,
    pass: &mut SurfaceBudget,
    text: &mut dyn TextProvider,
    lines: &mut DecorationCache,
) -> Result<Option<Flattened>, PaintError> {
    if extent.depth >= MAX_SURFACE_DEPTH
        || trees.transforms.is_all_2d()
        || trees.group_spaces.is_empty()
    {
        return Ok(None);
    }
    let mut items = Vec::with_capacity(list.items.len());
    let mut planes_trees = None;
    // Groups found to need no surface, so each is examined once.
    let mut settled = HashSet::new();
    let mut start = 0;
    while start < list.items.len() {
        let Some(mut group) = group_at(list, start, trees, layers, &mut settled)? else {
            items.push(list.items[start].clone());
            start += 1;
            continue;
        };
        start += group.items.len();
        // An element's own `backdrop-filter` reads what lies behind it, which
        // its surface does not hold, so it stays outside.
        let own_backdrop = group
            .items
            .iter()
            .take_while(|item| {
                matches!(item.kind, DisplayItemKind::BackdropFilter { .. })
                    && item.node == group.items[0].node
            })
            .count();
        items.extend_from_slice(&group.items[..own_backdrop]);
        group.items = &group.items[own_backdrop..];
        if group.items.is_empty() {
            continue;
        }
        let Some(mut surface) = isolate(&group, trees)? else {
            items.extend_from_slice(group.items);
            continue;
        };
        let working = planes_trees.get_or_insert_with(|| trees.clone());
        let shadow = lone_shadow(&group, trees)?;
        if shadow.is_some() {
            drop_group_filter(&mut surface)?;
        }
        items.extend(render(
            &group, surface, shadow, trees, working, extent, pass, text, lines,
        )?);
        if shadow.is_some() {
            items.extend(source_over_shadow(&group, trees)?);
        }
    }
    let Some(trees) = planes_trees else {
        return Ok(None);
    };
    let list = DisplayList { items };
    let layers = isolation_layers(&list, &trees)?;
    Ok(Some(Flattened {
        list,
        trees,
        layers,
    }))
}

/// The outermost group starting at `start` that needs a surface.
fn group_at<'a>(
    list: &'a DisplayList,
    start: usize,
    trees: &PaintPropertyTrees,
    layers: &HashSet<EffectNodeId>,
    settled: &mut HashSet<EffectNodeId>,
) -> Result<Option<Group<'a>>, PaintError> {
    for effect in trees.effects.chain_ids_to_root(list.items[start].effect)? {
        let Some(&space) = trees.group_spaces.get(&effect) else {
            continue;
        };
        if !layers.contains(&effect) || settled.contains(&effect) {
            continue;
        }
        let projected = trees.transforms.has_3d(space)?;
        let sorted = trees.transforms.preserve_3d_context_root(space)?.is_some();
        if !projected && !sorted {
            settled.insert(effect);
            continue;
        }
        let mut end = start + 1;
        while let Some(item) = list.items.get(end) {
            if !trees
                .effects
                .chain_ids_to_root(item.effect)?
                .contains(&effect)
            {
                break;
            }
            end += 1;
        }
        let items = &list.items[start..end];
        // Spreading and masking have to happen before the projection; several
        // items of a sorted group have to stay one plane.
        if (projected && needs_element_space(items, effect, &trees.effects)?)
            || (sorted && items.len() > 1)
        {
            return Ok(Some(Group {
                items,
                effect,
                space,
            }));
        }
        settled.insert(effect);
    }
    Ok(None)
}

/// Whether the group blurs, casts a shadow or is masked.
fn needs_element_space(
    items: &[DisplayItem],
    group: EffectNodeId,
    effects: &EffectTree,
) -> Result<bool, PaintError> {
    for item in items {
        let chain = effects.chain_ids_to_root(item.effect)?;
        for &id in chain.iter().skip_while(|&&id| id != group) {
            let node = effects.node(id)?;
            if node.mask_id.is_some()
                || matches!(
                    node.filter,
                    FilterEffect::Blur { .. } | FilterEffect::DropShadow { .. }
                )
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// A drop shadow that is the group's only effect.
#[derive(Debug, Clone, Copy)]
struct Shadow {
    dx: f32,
    dy: f32,
    blur: f32,
    color: LinearColor,
}

/// The group's shadow, when its source can be painted unchanged over it.
fn lone_shadow(
    group: &Group<'_>,
    trees: &PaintPropertyTrees,
) -> Result<Option<Shadow>, PaintError> {
    let node = trees.effects.node(group.effect)?;
    let FilterEffect::DropShadow {
        dx,
        dy,
        blur,
        color,
    } = node.filter
    else {
        return Ok(None);
    };
    if node.opacity < 1.0 || node.blend_mode != BlendMode::Normal || node.mask_id.is_some() {
        return Ok(None);
    }
    // Nodes below the group that change nothing (3D context members get one
    // each) do not need the surface either.
    for item in group.items {
        if !is_invisible(item, trees)?
            && trees
                .effects
                .chain_ids_to_root(item.effect)?
                .iter()
                .skip_while(|&&id| id != group.effect)
                .skip(1)
                .any(|&id| !trees.effects.node(id).is_ok_and(is_identity))
        {
            return Ok(None);
        }
    }
    Ok(Some(Shadow {
        dx,
        dy,
        blur,
        color,
    }))
}

fn is_identity(node: EffectNode) -> bool {
    node.opacity >= 1.0
        && node.filter == FilterEffect::None
        && node.blend_mode == BlendMode::Normal
        && node.mask_id.is_none()
}

fn is_invisible(item: &DisplayItem, trees: &PaintPropertyTrees) -> Result<bool, PaintError> {
    Ok(trees.effects.opacity_to_root(item.effect)? == 0.0)
}

/// Leaves the surface holding the shadow's source, without the shadow itself.
fn drop_group_filter(surface: &mut Surface) -> Result<(), PaintError> {
    let effects = &mut surface.trees.effects;
    for item in &surface.items {
        if let Some(&group) = effects.chain_ids_to_root(item.effect)?.get(1) {
            effects.set_node(group, 1.0, FilterEffect::None)?;
        }
    }
    Ok(())
}

/// The group's own items, painted directly above its shadow.
fn source_over_shadow(
    group: &Group<'_>,
    trees: &PaintPropertyTrees,
) -> Result<Vec<DisplayItem>, PaintError> {
    let parent = trees
        .effects
        .node(group.effect)?
        .parent
        .unwrap_or(EffectNodeId::ROOT);
    let mut items = Vec::with_capacity(group.items.len());
    for item in group.items {
        if !is_invisible(item, trees)? {
            items.push(DisplayItem {
                effect: parent,
                ..item.clone()
            });
        }
    }
    Ok(items)
}

/// Turns a raster of the source into its shadow.
fn cast(source: Image, shadow: Shadow, scale: f32) -> Result<Image, PaintError> {
    let [red, green, blue, alpha] = shadow.color.to_rgba8_srgb();
    let Image {
        width,
        height,
        mut pixels,
    } = source;
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let covered = (u16::from(pixel[3]) * u16::from(alpha) + 127) / 255;
        pixel.copy_from_slice(&[red, green, blue, u8::try_from(covered).unwrap_or(u8::MAX)]);
    }
    let tinted =
        Image::new(width, height, pixels).map_err(|error| PaintError::Raster(error.to_string()))?;
    if shadow.blur <= 0.0 {
        return Ok(tinted);
    }
    #[allow(clippy::cast_precision_loss)]
    let rect = Rect {
        x0: 0.0,
        y0: 0.0,
        x1: width as f32,
        y1: height as f32,
    };
    let scene = DisplayScene::new(
        width,
        height,
        LinearColor::TRANSPARENT,
        vec![
            DisplayCommand::BeginLayer,
            DisplayCommand::Image {
                rect,
                image: Arc::new(tinted),
                opacity: 1.0,
                clip: None,
            },
            DisplayCommand::EndLayer {
                opacity: 1.0,
                filter: LayerFilter::Blur {
                    radius: shadow.blur * scale,
                },
            },
        ],
    )
    .map_err(|error| PaintError::Raster(error.to_string()))?;
    CpuRasterizer::new()
        .rasterize(&scene)
        .map_err(|error| PaintError::Raster(error.to_string()))
}

/// Builds property trees for the group relative to its element. `None` when an
/// item is positioned outside the element's plane.
fn isolate(group: &Group<'_>, trees: &PaintPropertyTrees) -> Result<Option<Surface>, PaintError> {
    let mut transforms = TransformTree::new();
    let origin = transforms.insert(TransformNodeId::ROOT, AffineTransform::IDENTITY)?;
    if let Some(perspective) = trees.transforms.perspective_of(group.space) {
        transforms.set_perspective(origin, perspective);
    }
    let mut mapped = HashMap::from([(group.space, origin)]);
    for item in group.items {
        if !graft(
            item.transform,
            group.space,
            trees,
            &mut transforms,
            &mut mapped,
        )? {
            return Ok(None);
        }
    }

    let mut surface = Surface {
        items: Vec::with_capacity(group.items.len()),
        trees: PaintPropertyTrees {
            transforms,
            clips: ClipTree::default(),
            effects: EffectTree::default(),
            scrolls: trees.scrolls.clone(),
            group_spaces: HashMap::new(),
        },
        origin,
        outer_clip: None,
    };
    let mut clips = HashMap::new();
    let mut effects = HashMap::new();
    for (index, item) in group.items.iter().enumerate() {
        // What is fully transparent neither shows nor sizes the surface.
        if is_invisible(item, trees)? {
            continue;
        }
        let (inner, outer) = graft_clips(
            item.clip,
            trees,
            &mapped,
            &mut surface.trees.clips,
            &mut clips,
        )?;
        if index == 0 || surface.items.is_empty() {
            surface.outer_clip = outer;
        }
        let effect = graft_effects(
            item.effect,
            group.effect,
            trees,
            &mapped,
            &mut surface.trees,
            &mut effects,
        )?;
        let mut item = item.clone();
        item.transform = mapped.get(&item.transform).copied().unwrap_or(origin);
        item.clip = inner;
        item.effect = effect;
        surface.items.push(item);
    }
    Ok(Some(surface))
}

/// Copies the transform chain from `space` down to `id` under the surface
/// origin. `false` when `id` is not in the element's subtree and does not share
/// its plane.
fn graft(
    id: TransformNodeId,
    space: TransformNodeId,
    trees: &PaintPropertyTrees,
    out: &mut TransformTree,
    mapped: &mut HashMap<TransformNodeId, TransformNodeId>,
) -> Result<bool, PaintError> {
    let mut chain = Vec::new();
    let mut cursor = id;
    while !mapped.contains_key(&cursor) {
        let Some(parent) = trees.transforms.node(cursor)?.parent else {
            // An out-of-flow box keeps an ancestor's node where that places it
            // exactly where the element's own node would.
            let same = trees.transforms.to_root_3d(id)? == trees.transforms.to_root_3d(space)?;
            if same && let Some(&origin) = mapped.get(&space) {
                mapped.insert(id, origin);
            }
            return Ok(same);
        };
        chain.push(cursor);
        cursor = parent;
    }
    let Some(mut parent) = mapped.get(&cursor).copied() else {
        return Ok(false);
    };
    for &node in chain.iter().rev() {
        let copy = out.insert_3d(parent, trees.transforms.local_3d(node)?)?;
        if let Some(perspective) = trees.transforms.perspective_of(node) {
            out.set_perspective(copy, perspective);
        }
        if trees.transforms.is_preserve_3d(node) {
            out.set_preserve_3d(copy);
        }
        if trees.transforms.is_backface_hidden(node) {
            out.set_backface_hidden(copy);
        }
        mapped.insert(node, copy);
        parent = copy;
    }
    Ok(true)
}

/// Splits a clip chain into the part inside the element, copied into the
/// surface, and the innermost clip outside it.
fn graft_clips(
    clip: Option<ClipNodeId>,
    trees: &PaintPropertyTrees,
    mapped: &HashMap<TransformNodeId, TransformNodeId>,
    out: &mut ClipTree,
    copies: &mut HashMap<ClipNodeId, ClipNodeId>,
) -> Result<(Option<ClipNodeId>, Option<ClipNodeId>), PaintError> {
    let mut chain = Vec::new();
    let mut cursor = clip;
    let mut outer = None;
    let mut parent = None;
    while let Some(id) = cursor {
        if let Some(&copy) = copies.get(&id) {
            parent = Some(copy);
            break;
        }
        let node = trees.clips.node(id)?;
        if !mapped.contains_key(&node.transform) {
            outer = Some(id);
            break;
        }
        chain.push((id, node));
        cursor = node.parent;
    }
    for &(id, node) in chain.iter().rev() {
        let shape = match node.shape {
            ClipShape::Path { id, fill_rule } => {
                let path = trees
                    .clips
                    .path(id)
                    .ok_or_else(|| PaintError::Validation(format!("invalid clip path {id}")))?;
                ClipShape::Path {
                    id: out.insert_path(path.clone())?,
                    fill_rule,
                }
            }
            shape => shape,
        };
        let transform = mapped
            .get(&node.transform)
            .copied()
            .unwrap_or(TransformNodeId::ROOT);
        let copy = out.insert(parent, transform, shape)?;
        copies.insert(id, copy);
        parent = Some(copy);
    }
    Ok((parent, outer))
}

/// Copies the effects from the group's node down to `id`. The group's own blend
/// mode is left to the projected result.
fn graft_effects(
    id: EffectNodeId,
    group: EffectNodeId,
    trees: &PaintPropertyTrees,
    mapped: &HashMap<TransformNodeId, TransformNodeId>,
    out: &mut PaintPropertyTrees,
    copies: &mut HashMap<EffectNodeId, EffectNodeId>,
) -> Result<EffectNodeId, PaintError> {
    let chain = trees.effects.chain_ids_to_root(id)?;
    let mut parent = EffectNodeId::ROOT;
    for &node_id in chain.iter().skip_while(|&&node_id| node_id != group) {
        if let Some(&copy) = copies.get(&node_id) {
            parent = copy;
            continue;
        }
        let node = trees.effects.node(node_id)?;
        let mask_id = match node.mask_id.and_then(|mask| trees.effects.mask(mask)) {
            Some(mask) => Some(out.effects.insert_mask(mask.clone())?),
            None => None,
        };
        let blend = if node_id == group {
            BlendMode::Normal
        } else {
            node.blend_mode
        };
        let copy = out
            .effects
            .insert_full(parent, node.opacity, node.filter, blend, mask_id)?;
        if let Some(space) = trees
            .group_spaces
            .get(&node_id)
            .and_then(|space| mapped.get(space))
        {
            out.group_spaces.insert(copy, *space);
        }
        copies.insert(node_id, copy);
        parent = copy;
    }
    Ok(parent)
}

/// Rasterizes the surface into the image planes that stand for the group, or
/// for its `shadow` alone; none when nothing of them can be seen.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn render(
    group: &Group<'_>,
    mut surface: Surface,
    shadow: Option<Shadow>,
    trees: &PaintPropertyTrees,
    working: &mut PaintPropertyTrees,
    extent: SceneExtent,
    pass: &mut SurfaceBudget,
    text: &mut dyn TextProvider,
    lines: &mut DecorationCache,
) -> Result<Vec<DisplayItem>, PaintError> {
    // How far a pixel of the planes reaches into the source, and where the
    // planes lie relative to it.
    let (spread, offset) = match shadow {
        Some(shadow) => (
            (3.0 * shadow.blur).ceil(),
            Point {
                x: shadow.dx,
                y: shadow.dy,
            },
        ),
        None => (
            filter_spread(&surface.trees.effects, &surface.items)?.ceil(),
            Point { x: 0.0, y: 0.0 },
        ),
    };
    let Some(content) = content_bounds(&surface)? else {
        return Ok(Vec::new());
    };
    let to_screen = trees.transforms.to_root_3d(group.space)?;
    let reach = translate(inflate(content, spread), offset);
    let Some(region) = visible_region(to_screen, reach, spread, extent) else {
        return Ok(Vec::new());
    };
    let mut tiles = Vec::new();
    split_tiles(to_screen, region, extent.scale, spread, 0, &mut tiles);

    let node = trees.effects.node(group.effect)?;
    let mut effect = node.parent.unwrap_or(EffectNodeId::ROOT);
    if node.blend_mode != BlendMode::Normal {
        effect =
            working
                .effects
                .insert_full(effect, 1.0, FilterEffect::None, node.blend_mode, None)?;
    }
    let pixels = tile_pixels(&tiles);
    let remaining_surfaces = MAX_SURFACE_DEPTH.saturating_sub(extent.depth);
    let factor = pass.fit(pixels, remaining_surfaces);
    scale_tiles(&mut tiles, factor, spread, offset)?;
    // The planes this surface will return are held while the inner groups are
    // drawn, so reserve them before recursing.
    let mark = pass.held();
    let mut own_pixels = tile_pixels(&tiles);
    pass.hold(own_pixels);
    let source = translate(
        region,
        Point {
            x: -offset.x,
            y: -offset.y,
        },
    );
    let list = flatten_inner(
        &mut surface,
        padded_area(source, spread),
        &tiles,
        extent.depth,
        pass,
        text,
        lines,
    )?;
    // Groups past the nesting limit (or plain 2D groups inside the surface)
    // lower in place into one scene with a layer per nested effect. A layer
    // keeps a surface of the whole scene while it is drawn, so shrink this
    // scene's tiles until its layers fit the remaining pixel budget.
    let nested_layers = max_nested_layers(&list, &surface.trees)?;
    if nested_layers > 1.0 {
        let layer_factor = pass.fit_layers(own_pixels, nested_layers);
        if layer_factor < 1.0 {
            scale_tiles(&mut tiles, layer_factor, spread, offset)?;
            own_pixels = tile_pixels(&tiles);
        }
    }
    pass.charge(own_pixels, nested_layers);
    let mut planes = Vec::with_capacity(tiles.len());
    let mut origin = Point { x: 0.0, y: 0.0 };
    for (tile, scale) in tiles {
        let source = translate(
            tile,
            Point {
                x: -offset.x,
                y: -offset.y,
            },
        );
        let padded = padded_area(source, spread);
        surface.trees.transforms.set_local(
            surface.origin,
            AffineTransform::translation(-padded.x0, -padded.y0),
        )?;
        move_masks(
            &mut surface.trees.effects,
            origin.x - padded.x0,
            origin.y - padded.y0,
        );
        origin = Point {
            x: padded.x0,
            y: padded.y0,
        };
        let (width, height) = tile_raster_dimensions(padded)?;
        let mut pixels = rasterize_tile(
            &list,
            &surface.trees,
            (width, height),
            scale,
            pass,
            text,
            lines,
        )?;
        if let Some(shadow) = shadow {
            pixels = cast(pixels, shadow, scale)?;
        }
        let Some(image) = crop(&pixels, source, padded, scale)? else {
            continue;
        };
        let first = &group.items[0];
        planes.push(DisplayItem {
            node: first.node,
            kind: DisplayItemKind::Image(ImageTile {
                rect: tile,
                image: Arc::new(image),
            }),
            transform: group.space,
            clip: surface.outer_clip,
            effect,
            // Scroll offsets are already part of the surface.
            scroll: ScrollNodeId::ROOT,
        });
    }
    // The planes inside go with the list; these stay.
    pass.release_to(mark);
    pass.hold(own_pixels);
    Ok(planes)
}

/// `tile` moved by `offset` and widened by `spread`, on whole CSS pixels.
fn tile_padded(tile: Rect, spread: f32, offset: Point) -> Rect {
    padded_area(
        translate(
            tile,
            Point {
                x: -offset.x,
                y: -offset.y,
            },
        ),
        spread,
    )
}

/// The whole CSS-pixel raster dimensions of `area`.
fn tile_raster_dimensions(area: Rect) -> Result<(u32, u32), PaintError> {
    let width = area.width();
    let height = area.height();
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return Err(PaintError::Validation(
            "surface tile raster area must be positive and finite".into(),
        ));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (width, height) = (width as u32, height as u32);
    if width == 0 || height == 0 {
        return Err(PaintError::Validation(
            "surface tile raster area is smaller than one pixel".into(),
        ));
    }
    Ok((width, height))
}

/// The smallest device scale that keeps both sides of `area` at one pixel
/// after scene rounding (`scale_dimension` rounds each side nearest).
#[allow(clippy::cast_possible_truncation)]
fn minimum_tile_scale(area: Rect) -> Result<f32, PaintError> {
    let (width, height) = tile_raster_dimensions(area)?;
    let axis = |dim: u32| -> f32 {
        let mut scale = (0.5 / f64::from(dim)) as f32;
        if f64::from(scale) * f64::from(dim) < 0.5 {
            scale = f32::from_bits(scale.to_bits() + 1);
        }
        scale
    };
    Ok(axis(width).max(axis(height)))
}

/// Scales every tile by `factor`, never below the scale whose raster still
/// has one pixel on each side. A uniform area budget can otherwise round a
/// wide or tall tile down to zero on its short side.
fn scale_tiles(
    tiles: &mut [(Rect, f32)],
    factor: f32,
    spread: f32,
    offset: Point,
) -> Result<(), PaintError> {
    for (tile, scale) in tiles {
        let minimum = minimum_tile_scale(tile_padded(*tile, spread, offset))?;
        let scaled = *scale * factor;
        *scale = if scaled.is_finite() && scaled > 0.0 {
            scaled.max(minimum)
        } else {
            minimum
        };
    }
    Ok(())
}

/// Rasterizes the part of a flattened surface that `area` holds.
fn rasterize_tile(
    list: &DisplayList,
    trees: &PaintPropertyTrees,
    (width, height): (u32, u32),
    scale: f32,
    pass: &mut SurfaceBudget,
    text: &mut dyn TextProvider,
    lines: &mut DecorationCache,
) -> Result<Image, PaintError> {
    let scene = lower_surface(
        (width, height),
        f64::from(scale),
        LinearColor::TRANSPARENT,
        list,
        trees,
        // The groups inside are planes already.
        MAX_SURFACE_DEPTH,
        pass,
        text,
        lines,
    )?;
    CpuRasterizer::new()
        .rasterize(&scene)
        .map_err(|error| PaintError::Raster(error.to_string()))
}

/// `source` widened by what filters reach, on whole CSS pixels so that rasters
/// line up with their tiles.
fn padded_area(source: Rect, spread: f32) -> Rect {
    let padded = inflate(source, spread);
    Rect {
        x0: padded.x0.floor(),
        y0: padded.y0.floor(),
        x1: padded.x1.ceil(),
        y1: padded.y1.ceil(),
    }
}

/// The device pixels of the rasters of `tiles`.
fn tile_pixels(tiles: &[(Rect, f32)]) -> f64 {
    tiles
        .iter()
        .map(|(tile, scale)| {
            f64::from(tile.width()) * f64::from(tile.height()) * f64::from(*scale).powi(2)
        })
        .sum()
}

/// The surface's list with the groups inside it drawn as planes: once, for all
/// the tiles that cover `area`. Work and memory would otherwise multiply with
/// every level of nesting.
fn flatten_inner(
    surface: &mut Surface,
    area: Rect,
    tiles: &[(Rect, f32)],
    depth: u32,
    pass: &mut SurfaceBudget,
    text: &mut dyn TextProvider,
    lines: &mut DecorationCache,
) -> Result<DisplayList, PaintError> {
    let list = DisplayList {
        items: std::mem::take(&mut surface.items),
    };
    let scale = tiles
        .iter()
        .fold(MIN_MAGNIFICATION, |most, (_, scale)| most.max(*scale));
    surface.trees.transforms.set_local(
        surface.origin,
        AffineTransform::translation(-area.x0, -area.y0),
    )?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let extent = SceneExtent {
        width: (area.width() * scale).ceil() as u32,
        height: (area.height() * scale).ceil() as u32,
        scale,
        depth: depth + 1,
    };
    let layers = isolation_layers(&list, &surface.trees)?;
    let Some(inner) = flatten_planes(&list, &surface.trees, &layers, extent, pass, text, lines)?
    else {
        return Ok(list);
    };
    surface.trees = inner.trees;
    Ok(inner.list)
}

/// The most effect layers one item of `list` opens while it is lowered.
fn max_nested_layers(list: &DisplayList, trees: &PaintPropertyTrees) -> Result<f64, PaintError> {
    let layers = isolation_layers(list, trees)?;
    if layers.is_empty() {
        return Ok(1.0);
    }
    let mut most = 1usize;
    for item in &list.items {
        let count = trees
            .effects
            .chain_ids_to_root(item.effect)?
            .into_iter()
            .filter(|id| layers.contains(id))
            .count();
        most = most.max(count);
    }
    #[allow(clippy::cast_precision_loss)]
    Ok(most as f64)
}

/// Halves `rect` until each part rasterizes within one tile at the resolution
/// the screen shows it at. Far parts of a receding plane stay large and coarse.
fn split_tiles(
    to_screen: Matrix4,
    rect: Rect,
    device_scale: f32,
    margin: f32,
    splits: u32,
    out: &mut Vec<(Rect, f32)>,
) {
    let scale = device_scale * magnification(to_screen, rect);
    let (width, height) = (rect.width(), rect.height());
    let limit = TILE_PIXELS.max(4.0 * margin * scale);
    let fits = width.max(height) * scale <= limit;
    if !fits && splits < MAX_TILE_SPLITS && width.max(height) >= 2.0 {
        let (mut near, mut far) = (rect, rect);
        if width >= height {
            near.x1 = (rect.x0 + width * 0.5).floor();
            far.x0 = near.x1;
        } else {
            near.y1 = (rect.y0 + height * 0.5).floor();
            far.y0 = near.y1;
        }
        split_tiles(to_screen, near, device_scale, margin, splits + 1, out);
        split_tiles(to_screen, far, device_scale, margin, splits + 1, out);
        return;
    }
    let scale = scale.min(limit / width.max(height));
    out.push((rect, scale));
}

/// The pixels of `tile` within the raster of `padded` at `scale`.
fn crop(pixels: &Image, tile: Rect, padded: Rect, scale: f32) -> Result<Option<Image>, PaintError> {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let at = |offset: f32, limit: u32| ((offset * scale).round().max(0.0) as u32).min(limit);
    let (x0, x1) = (
        at(tile.x0 - padded.x0, pixels.width),
        at(tile.x1 - padded.x0, pixels.width),
    );
    let (y0, y1) = (
        at(tile.y0 - padded.y0, pixels.height),
        at(tile.y1 - padded.y0, pixels.height),
    );
    if x0 >= x1 || y0 >= y1 {
        return Ok(None);
    }
    let (width, height) = (x1 - x0, y1 - y0);
    let mut out = Vec::with_capacity((width as usize) * (height as usize) * 4);
    for row in y0..y1 {
        let start = ((row * pixels.width + x0) as usize) * 4;
        out.extend_from_slice(&pixels.pixels[start..start + (width as usize) * 4]);
    }
    if out.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 0) {
        return Ok(None);
    }
    Image::new(width, height, out)
        .map(Some)
        .map_err(|error| PaintError::Raster(error.to_string()))
}

/// The projected bounds of the surface's items in element coordinates.
fn content_bounds(surface: &Surface) -> Result<Option<Rect>, PaintError> {
    let trees = &surface.trees;
    let mut bounds: Option<Rect> = None;
    for item in &surface.items {
        let Some(local) = item.kind.local_bounds() else {
            continue;
        };
        let local = inflate(local, shadow_spread(&item.kind));
        let scroll = trees.scrolls.content_transform(item.scroll)?;
        let local = scroll.transform_rect_bounds(local);
        let matrix = trees.transforms.to_root_3d(item.transform)?;
        for [x, y, _] in crate::lower_3d::rect_poly_3d(local, matrix) {
            let point = Rect {
                x0: x,
                y0: y,
                x1: x,
                y1: y,
            };
            bounds = Some(bounds.map_or(point, |all| union(all, point)));
        }
    }
    Ok(bounds)
}

/// The part of `content` whose projection can reach the scene: the rectangle
/// clipped, in the element plane, against the near plane, the horizon limit
/// and the four screen edges. Each bound is linear in element coordinates.
fn visible_region(
    to_screen: Matrix4,
    content: Rect,
    spread: f32,
    extent: SceneExtent,
) -> Option<Rect> {
    #[allow(clippy::cast_precision_loss)]
    let (width, height) = (
        extent.width as f32 / extent.scale,
        extent.height as f32 / extent.scale,
    );
    let pad = 4.0 + MAX_MAGNIFICATION * spread;
    // Each bound holds where `a x + b y + c w + d` is not negative.
    let bounds = [
        [0.0, 0.0, 1.0, -MIN_DEPTH_DIVISOR],
        [0.0, 0.0, -1.0, MAX_DEPTH_DIVISOR],
        [1.0, 0.0, pad, 0.0],
        [-1.0, 0.0, width + pad, 0.0],
        [0.0, 1.0, pad, 0.0],
        [0.0, -1.0, height + pad, 0.0],
    ];
    let mut polygon = vec![
        (content.x0, content.y0),
        (content.x1, content.y0),
        (content.x1, content.y1),
        (content.x0, content.y1),
    ];
    for [a, b, c, d] in bounds {
        polygon = clip_polygon(&polygon, |(u, v)| {
            let [x, y, _, w] = to_screen.transform_point4(u, v, 0.0);
            a * x + b * y + c * w + d
        });
    }
    let area = polygon
        .iter()
        .map(|&(x, y)| Rect {
            x0: x,
            y0: y,
            x1: x,
            y1: y,
        })
        .reduce(union)?;
    let area = Rect {
        x0: area.x0.floor(),
        y0: area.y0.floor(),
        x1: area.x1.ceil(),
        y1: area.y1.ceil(),
    };
    (area.width() >= 1.0 && area.height() >= 1.0).then_some(area)
}

/// Keeps the part of a convex polygon where `distance`, linear in the point, is
/// not negative.
fn clip_polygon(polygon: &[(f32, f32)], distance: impl Fn((f32, f32)) -> f32) -> Vec<(f32, f32)> {
    let mut out = Vec::with_capacity(polygon.len() + 1);
    let Some(&last) = polygon.last() else {
        return out;
    };
    let mut previous = (last, distance(last));
    for &point in polygon {
        let current = (point, distance(point));
        if (previous.1 >= 0.0) != (current.1 >= 0.0) {
            let t = previous.1 / (previous.1 - current.1);
            out.push((
                previous.0.0 + t * (current.0.0 - previous.0.0),
                previous.0.1 + t * (current.0.1 - previous.0.1),
            ));
        }
        if current.1 >= 0.0 {
            out.push(point);
        }
        previous = current;
    }
    out
}

/// The most one CSS pixel of the plane grows on screen over `region`, within
/// `MIN_MAGNIFICATION..=MAX_MAGNIFICATION`.
fn magnification(to_screen: Matrix4, region: Rect) -> f32 {
    let mut most = MIN_MAGNIFICATION;
    for fx in [0.0, 0.5, 1.0] {
        for fy in [0.0, 0.5, 1.0] {
            let x = region.x0 + region.width() * fx;
            let y = region.y0 + region.height() * fy;
            let (Some(at), Some(right), Some(down)) = (
                to_screen.project_point(x, y),
                to_screen.project_point(x + 1.0, y),
                to_screen.project_point(x, y + 1.0),
            ) else {
                continue;
            };
            let across = (right.0 - at.0).hypot(right.1 - at.1);
            let along = (down.0 - at.0).hypot(down.1 - at.1);
            most = most.max(across).max(along);
        }
    }
    most.min(MAX_MAGNIFICATION)
}

/// How far the group's blurs and shadows reach past its content.
fn filter_spread(effects: &EffectTree, items: &[DisplayItem]) -> Result<f32, PaintError> {
    let mut seen = HashSet::new();
    let mut spread = 0.0_f32;
    for item in items {
        for id in effects.chain_ids_to_root(item.effect)? {
            if !seen.insert(id) {
                continue;
            }
            spread += match effects.node(id)?.filter {
                FilterEffect::Blur { radius } => 3.0 * radius,
                FilterEffect::DropShadow { dx, dy, blur, .. } => {
                    dx.abs().max(dy.abs()) + 3.0 * blur
                }
                _ => 0.0,
            };
        }
    }
    Ok(spread)
}

fn shadow_spread(kind: &DisplayItemKind) -> f32 {
    let DisplayItemKind::GlyphRun(run) = kind else {
        return 0.0;
    };
    run.shadows.iter().fold(0.0, |most, shadow| {
        most.max(shadow.offset_x.abs().max(shadow.offset_y.abs()) + 2.0 * shadow.blur_radius)
    })
}

/// Group masks are positioned in scene coordinates, so they move with the
/// surface origin.
fn move_masks(effects: &mut EffectTree, dx: f32, dy: f32) {
    effects.map_masks(|mask: &mut GroupMask| {
        mask.rect = Rect {
            x0: mask.rect.x0 + dx,
            y0: mask.rect.y0 + dy,
            x1: mask.rect.x1 + dx,
            y1: mask.rect.y1 + dy,
        };
    });
}

fn translate(rect: Rect, by: Point) -> Rect {
    Rect {
        x0: rect.x0 + by.x,
        y0: rect.y0 + by.y,
        x1: rect.x1 + by.x,
        y1: rect.y1 + by.y,
    }
}

fn inflate(rect: Rect, by: f32) -> Rect {
    Rect {
        x0: rect.x0 - by,
        y0: rect.y0 - by,
        x1: rect.x1 + by,
        y1: rect.y1 + by,
    }
}

fn union(a: Rect, b: Rect) -> Rect {
    Rect {
        x0: a.x0.min(b.x0),
        y0: a.y0.min(b.y0),
        x1: a.x1.max(b.x1),
        y1: a.y1.max(b.y1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lower::scale_dimension;

    #[test]
    fn minimum_tile_scale_keeps_both_rounded_dimensions() -> Result<(), PaintError> {
        for (width, height) in [
            (1.0_f32, 1.0_f32),
            (6000.0, 400.0),
            (400.0, 6000.0),
            (31.0, 1.0),
            (1.0, 31.0),
        ] {
            let area = Rect::from_xywh(0.0, 0.0, width, height)
                .map_err(|err| PaintError::Raster(err.to_string()))?;
            let scale = minimum_tile_scale(area)?;
            let (device_w, device_h) = tile_raster_dimensions(area)?;
            let scaled_w = scale_dimension(device_w, f64::from(scale))?;
            let scaled_h = scale_dimension(device_h, f64::from(scale))?;
            assert!(scaled_w >= 1, "{width}x{height}: {scaled_w}");
            assert!(scaled_h >= 1, "{width}x{height}: {scaled_h}");
        }
        Ok(())
    }

    #[test]
    fn invalid_tile_dimensions_are_rejected() -> Result<(), PaintError> {
        let zero = Rect::from_xywh(0.0, 0.0, 0.0, 4.0)
            .map_err(|err| PaintError::Raster(err.to_string()))?;
        assert!(tile_raster_dimensions(zero).is_err());
        let subpixel = Rect::from_xywh(0.0, 0.0, 0.5, 4.0)
            .map_err(|err| PaintError::Raster(err.to_string()))?;
        assert!(tile_raster_dimensions(subpixel).is_err());
        let negative = Rect {
            x0: 2.0,
            y0: 0.0,
            x1: 1.0,
            y1: 4.0,
        };
        assert!(tile_raster_dimensions(negative).is_err());
        Ok(())
    }

    #[test]
    fn scale_tiles_clamps_a_tiny_factor_to_one_pixel_per_side() -> Result<(), PaintError> {
        let tile = Rect::from_xywh(0.0, 0.0, 6000.0, 1.0)
            .map_err(|err| PaintError::Raster(err.to_string()))?;
        let mut tiles = [(tile, 4.0_f32)];
        scale_tiles(&mut tiles, 1.0e-9, 1.0, Point { x: 0.0, y: 0.0 })?;
        let padded = tile_padded(tiles[0].0, 1.0, Point { x: 0.0, y: 0.0 });
        let (width, height) = tile_raster_dimensions(padded)?;
        assert!(scale_dimension(width, f64::from(tiles[0].1))? >= 1);
        assert!(scale_dimension(height, f64::from(tiles[0].1))? >= 1);
        Ok(())
    }
}
