use super::BlockContext;
use super::LaidBox;
use super::empty_box;
use super::layout_block;
use crate::constraint::ConstraintSpace;
use crate::error::LayoutError;
use crate::exclusion::ExclusionSpace;
use crate::flow::Collapse;
use crate::flow::shift_fragment;
use crate::fragment::Fragment;
use crate::fragment::PhysicalRect;
use crate::fragment::SideEdges;
use crate::tree::ElementNode;
use crate::tree::Node;
use crate::used::CENTRAL_BASELINE;
use crate::used::UsedStyle;
use crate::used::VERTICAL_CONTEXT;
use crate::used::VERTICAL_UPRIGHT;
use crate::used::margin_px;
use crate::used::resolve;
use ae_base::NodeSlot;
use ae_style::Direction;
use ae_style::PropertyValue;
use ae_style::WritingMode;
use ae_style::computed::ComputedStyle;
use std::rc::Rc;
/// The vertical writing mode of a computed style, if it is not `horizontal-tb`.
///
/// Spec: CSS Writing Modes 4 §3.1. An absent value inherits as `horizontal-tb`.
pub(super) fn vertical_mode(style: &ComputedStyle) -> Result<Option<WritingMode>, LayoutError> {
    match style.get("writing-mode") {
        None => Ok(None),
        Some(PropertyValue::Keyword(keyword)) => match WritingMode::parse_keyword(keyword) {
            Some(WritingMode::HorizontalTb) => Ok(None),
            Some(mode) => Ok(Some(mode)),
            None => Err(LayoutError::unsupported("writing-mode", keyword)),
        },
        Some(other) => Err(LayoutError::unsupported("writing-mode", &other.serialize())),
    }
}

/// A computed style and its subtree, transposed into logical coordinates.
///
/// Spec: CSS Writing Modes 4 §2 and §6.1. The layout formatters read physical
/// longhands, so entering a vertical formatting context remaps them once:
/// `width` becomes the inline size, `height` the block size, and the four
/// physical sides become the logical start/end sides for this writing mode.
struct OwnedElement {
    name: String,
    style: ComputedStyle,
    node: Option<NodeSlot>,
    children: Vec<OwnedNode>,
}

impl Drop for OwnedElement {
    fn drop(&mut self) {
        let mut stack = std::mem::take(&mut self.children);
        while let Some(node) = stack.pop() {
            if let OwnedNode::Element(mut element) = node {
                stack.append(&mut element.children);
            }
        }
    }
}

enum OwnedNode {
    Element(Box<OwnedElement>),
    Text(String),
}

fn materialize(element: &OwnedElement) -> ElementNode<'_> {
    ElementNode {
        name: &element.name,
        style: &element.style,
        node: element.node,
        first_line: None,
        marker: None,
        children: element
            .children
            .iter()
            .map(|child| match child {
                OwnedNode::Element(nested) => Node::Element(materialize(nested)),
                OwnedNode::Text(text) => Node::Text(text),
            })
            .collect(),
    }
}

/// Lays out one vertical block formatting context and transposes it back.
///
/// Spec: CSS Writing Modes 4 §5. Lines fill down the page (inline axis) and
/// line boxes advance across it (block axis): right to left for `vertical-rl`,
/// left to right for `vertical-lr`. `direction: rtl` reverses the inline axis,
/// so a line starts at the bottom edge.
pub(super) fn layout_vertical(
    element: &ElementNode<'_>,
    ctx: &BlockContext<'_>,
    mode: WritingMode,
) -> Result<LaidBox, LayoutError> {
    if matches!(
        element.style.get("display"),
        Some(PropertyValue::Keyword(display)) if display == "none"
    ) {
        return Ok(empty_box());
    }
    // Fragmentation runs along the block axis, which the transposed formatter
    // would split on the wrong axis. Vertical fragmentation stays unsupported.
    if ctx.resume.is_some() || ctx.constraint.fragmentainer_block_size.is_some() {
        return Err(LayoutError::unsupported(
            "writing-mode",
            &format!("{} with fragmentation", mode_keyword(mode)),
        ));
    }
    let direction = inherited_direction(element.style, Direction::Ltr)?;
    let owned = logicalize(element, mode, direction)?;
    let root = materialize(&owned);
    // Spec: CSS Writing Modes 4 §7.1 and CSS Sizing 3 §5.1. The inline size of
    // a block-level box in a vertical writing mode stretches to the containing
    // block's block size (the viewport height at the root); when that is
    // indefinite the used inline size is content-based, so the max-content
    // extent stands in for the line length and no wrapping happens.
    let inline_available = match ctx.constraint.available_block {
        Some(block_size) => block_size.max(0.0),
        None => {
            crate::flex::inline_intrinsic_cached(
                &root,
                ctx.fonts,
                &ctx.inherited,
                Some(ctx.cache.as_ref()),
            )?
            .1 + resolve(root.style, &ctx.inherited)?.border.horizontal()
        }
    };
    let constraint = ConstraintSpace {
        available_inline: inline_available,
        available_block: Some(ctx.constraint.available_inline),
        percentage_inline_basis: inline_available,
        percentage_block_basis: Some(ctx.constraint.available_inline),
        bfc_inline_offset: 0.0,
        bfc_block_offset: 0.0,
        fragmentainer_block_size: None,
        scroll_inline: ctx.constraint.scroll_block,
        scroll_block: ctx.constraint.scroll_inline,
    };
    let mut inner_ctx = BlockContext::with_cache(
        ctx.fonts,
        &constraint,
        ctx.role,
        None,
        ctx.inherited,
        Rc::clone(&ctx.cache),
    );
    inner_ctx.forced_content_width = ctx.forced_content_height;
    inner_ctx.forced_content_height = ctx.forced_content_width;
    inner_ctx.fixed_viewport_adjust = (ctx.fixed_viewport_adjust.1, ctx.fixed_viewport_adjust.0);
    inner_ctx.shape_axes = crate::shape_image::ShapeAxes::transposed(
        matches!(mode, WritingMode::VerticalRl | WritingMode::SidewaysRl),
        transposed_flip_y(mode, direction),
    );
    let mut inner = ExclusionSpace::new();
    let mut laid = layout_block(&root, &inner_ctx, &mut inner)?;
    let used = resolve(&owned.style, &ctx.inherited)?;
    physical_margins(&mut laid, &used, mode, direction, inline_available);
    let map = AxisMap {
        mode,
        direction,
        block_extent: laid.fragment.rect.height,
        inline_extent: laid.fragment.rect.width,
    };
    physicalize(&mut laid.fragment, &map);
    // Floats placed inside a non-BFC vertical box participate in the enclosing
    // horizontal BFC (CSS 2.2 §9.5; CSS Writing Modes 4 §5). Their fragments
    // are physicalized relative to this box first, then translated into the
    // enclosing BFC's coordinate space, where the caller adopts them without
    // shifting (unlike this box's own fragment, which the caller shifts). A
    // vertical box that establishes its own BFC already keeps its floats in
    // `laid.fragment.children`, so `laid.floats` is empty for it.
    let bfc_x = ctx.constraint.bfc_inline_offset + laid.margin_left;
    let bfc_y = ctx.constraint.bfc_block_offset;
    for float in &mut laid.floats {
        physicalize(float, &map);
        shift_fragment(float, bfc_x, bfc_y);
    }
    physicalize_records(&mut laid, &map);
    Ok(laid)
}

fn mode_keyword(mode: WritingMode) -> &'static str {
    match mode {
        WritingMode::HorizontalTb => "horizontal-tb",
        WritingMode::VerticalRl => "vertical-rl",
        WritingMode::VerticalLr => "vertical-lr",
        WritingMode::SidewaysRl => "sideways-rl",
        WritingMode::SidewaysLr => "sideways-lr",
    }
}

/// `direction` of one computed style, defaulting to the inherited value.
///
/// Spec: CSS Writing Modes 4 §2. The inline base direction is inherited, and
/// the transposed layout reads it from every box, so descendants materialize
/// the inherited value even when the caller's computed style omits it.
fn inherited_direction(
    style: &ComputedStyle,
    inherited: Direction,
) -> Result<Direction, LayoutError> {
    match style.get("direction") {
        None => Ok(inherited),
        Some(PropertyValue::Keyword(keyword)) => Direction::parse_keyword(keyword)
            .ok_or_else(|| LayoutError::unsupported("direction", keyword)),
        Some(other) => Err(LayoutError::unsupported("direction", &other.serialize())),
    }
}

/// Whether the transposed inline axis is reflected when mapped back to
/// physical coordinates.
///
/// Spec: CSS Writing Modes 4 §6.4 (abstract-to-physical mappings). In a
/// horizontal transposition, CSS x advances along the original inline axis:
/// top-to-bottom for `ltr` vertical modes, bottom-to-top for `rtl`, and
/// reversed for `sideways-lr` because its glyphs are rotated
/// counter-clockwise. `sideways-rl` shares vertical-rl's line orientation.
const fn transposed_flip_y(mode: WritingMode, direction: Direction) -> bool {
    let rtl = matches!(direction, Direction::Rtl);
    match mode {
        WritingMode::SidewaysLr => !rtl,
        _ => rtl,
    }
}

fn logicalize(
    element: &ElementNode<'_>,
    mode: WritingMode,
    parent_direction: Direction,
) -> Result<OwnedElement, LayoutError> {
    let own_mode = match element.style.get("writing-mode") {
        None => mode,
        Some(PropertyValue::Keyword(keyword)) => WritingMode::parse_keyword(keyword)
            .ok_or_else(|| LayoutError::unsupported("writing-mode", keyword))?,
        Some(other) => return Err(LayoutError::unsupported("writing-mode", &other.serialize())),
    };
    // A different writing mode below a transposed boundary would need its own
    // transposition inside the logical coordinate space.
    if own_mode != mode {
        return Err(LayoutError::unsupported(
            "writing-mode",
            &format!("{} inside {}", mode_keyword(own_mode), mode_keyword(mode)),
        ));
    }
    reject_vertical_box(element.style)?;
    let direction = inherited_direction(element.style, parent_direction)?;
    let style = transposed_style(element.style, mode, direction);
    let children = element
        .children
        .iter()
        .map(|child| match child {
            Node::Text(text) => Ok(OwnedNode::Text((*text).to_owned())),
            Node::Element(nested) => Ok(OwnedNode::Element(Box::new(logicalize(
                nested, mode, direction,
            )?))),
        })
        .collect::<Result<Vec<_>, LayoutError>>()?;
    Ok(OwnedElement {
        name: element.name.to_owned(),
        style,
        node: element.node,
        children,
    })
}

/// Rejects boxes the transposed formatter does not model.
///
/// Only block and inline formatting is transposed; flex, grid, table, ruby,
/// `MathML`, multicol, and sticky positioning keep horizontal assumptions.
fn reject_vertical_box(style: &ComputedStyle) -> Result<(), LayoutError> {
    if let Some(PropertyValue::Keyword(display)) = style.get("display")
        && !matches!(
            display.as_str(),
            "block" | "flow-root" | "inline" | "inline-block" | "none"
        )
    {
        return Err(LayoutError::unsupported(
            "display",
            &format!("{display} in a vertical writing mode"),
        ));
    }
    if let Some(PropertyValue::Keyword(position)) = style.get("position")
        && position == "sticky"
    {
        return Err(LayoutError::unsupported(
            "position",
            "sticky in a vertical writing mode",
        ));
    }
    for property in ["column-count", "column-width"] {
        if let Some(value) = style.get(property)
            && !matches!(value, PropertyValue::Keyword(keyword) if keyword == "auto")
        {
            return Err(LayoutError::unsupported(
                property,
                &format!("{} in a vertical writing mode", value.serialize()),
            ));
        }
    }
    Ok(())
}

/// The physical side each transposed side reads from.
struct SideMap {
    top: &'static str,
    right: &'static str,
    bottom: &'static str,
    left: &'static str,
}

/// Spec: CSS Writing Modes 4 §6.1. Inline sides map to physical horizontal
/// sides for `horizontal-tb` and to vertical sides for the vertical modes;
/// block sides follow the writing mode's block flow direction.
fn side_map(mode: WritingMode, direction: Direction) -> SideMap {
    let (left, right) = if transposed_flip_y(mode, direction) {
        ("bottom", "top")
    } else {
        ("top", "bottom")
    };
    match mode {
        WritingMode::HorizontalTb => SideMap {
            top: "top",
            right: "right",
            bottom: "bottom",
            left: "left",
        },
        WritingMode::VerticalRl | WritingMode::SidewaysRl => SideMap {
            top: "right",
            right,
            bottom: "left",
            left,
        },
        WritingMode::VerticalLr | WritingMode::SidewaysLr => SideMap {
            top: "left",
            right,
            bottom: "right",
            left,
        },
    }
}

/// The transposed copy of one computed style.
///
/// `width`/`height` swap because the transposed inline axis is the physical
/// vertical axis. Side longhands are remapped by [`side_map`]; logical
/// longhands and inline-only properties (`margin-inline-*`, `text-indent`,
/// `text-align`, `float`, `clear`) already express the transposed axes.
fn transposed_style(
    style: &ComputedStyle,
    mode: WritingMode,
    direction: Direction,
) -> ComputedStyle {
    let mut out = style.clone();
    // The transposed box is laid out as horizontal text, so it has to be told
    // which baseline its lines align on.
    let sideways = matches!(mode, WritingMode::SidewaysRl | WritingMode::SidewaysLr)
        || matches!(
            style.get("text-orientation"),
            Some(PropertyValue::Keyword(value)) if value.eq_ignore_ascii_case("sideways")
        );
    let upright = !matches!(mode, WritingMode::SidewaysRl | WritingMode::SidewaysLr)
        && matches!(
            style.get("text-orientation"),
            Some(PropertyValue::Keyword(value)) if value.eq_ignore_ascii_case("upright")
        );
    let marker = ae_css::parser::parse_component_values_str("1");
    out.custom_properties
        .insert(VERTICAL_CONTEXT.to_owned(), marker.clone());
    if upright {
        out.custom_properties
            .insert(VERTICAL_UPRIGHT.to_owned(), marker);
    }
    if !sideways {
        out.custom_properties.insert(
            CENTRAL_BASELINE.to_owned(),
            ae_css::parser::parse_component_values_str("1"),
        );
    }
    let sides = side_map(mode, direction);
    for (transposed, physical) in [
        ("top", sides.top),
        ("right", sides.right),
        ("bottom", sides.bottom),
        ("left", sides.left),
    ] {
        for (prefix, suffix) in [
            ("margin-", ""),
            ("padding-", ""),
            ("border-", "-width"),
            ("border-", "-style"),
            ("border-", "-color"),
            ("", ""),
        ] {
            copy_property(
                &mut out,
                style,
                &format!("{prefix}{transposed}{suffix}"),
                &format!("{prefix}{physical}{suffix}"),
            );
        }
    }
    for (transposed, physical) in [
        ("width", "height"),
        ("height", "width"),
        ("min-width", "min-height"),
        ("min-height", "min-width"),
        ("max-width", "max-height"),
        ("max-height", "max-width"),
    ] {
        copy_property(&mut out, style, transposed, physical);
    }
    let reflect_x = matches!(mode, WritingMode::VerticalRl | WritingMode::SidewaysRl);
    let reflect_y = transposed_flip_y(mode, direction);
    if direction == Direction::Rtl {
        // Spec: CSS Writing Modes 4 §7.5 — `float`, `clear`, and `text-align`
        // left/right are line-relative sides of the containing block. The
        // transposed box has its inline axis reversed for rtl, so the
        // line-relative sides swap.
        let line_sides = [
            ("left", "right"),
            ("right", "left"),
            ("inline-start", "inline-end"),
            ("inline-end", "inline-start"),
        ];
        for name in ["float", "clear"] {
            swap_keyword(style, &mut out, name, &line_sides);
        }
        swap_keyword(
            style,
            &mut out,
            "text-align",
            &[("left", "right"), ("right", "left")],
        );
    }
    if let Some(PropertyValue::Tokens(tokens)) = style.get("shape-outside")
        && let Some(transformed) =
            ae_css::shape::transpose_shape_outside(tokens, reflect_x, reflect_y)
    {
        out.properties
            .insert("shape-outside", PropertyValue::Tokens(transformed));
    }
    transpose_corner_radii(style, &mut out, reflect_x, reflect_y);
    out.properties.insert(
        "writing-mode",
        PropertyValue::Keyword("horizontal-tb".to_owned()),
    );
    // The transposed horizontal formatting context always advances along the
    // original inline progression axis: physical coordinates are reflected in
    // `AxisMap` instead, and line-start alignment follows the original
    // inline-start side from the transposed left edge.
    out.properties
        .insert("direction", PropertyValue::Keyword("ltr".to_owned()));
    out
}

/// Maps each physical `border-*-radius` onto its transposed corner.
///
/// Spec: CSS Writing Modes 4 §6.1 and CSS Backgrounds 3 §5.5 — each logical
/// (transposed) corner takes the radius of the physical corner that maps onto
/// it after swapping the axes and applying the block and inline reflections.
fn transpose_corner_radii(
    style: &ComputedStyle,
    out: &mut ComputedStyle,
    reflect_x: bool,
    reflect_y: bool,
) {
    let corner_names = [
        "border-top-left-radius",
        "border-top-right-radius",
        "border-bottom-right-radius",
        "border-bottom-left-radius",
    ];
    for name in corner_names {
        out.properties.remove(name);
    }
    for (internal, name) in corner_names.iter().enumerate() {
        let internal_top = internal < 2;
        let internal_right = matches!(internal, 1 | 2);
        // Spec: CSS Writing Modes 4 §6.1 and CSS Backgrounds 3 §5.5 — each
        // logical (transposed) corner takes the radius of the physical corner
        // that maps onto it after swapping the axes and applying the block and
        // inline reflections.
        let physical_top = !(reflect_y ^ internal_right);
        let physical_right = !(reflect_x ^ internal_top);
        let physical_index = match (physical_top, physical_right) {
            (true, false) => 0,
            (true, true) => 1,
            (false, true) => 2,
            (false, false) => 3,
        };
        if let Some(value) = style.get(corner_names[physical_index]) {
            let transformed = match value {
                PropertyValue::Tokens(tokens) => {
                    ae_css::shape::transpose_corner_radius_tokens(tokens)
                        .map_or_else(|| value.clone(), PropertyValue::Tokens)
                }
                other => other.clone(),
            };
            out.properties.insert(*name, transformed);
        }
    }
}

/// Replaces one keyword property in `out` with its line-relative swap.
fn swap_keyword(
    style: &ComputedStyle,
    out: &mut ComputedStyle,
    name: &str,
    pairs: &[(&str, &str)],
) {
    let Some(PropertyValue::Keyword(keyword)) = style.get(name) else {
        return;
    };
    let Some((_, swapped)) = pairs.iter().find(|(from, _)| *from == keyword) else {
        return;
    };
    out.properties
        .insert(name, PropertyValue::Keyword((*swapped).to_owned()));
}

fn copy_property(out: &mut ComputedStyle, style: &ComputedStyle, target: &str, source: &str) {
    match style.properties.get(source) {
        Some(value) => {
            out.properties.insert(target, value.clone());
        }
        None => {
            out.properties.remove(target);
        }
    }
}

/// Places the vertical box's physical margins for its horizontal parent.
///
/// Physical margins stay physical across the boundary, so the logicalized
/// margins are mapped back to the top/bottom and left/right edges.
fn physical_margins(
    laid: &mut LaidBox,
    used: &UsedStyle,
    mode: WritingMode,
    direction: Direction,
    basis: f64,
) {
    let font = used.font_size;
    let root = used.root_font_size;
    let edge = |spec: &crate::used::Specified| margin_px(spec, font, root, basis).unwrap_or(0.0);
    let (inline_start, inline_end) = (edge(&used.margin.left), edge(&used.margin.right));
    let (block_start, block_end) = (edge(&used.margin.top), edge(&used.margin.bottom));
    let flip_y = transposed_flip_y(mode, direction);
    let (top, bottom) = if flip_y {
        (inline_end, inline_start)
    } else {
        (inline_start, inline_end)
    };
    let (left, right) = if matches!(mode, WritingMode::VerticalRl | WritingMode::SidewaysRl) {
        (block_end, block_start)
    } else {
        (block_start, block_end)
    };
    laid.margin_top = Collapse::from_margin(top);
    laid.margin_bottom = Collapse::from_margin(bottom);
    laid.margin_left = left;
    laid.margin_right = right;
}

/// Maps logical (inline, block) coordinates back to physical ones.
struct AxisMap {
    mode: WritingMode,
    direction: Direction,
    /// Transposed block extent, the right edge for `vertical-rl`.
    block_extent: f64,
    /// Transposed inline extent, the bottom edge for `direction: rtl`.
    inline_extent: f64,
}

impl AxisMap {
    fn x_of(&self, block: f64) -> f64 {
        match self.mode {
            WritingMode::VerticalRl | WritingMode::SidewaysRl => self.block_extent - block,
            WritingMode::VerticalLr | WritingMode::SidewaysLr | WritingMode::HorizontalTb => block,
        }
    }

    fn flip_y(&self) -> bool {
        transposed_flip_y(self.mode, self.direction)
    }

    fn y_of(&self, inline: f64) -> f64 {
        if self.flip_y() {
            self.inline_extent - inline
        } else {
            inline
        }
    }

    fn rect(&self, rect: PhysicalRect) -> PhysicalRect {
        let x = match self.mode {
            WritingMode::VerticalRl | WritingMode::SidewaysRl => {
                self.block_extent - (rect.y + rect.height)
            }
            WritingMode::VerticalLr | WritingMode::SidewaysLr | WritingMode::HorizontalTb => rect.y,
        };
        let y = if self.flip_y() {
            self.inline_extent - (rect.x + rect.width)
        } else {
            rect.x
        };
        PhysicalRect::new(x, y, rect.height, rect.width)
    }

    fn point(&self, inline: f64, block: f64) -> (f64, f64) {
        (self.x_of(block), self.y_of(inline))
    }

    fn edge(&self, sides: SideEdges) -> SideEdges {
        let map = side_map(self.mode, self.direction);
        let mut out = SideEdges::default();
        for (transposed, physical) in [
            (sides.top, map.top),
            (sides.right, map.right),
            (sides.bottom, map.bottom),
            (sides.left, map.left),
        ] {
            match physical {
                "top" => out.top = transposed,
                "right" => out.right = transposed,
                "bottom" => out.bottom = transposed,
                _ => out.left = transposed,
            }
        }
        out
    }
}

fn physicalize(fragment: &mut Fragment, map: &AxisMap) {
    fragment.rect = map.rect(fragment.rect);
    fragment.border = map.edge(fragment.border);
    fragment.inline_content_box = None;
    for glyph in &mut fragment.glyphs {
        // Glyph advances run along the transposed inline axis. When that axis
        // is reflected, the glyph's physical inline origin follows the far
        // edge of its advance box, so the whole advance lands on the correct
        // physical side while the perpendicular baseline is unchanged.
        let inline = if map.flip_y() {
            glyph.x + glyph.advance
        } else {
            glyph.x
        };
        let (x, y) = map.point(inline, glyph.y);
        glyph.x = x;
        glyph.y = y;
    }
    for child in &mut fragment.children {
        physicalize(child, map);
    }
}

/// Converts the box-relative records a parent reads back to physical sides.
fn physicalize_records(laid: &mut LaidBox, map: &AxisMap) {
    for anchor in laid.static_anchors.values_mut() {
        // Partial anchors occur only in horizontal writing, where the inline
        // coordinate does not depend on the unknown block coordinate.
        let (x, y) = map.point(anchor.x, anchor.y.unwrap_or(0.0));
        anchor.x = x;
        anchor.y = anchor.y.map(|_| y);
    }
    for rect in laid.row_bounds.values_mut() {
        *rect = map.rect(*rect);
    }
    for rect in laid.inline_bounds.values_mut() {
        *rect = map.rect(*rect);
    }
}
