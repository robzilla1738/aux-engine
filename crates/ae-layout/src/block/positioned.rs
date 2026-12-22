use super::BlockContext;
use super::BoxMetrics;
use super::FlowState;
use super::LaidBox;
use super::StaticAnchor;
use super::flow::BoxEnv;
use super::flow::adopt_child;
use super::flow::inline_effect_group;
use super::flow::layout_anonymous_run;
use super::intrinsic::content_intrinsic_used;
use super::layout_block;
use crate::cache::LayoutCache;
use crate::constraint::ConstraintSpace;
use crate::error::LayoutError;
use crate::exclusion::Clear;
use crate::exclusion::ExclusionSpace;
use crate::flow::AbsContaining;
use crate::flow::AbsStatic;
use crate::flow::Collapse;
use crate::flow::EPS;
use crate::flow::content_width_spec;
use crate::flow::shift_fragment;
use crate::flow::solve_absolute;
use crate::flow::solve_absolute_basis;
use crate::fragment::Fragment;
use crate::fragment::PhysicalRect;
use crate::inline::InlineBody;
use crate::inline::InlineItem;
use crate::tree::ElementNode;
use crate::tree::LaidQueryContainer;
use crate::tree::Node;
use crate::used::Display;
use crate::used::Inherited;
use crate::used::Position;
use crate::used::Role;
use crate::used::Specified;
use crate::used::UsedStyle;
use crate::used::blockify;
use crate::used::establishes_bfc;
use crate::used::is_atomic_inline;
use crate::used::is_block_level;
use crate::used::margin_px;
use crate::used::padding_px;
use crate::used::resolve;
use crate::used::resolve_cached;
use crate::used::resolve_length;
use crate::used::resolve_specified;
use ae_base::NodeSlot;
use ae_css::ComponentValue;
use ae_css::Token;
use ae_style::PropertyValue;
use ae_style::computed::ComputedStyle;
use ae_text::FontSet;
use std::rc::Rc;
/// Places out-of-flow descendants against this box, or fixed ones against the root.
///
/// Spec: CSS 2.2 §10.1.4 (absolute: the padding edge of the nearest non-static
/// ancestor, else the initial containing block) and §9.6.1 with §10.1 (fixed:
/// the viewport). A `transform`, `perspective`, `filter`, or `backdrop-filter`
/// other than `none` is also that containing block, including for fixed boxes
/// (CSS Transforms 1, CSS Filters 1). `will-change` naming one of those
/// properties is too (CSS Will Change 1).
pub(super) fn place_absolutes(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    border_height: f64,
    first: bool,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    let style = env.style;
    let forms_fixed_cb = forms_fixed_containing_block(element.style);
    if env.ctx.role != Role::Root && style.position == Position::Static && !forms_fixed_cb {
        return Ok(());
    }
    let padding_edge_height =
        (border_height - (if first { style.border.top } else { 0.0 }) - style.border.bottom)
            .max(0.0);
    let padding_cb = AbsContaining {
        width: (env.metrics.solved.content + env.metrics.padding.horizontal()).max(0.0),
        height: padding_edge_height,
        ltr: style.direction == ae_text::BaseDirection::Ltr,
    };
    // Spec: CSS 2.2 §9.6.1 & §10.1 — the initial containing block and the
    // viewport containing block for `position: fixed` have the viewport's
    // dimensions unless the root itself establishes a positioned/transformed CB.
    let viewport_cb = (env.ctx.role == Role::Root && !forms_fixed_cb)
        .then(|| {
            let w = element
                .style
                .viewport_width
                .filter(|v| v.is_finite() && *v > 0.0)?;
            let h = element
                .style
                .viewport_height
                .filter(|v| v.is_finite() && *v > 0.0)?;
            Some(AbsContaining {
                width: w,
                height: h,
                ltr: style.direction == ae_text::BaseDirection::Ltr,
            })
        })
        .flatten();
    let cb = if env.ctx.role == Role::Root && style.position == Position::Static && !forms_fixed_cb
    {
        viewport_cb.unwrap_or(padding_cb)
    } else {
        padding_cb
    };
    let origin = (
        style.border.left,
        if first { style.border.top } else { 0.0 },
    );
    let fragmented = env.ctx.resume.is_some() || state.break_token.is_some();
    let mut path = Vec::new();
    let mut groups = Vec::new();
    let inherited = env.ctx.inherited.child(style);
    let mut walk = AbsWalk {
        cb: &cb,
        fixed_cb: viewport_cb,
        origin,
        ctx: env.ctx,
        fragmented,
        path: &mut path,
        state,
        place_fixed: env.ctx.role == Role::Root || forms_fixed_cb,
        row_cb: None,
        groups: &mut groups,
        cb_node: element.node,
        group_here: true,
    };
    for (index, child) in element.children.iter().enumerate() {
        walk.path.push(index);
        place_abs_descendant(child, &inherited, style.display, false, &mut walk)?;
        walk.path.pop();
    }
    Ok(())
}

struct AbsWalk<'a> {
    cb: &'a AbsContaining,
    /// Viewport containing block for `position: fixed` on the root walk (CSS 2.2 §9.6.1).
    fixed_cb: Option<AbsContaining>,
    origin: (f64, f64),
    ctx: &'a BlockContext<'a>,
    fragmented: bool,
    path: &'a mut Vec<usize>,
    state: &'a mut FlowState,
    /// The root walk places fixed boxes, and so does a walk whose box is a
    /// transform, perspective, filter, or backdrop-filter containing block.
    ///
    /// Spec: CSS 2.2 §9.6.1 and §10.1; CSS Transforms 1; CSS Filters 1.
    place_fixed: bool,
    /// Set while descending through a relative table-row or relative inline.
    row_cb: Option<RowCb>,
    /// Opacity or filter ancestors between this containing block and the node
    /// being placed, outer to inner. The placed box is parented under the last
    /// one so the group stays one effect (CSS Color 3 §3.2).
    groups: &'a mut Vec<NodeSlot>,
    /// DOM node of the containing block. Paint uses it to drop clips that sit
    /// between an out-of-flow box and this block (CSS 2.2 §11.1.1).
    cb_node: Option<NodeSlot>,
    /// A table-row or relative-inline containing block has no box fragment to
    /// hang the group on, so those walks leave the box on this containing block.
    group_here: bool,
}

struct RowCb {
    cb: AbsContaining,
    origin: (f64, f64),
}

/// Walks one subtree placing out-of-flow boxes.
///
/// `fixed_only` is set once the walk crosses a positioned ancestor: absolutes
/// below it were placed by that ancestor's own walk, but fixed boxes below it
/// still belong to the root (CSS 2.2 §9.6.1 and §10.1).
fn place_abs_descendant(
    node: &Node<'_>,
    inherited: &Inherited,
    parent_display: Display,
    fixed_only: bool,
    walk: &mut AbsWalk<'_>,
) -> Result<(), LayoutError> {
    let Node::Element(element) = node else {
        return Ok(());
    };
    let used = walk.ctx.cache.resolve_fontless(element.style, inherited)?;
    if used.display == Display::None {
        return Ok(());
    }
    let fixed_cb = forms_fixed_containing_block(element.style);
    if used.position == Position::Fixed {
        // A walk that is not this box's fixed containing block leaves it alone.
        // Its own layout places descendants when it is one itself.
        if walk.place_fixed {
            place_out_of_flow(element, inherited, "fixed", walk)?;
            if !fixed_cb {
                descend_through(element, inherited, &used, true, walk)?;
            }
        }
        return Ok(());
    }
    if used.position == Position::Absolute {
        if !fixed_only {
            place_out_of_flow(element, inherited, "absolute", walk)?;
        }
        if !fixed_cb && walk.place_fixed {
            descend_through(element, inherited, &used, true, walk)?;
        }
        return Ok(());
    }
    if used.position != Position::Static {
        return place_relative_descendant(
            element,
            inherited,
            &used,
            parent_display,
            fixed_cb,
            fixed_only,
            walk,
        );
    }
    if fixed_cb {
        // A box already ran `place_absolutes` for both absolute and fixed
        // descendants.
        if laid_out_as_box(parent_display, &used) {
            return Ok(());
        }
        // Spec: CSS Transforms 1 §3 — `transform` / `translate` / `rotate` /
        // `scale` / `perspective` do not apply to non-replaced inline boxes,
        // so they do not establish a containing block there; out-of-flow
        // descendants resolve against the nearest ancestor containing block.
        if !forms_inline_fixed_containing_block(element.style) {
            return descend_through(element, inherited, &used, fixed_only, walk);
        }
        let next = inherited.child(&used);
        return drop_out_of_flow(element, &next, used.display, fixed_only, walk);
    }
    descend_through(element, inherited, &used, fixed_only, walk)
}

/// A relative or sticky box. Its own `place_absolutes` already placed absolute
/// descendants. Fixed descendants stay with this walk unless the box is a
/// transform or filter containing block.
fn place_relative_descendant(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    used: &UsedStyle,
    parent_display: Display,
    fixed_cb: bool,
    fixed_only: bool,
    walk: &mut AbsWalk<'_>,
) -> Result<(), LayoutError> {
    // A relative table-row uses its border box, and a relative inline the
    // bounding box around its first and last inline boxes (CSS Position 3
    // §2.1). A relative inline split across lines has no single fragment, so
    // the walk reads the union recorded by inline layout.
    let next = inherited.child(used);
    if !laid_out_as_box(parent_display, used) {
        if used.position == Position::Relative
            && let Some(rect) = relative_padding_box(walk)
        {
            return place_against_row(element, inherited, used, rect, walk);
        }
        // The box is positioned but this walk has no box fragment to attach its
        // containing block to. Its out-of-flow descendants cannot be placed
        // without aborting the document, so skip them and count the gap.
        return drop_out_of_flow(element, &next, used.display, fixed_only, walk);
    }
    if fixed_cb || !walk.place_fixed {
        return Ok(());
    }
    descend_through(element, inherited, used, true, walk)
}

fn relative_padding_box(walk: &AbsWalk<'_>) -> Option<PhysicalRect> {
    let path = walk.path.as_slice();
    walk.state
        .row_bounds
        .get(path)
        .or_else(|| walk.state.inline_bounds.get(path))
        .copied()
}

fn place_against_row(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    used: &UsedStyle,
    rect: PhysicalRect,
    walk: &mut AbsWalk<'_>,
) -> Result<(), LayoutError> {
    let saved = walk.row_cb.take();
    let saved_groups = std::mem::take(walk.groups);
    let saved_cb = walk.cb_node;
    let saved_group_here = walk.group_here;
    // This inline or row is the containing block. It has no box fragment, so
    // descendants stay on the outer walk instead of being reparented.
    walk.group_here = false;
    walk.cb_node = element.node;
    walk.row_cb = Some(RowCb {
        cb: AbsContaining {
            width: rect.width,
            height: rect.height,
            ltr: used.direction == ae_text::BaseDirection::Ltr,
        },
        origin: (rect.x, rect.y),
    });
    let placed = descend_abs_children(element, inherited, used, false, walk);
    walk.row_cb = saved;
    *walk.groups = saved_groups;
    walk.cb_node = saved_cb;
    walk.group_here = saved_group_here;
    placed
}

/// Descends through `element`, recording it when it groups opacity or a filter.
fn descend_through(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    used: &UsedStyle,
    fixed_only: bool,
    walk: &mut AbsWalk<'_>,
) -> Result<(), LayoutError> {
    let group = if walk.group_here && inline_effect_group(element.style) {
        element.node
    } else {
        None
    };
    if let Some(slot) = group {
        walk.groups.push(slot);
    }
    let placed = descend_abs_children(element, inherited, used, fixed_only, walk);
    if group.is_some() {
        walk.groups.pop();
    }
    placed
}

fn descend_abs_children(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    used: &UsedStyle,
    fixed_only: bool,
    walk: &mut AbsWalk<'_>,
) -> Result<(), LayoutError> {
    let next = inherited.child(used);
    for (index, child) in element.children.iter().enumerate() {
        walk.path.push(index);
        place_abs_descendant(child, &next, used.display, fixed_only, walk)?;
        walk.path.pop();
    }
    Ok(())
}

/// Solves and lays out one out-of-flow box against `walk`'s containing block.
///
/// Absolute and fixed share the solver; only the containing block differs
/// (CSS 2.2 §9.6.1, §10.3.7, and §10.6.4). Static flow boxes pass their
/// descendants’ hypothetical positions up to the positioned ancestor.
fn place_out_of_flow(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    value: &str,
    walk: &mut AbsWalk<'_>,
) -> Result<(), LayoutError> {
    // A fragmented containing block is not the continuous padding edge, and
    // this box tree has no fragmentainer-anchored containing block to attach
    // the box to. Spec: CSS Fragmentation 3 §4. Skip the subtree; the counter
    // keeps the gap visible instead of aborting the document.
    if walk.fragmented {
        walk.state.dropped_out_of_flow = walk.state.dropped_out_of_flow.saturating_add(1);
        return Ok(());
    }
    let row = walk.row_cb.as_ref().filter(|_| value == "absolute");
    let cb = if value == "fixed" {
        walk.fixed_cb.as_ref().unwrap_or(walk.cb)
    } else {
        row.map_or(walk.cb, |row| &row.cb)
    };
    let origin = row.map_or(walk.origin, |row| row.origin);
    // A table-row does not record a static position. Definite insets do not need one.
    let static_pos = if row.is_some() {
        None
    } else {
        walk.state
            .static_anchors
            .get(walk.path.as_slice())
            .map(|anchor| AbsStatic {
                inline: Some(if anchor.ltr {
                    anchor.x - walk.origin.0
                } else {
                    walk.origin.0 + walk.cb.width - anchor.x
                }),
                block: anchor.y.map(|y| y - walk.origin.1),
                ltr: anchor.ltr,
                inline_align: anchor.inline_align,
                block_align: anchor.block_align,
            })
    };
    let mut laid = layout_absolute(element, inherited, cb, origin, walk.ctx, static_pos)?;
    walk.state.dropped_out_of_flow = walk
        .state
        .dropped_out_of_flow
        .saturating_add(laid.dropped_out_of_flow);
    prepend_path(&mut laid.containers, walk.path);
    walk.state.containers.append(&mut laid.containers);
    // The viewport shift belongs to the root walk only. A transform or filter
    // containing block already positions the box on its own padding edge.
    if value == "fixed" && walk.ctx.role == Role::Root {
        let (dx, dy) = walk.ctx.fixed_viewport_adjust;
        shift_fragment(&mut laid.fragment, dx, dy);
    }
    attach_out_of_flow(laid.fragment, walk);
    Ok(())
}

/// Parents an out-of-flow box under the innermost opacity or filter ancestor
/// between its containing block and itself. The box stays a child of the
/// containing block when no such ancestor exists, or when that ancestor's
/// fragment was not laid out.
fn attach_out_of_flow(mut fragment: Fragment, walk: &mut AbsWalk<'_>) {
    let group = walk
        .group_here
        .then_some(())
        .and_then(|()| walk.groups.last().copied());
    let Some(group) = group else {
        walk.state.children.push(fragment);
        return;
    };
    fragment.clip_from = walk.cb_node;
    if let Some(parent) = find_fragment(&mut walk.state.children, group) {
        parent.children.push(fragment);
        return;
    }
    fragment.clip_from = None;
    walk.state.children.push(fragment);
}

fn find_fragment(fragments: &mut [Fragment], node: NodeSlot) -> Option<&mut Fragment> {
    let mut rest = fragments;
    while let Some((first, tail)) = rest.split_first_mut() {
        if first.node == Some(node) {
            return Some(first);
        }
        if let Some(found) = find_fragment(&mut first.children, node) {
            return Some(found);
        }
        rest = tail;
    }
    None
}

/// Skips the out-of-flow boxes this walk owns below `element`, and counts them.
///
/// Spec: CSS Position 3 §2 and §3.1. The containing block of an out-of-flow box
/// is an ancestor box; when the nearest positioned ancestor generates no box
/// this walk can carry a containing block on (a relative inline inside an
/// atomic inline or a table cell, or a boxless `transform` containing block),
/// the box tree cannot represent the placement. The subtree is skipped instead
/// of aborting the document, and the layout result's `dropped_out_of_flow`
/// counter keeps the gap visible.
fn drop_out_of_flow(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    display: Display,
    fixed_only: bool,
    walk: &mut AbsWalk<'_>,
) -> Result<(), LayoutError> {
    let dropped = count_owned_out_of_flow(element, inherited, display, fixed_only, walk)?;
    walk.state.dropped_out_of_flow = walk.state.dropped_out_of_flow.saturating_add(dropped);
    Ok(())
}

/// Counts the out-of-flow subtrees this walk owns below `element`.
///
/// A box that laid itself out already placed its own out-of-flow descendants,
/// so only the boxes this walk would have placed are counted, and each counted
/// root drops its whole subtree.
fn count_owned_out_of_flow(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    display: Display,
    fixed_only: bool,
    walk: &AbsWalk<'_>,
) -> Result<usize, LayoutError> {
    let mut count = 0;
    for child in &element.children {
        let Node::Element(child) = child else {
            continue;
        };
        let used = walk.ctx.cache.resolve_fontless(child.style, inherited)?;
        if used.display == Display::None {
            continue;
        }
        match used.position {
            Position::Fixed if walk.place_fixed => {
                count += 1;
                continue;
            }
            Position::Absolute if !fixed_only => {
                count += 1;
                continue;
            }
            _ => {}
        }
        if used.position.is_out_of_flow() {
            // The walk that owns this box, or the box's own layout, places the
            // subtree; this walk leaves it alone.
            continue;
        }
        if laid_out_as_box(display, &used)
            && (used.position != Position::Static || forms_fixed_containing_block(child.style))
        {
            continue;
        }
        count += count_owned_out_of_flow(
            child,
            &inherited.child(&used),
            used.display,
            fixed_only,
            walk,
        )?;
    }
    Ok(count)
}

/// Properties whose specified value other than `none` makes a box the
/// containing block of absolute and fixed descendants.
///
/// Spec: CSS Transforms 1 §2, CSS Transforms 2 §2 (`translate`/`rotate`/`scale`),
/// CSS Filter Effects 1 §2 (`filter`), and Filter Effects 2 (`backdrop-filter`).
const FIXED_CB_PROPERTIES: [&str; 8] = [
    "transform",
    "translate",
    "rotate",
    "scale",
    "perspective",
    "filter",
    "backdrop-filter",
    "-webkit-backdrop-filter",
];

/// Filter properties that still establish a containing block on non-replaced
/// inline boxes (CSS Filter Effects 1 §2 / Filter Effects 2).
const INLINE_FIXED_CB_PROPERTIES: [&str; 3] =
    ["filter", "backdrop-filter", "-webkit-backdrop-filter"];

fn forms_inline_fixed_containing_block(style: &ComputedStyle) -> bool {
    INLINE_FIXED_CB_PROPERTIES
        .iter()
        .any(|property| specified_not_none(style, property))
        || matches!(
            style.get("will-change"),
            Some(PropertyValue::Keyword(kw))
                if INLINE_FIXED_CB_PROPERTIES
                    .iter()
                    .any(|name| kw.eq_ignore_ascii_case(name))
        )
        || matches!(
            style.get("will-change"),
            Some(PropertyValue::Tokens(tokens))
                if tokens.iter().any(|tok| matches!(
                    tok,
                    ComponentValue::PreservedToken(Token::Ident(id))
                        if INLINE_FIXED_CB_PROPERTIES
                            .iter()
                            .any(|name| id.eq_ignore_ascii_case(name))
                ))
        )
}

/// CSS Positioned Layout §2.1. Properties establishing a containing block
/// for fixed descendants, shared by layout and CSSOM View offset queries.
#[must_use]
pub fn forms_fixed_containing_block(style: &ComputedStyle) -> bool {
    FIXED_CB_PROPERTIES
        .iter()
        .any(|property| specified_not_none(style, property))
        || will_change_forms_containing_block(style.get("will-change"))
}

fn specified_not_none(style: &ComputedStyle, property: &str) -> bool {
    match style.get(property) {
        None => false,
        Some(PropertyValue::Keyword(keyword)) => !keyword.eq_ignore_ascii_case("none"),
        Some(_) => true,
    }
}

fn will_change_forms_containing_block(value: Option<&PropertyValue>) -> bool {
    match value {
        Some(PropertyValue::Keyword(keyword)) => names_fixed_containing_block(keyword),
        Some(PropertyValue::Tokens(tokens)) => {
            tokens.iter().any(token_names_fixed_containing_block)
        }
        None | Some(_) => false,
    }
}

fn names_fixed_containing_block(ident: &str) -> bool {
    FIXED_CB_PROPERTIES
        .iter()
        .any(|name| ident.eq_ignore_ascii_case(name))
}

fn token_names_fixed_containing_block(value: &ComponentValue) -> bool {
    match value {
        ComponentValue::PreservedToken(Token::Ident(ident)) => names_fixed_containing_block(ident),
        ComponentValue::Function { value, .. } | ComponentValue::SimpleBlock { value, .. } => {
            value.iter().any(token_names_fixed_containing_block)
        }
        ComponentValue::PreservedToken(_) => false,
    }
}

/// True when this element's own layout already placed its absolute descendants.
///
/// Block-level boxes, floats, flex and grid items, and table cells run
/// `layout_block`. An atomic inline does too (`inline-block`, `inline-flex`,
/// `inline-grid`, `inline-table`): its principal box is the containing block
/// for its absolutes (CSS 2.2 §10.1). A non-atomic inline is not a principal
/// box, and `display: math` does not run that placement.
fn laid_out_as_box(parent: Display, used: &UsedStyle) -> bool {
    if used.float_side.is_some() {
        return true;
    }
    if matches!(
        used.display,
        Display::InlineBlock | Display::InlineFlex | Display::InlineGrid | Display::InlineTable
    ) {
        return true;
    }
    match parent {
        Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid => true,
        Display::Table
        | Display::InlineTable
        | Display::TableRow
        | Display::TableRowGroup
        | Display::TableHeaderGroup
        | Display::TableFooterGroup => table_lays_out_cell(used.display),
        Display::None
        | Display::Block
        | Display::Inline
        | Display::InlineBlock
        | Display::FlowRoot
        | Display::TableCell
        | Display::TableCaption
        | Display::TableColumn
        | Display::TableColumnGroup
        | Display::Ruby
        | Display::RubyBase
        | Display::RubyText
        | Display::RubyBaseContainer
        | Display::RubyTextContainer
        | Display::Math
        | Display::BlockMath => is_block_level(used.display),
    }
}

fn table_lays_out_cell(display: Display) -> bool {
    !matches!(
        display,
        Display::TableCaption
            | Display::TableColumn
            | Display::TableColumnGroup
            | Display::TableRow
            | Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
    )
}

fn prepend_path(containers: &mut [LaidQueryContainer], path: &[usize]) {
    for container in containers {
        for (offset, index) in path.iter().enumerate() {
            container.path.insert(offset, *index);
        }
    }
}

/// Records the hypothetical static position of each out-of-flow block.
///
/// Spec: CSS 2.2 §9.7 and §10.3.7. Absolute and fixed blockify, then take the
/// margin edge they would have had as `position: static`. Preceding inline
/// content is that hypothetical box's anonymous block. A float, a non-empty
/// exclusion space, or a fragmented measure leaves the position unrecorded.
pub(super) fn note_ifc_static_absolutes(
    element: &ElementNode<'_>,
    items: &[InlineItem<'_>],
    env: &BoxEnv<'_>,
    exclusions: &ExclusionSpace,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    if !state.floats.is_empty() || !exclusions.is_empty() {
        return Ok(());
    }
    let inherited = env.ctx.inherited.child(env.style);
    for (index, child) in element.children.iter().enumerate() {
        let Node::Element(node) = child else { continue };
        let used = resolve_cached(node.style, &inherited, Some(env.ctx.cache.as_ref()))?;
        if used.display == Display::None {
            continue;
        }
        if used.float_side.is_some() && !used.position.is_out_of_flow() {
            return Ok(());
        }
        if used.position.is_out_of_flow() && static_block(&used) {
            let end = items.partition_point(|item| item.origin < index);
            record_static_after(index, &used, element, &items[..end], env, exclusions, state)?;
        }
    }
    let horizontal = !matches!(
        element.style.get("writing-mode"),
        Some(PropertyValue::Keyword(mode)) if mode != "horizontal-tb"
    );
    if horizontal {
        note_nested_inline_static_absolutes(
            element,
            element,
            &inherited,
            &[],
            items,
            env,
            exclusions,
            state,
        )?;
    }
    Ok(())
}

/// Records the static position of an out-of-flow block nested in non-atomic
/// inline content.
///
/// Spec: CSS 2.2 §10.3.7 and §10.6.4. A positioned descendant blockifies, so
/// its hypothetical box breaks out of those inline ancestors: its inline-start
/// edge is the containing block container's content edge, and its block-start
/// edge follows any preceding in-flow content in the block container (including
/// `border-top + padding-top`).
#[allow(clippy::too_many_arguments)]
fn note_nested_inline_static_absolutes(
    root_parent: &ElementNode<'_>,
    element: &ElementNode<'_>,
    inherited: &Inherited,
    prefix: &[usize],
    items: &[InlineItem<'_>],
    env: &BoxEnv<'_>,
    exclusions: &ExclusionSpace,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    for (index, child) in element.children.iter().enumerate() {
        let Node::Element(child) = child else {
            continue;
        };
        let mut path = prefix.to_vec();
        path.push(index);
        let used = resolve_cached(child.style, inherited, Some(env.ctx.cache.as_ref()))?;
        if used.display == Display::None {
            continue;
        }
        if used.position.is_out_of_flow() {
            if prefix.is_empty() {
                continue;
            }
            if static_block(&used) && !static_position_inline_level(child.style, used.display) {
                let ltr = env.style.direction == ae_text::BaseDirection::Ltr;
                let content_left = env.style.border.left + env.metrics.padding.left;
                let end = items.partition_point(|item| item.origin < path[0]);
                let y = if end == 0 {
                    Some(static_top(&used, env.ctx, env.style, env.metrics, state))
                } else {
                    let probe =
                        flow_after_preceding(root_parent, &items[..end], env, exclusions, state)?;
                    if probe.break_token.is_some() || !probe.floats.is_empty() {
                        Some(state.cursor)
                    } else {
                        Some(static_top(&used, env.ctx, env.style, env.metrics, &probe))
                    }
                };
                state.static_anchors.insert(
                    path,
                    StaticAnchor {
                        x: if ltr {
                            content_left
                        } else {
                            content_left + env.metrics.solved.content
                        },
                        y,
                        ltr,
                        inline_align: 0.0,
                        block_align: 0.0,
                    },
                );
            }
            continue;
        }
        if used.float_side.is_some()
            || is_atomic_inline(used.display)
            || used.display != Display::Inline
        {
            continue;
        }
        note_nested_inline_static_absolutes(
            root_parent,
            child,
            &inherited.child(&used),
            &path,
            items,
            env,
            exclusions,
            state,
        )?;
    }
    Ok(())
}

/// Records an out-of-flow block child seen by the block child loop.
///
/// `run` is the inline content not yet flushed. A float in that run, a float
/// already in this box, or a non-empty exclusion space leaves the position
/// unrecorded. The real cursor and pending margin stay put.
pub(super) fn note_grouped_static(
    node: &Node<'_>,
    index: usize,
    parent: &ElementNode<'_>,
    run: &[InlineItem<'_>],
    env: &BoxEnv<'_>,
    exclusions: &ExclusionSpace,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    if !state.floats.is_empty() || !exclusions.is_empty() || run_contains_float(run) {
        return Ok(());
    }
    let Node::Element(element) = node else {
        return Ok(());
    };
    let used = resolve(element.style, &env.ctx.inherited.child(env.style))?;
    if !used.position.is_out_of_flow() || !static_block(&used) {
        return Ok(());
    }
    record_static_after(index, &used, parent, run, env, exclusions, state)
}

/// Whether the unpositioned box would have been inline-level. Its static
/// position is the logical inline position at which that box would have
/// started, rather than the block container's inline-start edge.
pub(super) fn static_position_inline_level(style: &ComputedStyle, display: Display) -> bool {
    if let Some(original) = style.pre_blockified_display.as_deref() {
        return matches!(
            original,
            "inline"
                | "inline-block"
                | "inline-flex"
                | "inline-grid"
                | "inline-table"
                | "inline-grid-lanes"
                | "inline grid-lanes"
                | "ruby"
                | "inline math"
                | "math"
        );
    }
    matches!(
        display,
        Display::Inline
            | Display::InlineBlock
            | Display::InlineFlex
            | Display::InlineGrid
            | Display::InlineTable
            | Display::Ruby
            | Display::Math
    )
}

/// `position` is absolute or fixed, so the hypothetical box is block-level.
///
/// Spec: CSS 2.2 §9.7.
fn static_block(used: &UsedStyle) -> bool {
    is_block_level(blockify(used.display, Role::Float))
}

fn run_contains_float(run: &[InlineItem<'_>]) -> bool {
    run.iter()
        .any(|item| matches!(item.body, InlineBody::Float(_)))
}

fn record_static_after(
    index: usize,
    used: &UsedStyle,
    parent: &ElementNode<'_>,
    preceding: &[InlineItem<'_>],
    env: &BoxEnv<'_>,
    exclusions: &ExclusionSpace,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    if preceding.is_empty() {
        push_static_anchor(index, used, env.ctx, env.style, env.metrics, state);
        return Ok(());
    }
    let probe = flow_after_preceding(parent, preceding, env, exclusions, state)?;
    if probe.break_token.is_some() || !probe.floats.is_empty() {
        return Ok(());
    }
    let (path, anchor) = static_anchor(index, used, env.ctx, env.style, env.metrics, &probe);
    state.static_anchors.insert(path, anchor);
    Ok(())
}

/// Lays `preceding` out as the anonymous block a static box would follow.
///
/// The real flow is untouched. A collapsed whitespace run leaves the cursor
/// where it was.
fn flow_after_preceding(
    parent: &ElementNode<'_>,
    preceding: &[InlineItem<'_>],
    env: &BoxEnv<'_>,
    exclusions: &ExclusionSpace,
    state: &FlowState,
) -> Result<FlowState, LayoutError> {
    let mut probe = FlowState::new(state.cursor);
    probe.pending = state.pending;
    probe.placed_in_flow = state.placed_in_flow;
    probe.saw_line = state.saw_line;
    let mut probe_exclusions = exclusions.clone();
    let laid = layout_anonymous_run(parent, preceding, env, &mut probe_exclusions, &probe)?;
    adopt_child(laid, None, Clear::None, env, &probe_exclusions, &mut probe);
    Ok(probe)
}

fn push_static_anchor(
    index: usize,
    used: &UsedStyle,
    ctx: &BlockContext<'_>,
    style: &UsedStyle,
    metrics: &BoxMetrics,
    state: &mut FlowState,
) {
    let (path, anchor) = static_anchor(index, used, ctx, style, metrics, state);
    state.static_anchors.insert(path, anchor);
}

fn static_anchor(
    index: usize,
    used: &UsedStyle,
    ctx: &BlockContext<'_>,
    style: &UsedStyle,
    metrics: &BoxMetrics,
    flow: &FlowState,
) -> (Vec<usize>, StaticAnchor) {
    let ltr = style.direction == ae_text::BaseDirection::Ltr;
    let content_left = style.border.left + metrics.padding.left;
    (
        vec![index],
        StaticAnchor {
            x: if ltr {
                content_left
            } else {
                content_left + metrics.solved.content
            },
            y: Some(static_top(used, ctx, style, metrics, flow)),
            ltr,
            inline_align: 0.0,
            block_align: 0.0,
        },
    )
}

/// Hypothetical top margin edge, relative to this box’s border edge.
///
/// Spec: CSS 2.2 §10.6.4. Same adjoining rules as [`flow_border_y`], including
/// collapse through a parent with no border-top, padding-top, or min-height.
/// Nothing is written back onto `state`, so the margin is not exported.
fn static_top(
    used: &UsedStyle,
    ctx: &BlockContext<'_>,
    style: &UsedStyle,
    metrics: &BoxMetrics,
    state: &FlowState,
) -> f64 {
    let can_top =
        !establishes_bfc(style, ctx.role) && style.border.top <= EPS && metrics.padding.top <= EPS;
    let margin_top = margin_px(
        &used.margin.top,
        used.font_size,
        used.root_font_size,
        metrics.solved.content,
    )
    .unwrap_or(0.0);
    let collapsed = Collapse::from_margin(margin_top);
    let tentative = state.cursor + state.pending.adjoin(collapsed).size();
    let border_y = if !state.placed_in_flow && can_top {
        state.cursor
    } else {
        tentative
    };
    border_y - margin_top
}

pub(super) fn layout_positioned_root(
    element: &ElementNode<'_>,
    ctx: &BlockContext<'_>,
    style: &UsedStyle,
) -> Result<LaidBox, LayoutError> {
    let icb_height = ctx
        .constraint
        .available_block
        .filter(|height| height.is_finite());
    if icb_height.is_none() && both_block_insets_set(style) {
        return Err(LayoutError::unsupported("height", "%"));
    }
    let cb = AbsContaining {
        width: ctx.constraint.available_inline,
        height: icb_height.unwrap_or(1.0e15),
        ltr: style.direction == ae_text::BaseDirection::Ltr,
    };
    let inline_content = absolute_inline_content(
        element,
        style,
        ctx.fonts,
        &ctx.inherited,
        Some(ctx.cache.as_ref()),
    )?;
    let block_content = absolute_block_content(element, style, ctx.fonts, &ctx.inherited)?;
    let solved = solve_absolute_basis(style, cb, None, inline_content, block_content, icb_height)?;
    let constraint = ConstraintSpace {
        available_inline: cb.width,
        available_block: icb_height.or(Some(solved.content_height)),
        percentage_inline_basis: cb.width,
        percentage_block_basis: icb_height.or(Some(solved.content_height)),
        bfc_inline_offset: 0.0,
        bfc_block_offset: 0.0,
        fragmentainer_block_size: ctx.constraint.fragmentainer_block_size,
        scroll_inline: 0.0,
        scroll_block: 0.0,
    };
    let mut inner = BlockContext::with_cache(
        ctx.fonts,
        &constraint,
        Role::Root,
        ctx.resume,
        ctx.inherited,
        Rc::clone(&ctx.cache),
    );
    inner.forced_content_width = Some(solved.content_width);
    inner.forced_content_height = Some(solved.content_height);
    inner.fixed_viewport_adjust = (-solved.border_x, -solved.border_y);
    inner.shape_axes = ctx.shape_axes;
    let mut exclusions = ExclusionSpace::new();
    let mut laid = layout_block(element, &inner, &mut exclusions)?;
    shift_fragment(&mut laid.fragment, solved.border_x, solved.border_y);
    Ok(laid)
}

fn both_block_insets_set(style: &UsedStyle) -> bool {
    !matches!(style.inset.top, crate::used::Specified::Auto)
        && !matches!(style.inset.bottom, crate::used::Specified::Auto)
}

fn layout_absolute(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    cb: &AbsContaining,
    origin: (f64, f64),
    ctx: &BlockContext<'_>,
    static_pos: Option<AbsStatic>,
) -> Result<LaidBox, LayoutError> {
    let used = resolve(element.style, inherited)?;
    let intrinsic = absolute_inline_content(
        element,
        &used,
        ctx.fonts,
        inherited,
        Some(ctx.cache.as_ref()),
    )?;
    let block_intrinsic = absolute_block_content(element, &used, ctx.fonts, inherited)?;
    let constraint = ConstraintSpace {
        available_inline: cb.width,
        available_block: Some(cb.height),
        percentage_inline_basis: cb.width,
        percentage_block_basis: Some(cb.height),
        bfc_inline_offset: 0.0,
        bfc_block_offset: 0.0,
        fragmentainer_block_size: None,
        scroll_inline: 0.0,
        scroll_block: 0.0,
    };
    let (solved, mut laid) =
        match solve_absolute(&used, *cb, static_pos, intrinsic, block_intrinsic) {
            Ok(solved) => {
                let mut abs_ctx = BlockContext::with_cache(
                    ctx.fonts,
                    &constraint,
                    Role::InFlow,
                    None,
                    *inherited,
                    Rc::clone(&ctx.cache),
                );
                abs_ctx.forced_content_width = Some(solved.content_width);
                abs_ctx.forced_content_height = Some(solved.content_height);
                abs_ctx.shape_axes = ctx.shape_axes;
                let mut exclusions = ExclusionSpace::new();
                let laid = layout_block(element, &abs_ctx, &mut exclusions)?;
                (solved, laid)
            }
            // Spec: CSS 2.2 §10.6.4 — an `auto` block size is the content
            // height. Flex, grid, table, and replaced boxes have no block
            // intrinsic before layout, so measure the laid-out content once
            // and solve the block axis from it instead of refusing the page.
            Err(err) if auto_height_needs_content(&err) => {
                let provisional = solve_absolute(&used, *cb, static_pos, intrinsic, Some(0.0))?;
                let mut abs_ctx = BlockContext::with_cache(
                    ctx.fonts,
                    &constraint,
                    Role::InFlow,
                    None,
                    *inherited,
                    Rc::clone(&ctx.cache),
                );
                abs_ctx.forced_content_width = Some(provisional.content_width);
                abs_ctx.shape_axes = ctx.shape_axes;
                let mut exclusions = ExclusionSpace::new();
                let laid = layout_block(element, &abs_ctx, &mut exclusions)?;
                let content =
                    (laid.fragment.rect.height - absolute_extra_y(&used, cb.width)).max(0.0);
                let solved = solve_absolute(&used, *cb, static_pos, intrinsic, Some(content))?;
                (solved, laid)
            }
            Err(err) => return Err(err),
        };
    shift_fragment(
        &mut laid.fragment,
        origin.0 + solved.border_x,
        origin.1 + solved.border_y,
    );
    Ok(laid)
}

/// Whether the solver stopped on an `auto` block size that needs the
/// laid-out content (CSS 2.2 §10.6.4).
fn auto_height_needs_content(err: &LayoutError) -> bool {
    matches!(
        err,
        LayoutError::Unsupported { property, value } if property == "height" && value == "auto"
    )
}

/// Border and padding on the block axis, resolving percentage padding against
/// the containing block inline size (CSS 2.2 §8.4).
fn absolute_extra_y(used: &UsedStyle, basis: f64) -> f64 {
    used.border.vertical()
        + padding_px(
            &used.padding.top,
            used.font_size,
            used.root_font_size,
            basis,
        )
        + padding_px(
            &used.padding.bottom,
            used.font_size,
            used.root_font_size,
            basis,
        )
}

/// Min-content and max-content of an absolute's inline content.
///
/// Spec: CSS 2.2 §10.3.7. Reuses the normal inline/flex/grid intrinsic content
/// measurement so replaced, fixed-width, and flex/grid children contribute
/// their shrink-to-fit sizes while keeping this box's border and padding in the
/// absolute solver's `extra`.
fn absolute_inline_content(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
    cache: Option<&LayoutCache>,
) -> Result<(f64, f64), LayoutError> {
    content_intrinsic_used(element, used, fonts, inherited, cache)
}

/// Max-content block size of an absolute's content, when this engine has one.
///
/// Spec: CSS 2.2 §10.6.4. Only a box that blockifies to a plain block
/// container has a block intrinsic here. A flex, grid, or table absolute
/// returns `None`, and the solver keeps its auto block size unsupported
/// instead of sizing it at `0`. This box's border and padding stay in the
/// absolute solver's `extra` and are not added here.
fn absolute_block_content(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
) -> Result<Option<f64>, LayoutError> {
    // Out-of-flow boxes blockify as a float does (CSS 2.2 §9.7).
    match blockify(used.display, Role::Float) {
        Display::Block | Display::FlowRoot => block_content_height(element, used, fonts, inherited),
        Display::None
        | Display::Inline
        | Display::InlineBlock
        | Display::Flex
        | Display::InlineFlex
        | Display::Grid
        | Display::InlineGrid
        | Display::Table
        | Display::InlineTable
        | Display::TableRow
        | Display::TableRowGroup
        | Display::TableHeaderGroup
        | Display::TableFooterGroup
        | Display::TableCell
        | Display::TableCaption
        | Display::TableColumn
        | Display::TableColumnGroup
        | Display::Ruby
        | Display::RubyBase
        | Display::RubyText
        | Display::RubyBaseContainer
        | Display::RubyTextContainer
        | Display::Math
        | Display::BlockMath => Ok(None),
    }
}

/// Content block size of a plain block container.
///
/// Spec: CSS 2.2 §10.6.3 and §10.6.4. In-flow block children stack, and a
/// run of inline content contributes one max-content line. `display: none`
/// and out-of-flow children are skipped. A child kind with no block
/// intrinsic (flex, grid, table, atomic inline, or a float), a cleared
/// child, a percentage that needs a basis, or a nonzero child block margin
/// (margin collapsing is not part of this intrinsic) returns `None`.
fn block_content_height(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
) -> Result<Option<f64>, LayoutError> {
    let child_inherited = inherited.child(used);
    let mut total = 0.0_f64;
    let mut run: Option<f64> = None;
    for child in &element.children {
        match child {
            Node::Text(text) => {
                if !text.trim().is_empty() {
                    run = Some(run.unwrap_or(0.0).max(line_box_height(used, fonts)));
                }
            }
            Node::Element(nested) => {
                let nested_used = resolve(nested.style, &child_inherited)?;
                if nested_used.display == Display::None || nested_used.position.is_out_of_flow() {
                    continue;
                }
                if nested_used.float_side.is_some() || nested_used.clear != Clear::None {
                    return Ok(None);
                }
                if is_block_level(nested_used.display) {
                    if let Some(height) = run.take() {
                        total += height;
                    }
                    if !matches!(nested_used.display, Display::Block | Display::FlowRoot) {
                        return Ok(None);
                    }
                    let Some(height) =
                        block_child_height(nested, &nested_used, fonts, &child_inherited)?
                    else {
                        return Ok(None);
                    };
                    total += height;
                } else if is_atomic_inline(nested_used.display) {
                    return Ok(None);
                } else {
                    match inline_line_height(nested, &nested_used, fonts, &child_inherited)? {
                        InlineLine::Unsupported => return Ok(None),
                        InlineLine::Empty => {}
                        InlineLine::Height(height) => {
                            run = Some(run.unwrap_or(0.0).max(height));
                        }
                    }
                }
            }
        }
    }
    if let Some(height) = run {
        total += height;
    }
    Ok(Some(total))
}

/// Border-box block size of one in-flow block child in the block intrinsic.
///
/// Spec: CSS 2.2 §10.6.3. A definite height stands; an auto or
/// percentage height (indefinite here) recurses into the content.
/// `min-height` and `max-height` constrain max first, then min, as in
/// §10.7. A nonzero block margin or a percentage padding returns `None`.
fn block_child_height(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
) -> Result<Option<f64>, LayoutError> {
    for margin in [&used.margin.top, &used.margin.bottom] {
        match definite_intrinsic(margin, used) {
            IntrinsicPx::MissingBasis => return Ok(None),
            IntrinsicPx::Px(px) if px.abs() > EPS => return Ok(None),
            IntrinsicPx::Auto | IntrinsicPx::Px(_) => {}
        }
    }
    let font = used.font_size;
    let root = used.root_font_size;
    let Some(top) = resolve_length(&used.padding.top, font, root, None) else {
        return Ok(None);
    };
    let Some(bottom) = resolve_length(&used.padding.bottom, font, root, None) else {
        return Ok(None);
    };
    let extra = used.border.vertical() + top.max(0.0) + bottom.max(0.0);
    let specified = resolve_specified(&used.height, font, root, None);
    let mut content = if let Some(content) = content_width_spec(specified, used.box_sizing, extra) {
        content
    } else {
        let Some(content) = block_content_height(element, used, fonts, inherited)? else {
            return Ok(None);
        };
        content
    };
    let max = resolve_specified(&used.max_height, font, root, None);
    if let Some(limit) = content_width_spec(max, used.box_sizing, extra) {
        content = content.min(limit);
    }
    let min = resolve_specified(&used.min_height, font, root, None);
    if let Some(limit) = content_width_spec(min, used.box_sizing, extra) {
        content = content.max(limit);
    }
    Ok(Some(content + extra))
}

/// Inline text outcome for the block intrinsic.
enum InlineLine {
    /// A subtree with no block intrinsic (a block-level, atomic-inline,
    /// cleared, or floated descendant).
    Unsupported,
    /// An inline subtree with no text, which opens no line.
    Empty,
    /// One line at this height.
    Height(f64),
}

/// Line height of one inline element's text, for the block intrinsic.
fn inline_line_height(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
) -> Result<InlineLine, LayoutError> {
    let child_inherited = inherited.child(used);
    let mut height: Option<f64> = None;
    for child in &element.children {
        match child {
            Node::Text(text) => {
                if !text.trim().is_empty() {
                    height = Some(height.unwrap_or(0.0).max(line_box_height(used, fonts)));
                }
            }
            Node::Element(nested) => {
                let nested_used = resolve(nested.style, &child_inherited)?;
                if nested_used.display == Display::None || nested_used.position.is_out_of_flow() {
                    continue;
                }
                if nested_used.float_side.is_some()
                    || nested_used.clear != Clear::None
                    || is_block_level(nested_used.display)
                    || is_atomic_inline(nested_used.display)
                {
                    return Ok(InlineLine::Unsupported);
                }
                match inline_line_height(nested, &nested_used, fonts, &child_inherited)? {
                    InlineLine::Unsupported => return Ok(InlineLine::Unsupported),
                    InlineLine::Empty => {}
                    InlineLine::Height(line) => {
                        height = Some(height.unwrap_or(0.0).max(line));
                    }
                }
            }
        }
    }
    Ok(match height {
        Some(height) => InlineLine::Height(height),
        None => InlineLine::Empty,
    })
}

/// The strut line-box height for `used`, as in `inline::strut`.
///
/// Spec: CSS 2.2 §10.8.1. A definite `line-height` stands; otherwise the
/// face's ascent, descent, and line gap sum at the used font size.
fn line_box_height(used: &UsedStyle, fonts: &FontSet) -> f64 {
    if let Some(height) = used.line_height {
        return height.max(0.0);
    }
    let index = fonts.match_family(&used.font).unwrap_or(0);
    let Some(face) = fonts.get(index) else {
        return used.font_size;
    };
    let (ascent, descent, gap) = face.line_box();
    let ascent = face.scale_px(ascent, used.font_size);
    let descent = face.scale_px(descent.abs(), used.font_size);
    let gap = face.scale_px(gap, used.font_size);
    (ascent + descent + gap).max(0.0)
}

/// A specified length outcome with no percentage basis, for the intrinsic.
enum IntrinsicPx {
    /// A percentage that needs a basis.
    MissingBasis,
    /// `auto` or `none`.
    Auto,
    /// A definite length in pixels.
    Px(f64),
}

/// A specified length with no percentage basis, for the block intrinsic.
fn definite_intrinsic(spec: &Specified, used: &UsedStyle) -> IntrinsicPx {
    match spec {
        Specified::Auto
        | Specified::None
        | Specified::MinContent
        | Specified::MaxContent
        | Specified::FitContent => IntrinsicPx::Auto,
        Specified::Length(length) => {
            match resolve_length(length, used.font_size, used.root_font_size, None) {
                Some(px) => IntrinsicPx::Px(px),
                None => IntrinsicPx::MissingBasis,
            }
        }
    }
}
