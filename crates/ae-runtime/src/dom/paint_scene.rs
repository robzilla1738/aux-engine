//! What the display-list builder reads from a live document.
//!
//! The cold painter (`ae-page`), the window's retained renderer (`ae-shell`)
//! and CSSOM View hit testing all build their display lists through here, so
//! what is painted and what is hit cannot drift apart.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::parse_component_values_str;
use ae_css::values::ValueContext;
use ae_dom::{Document, DomError, SlotAssignments};
use ae_layout::{Fragment, FragmentKind, FragmentTree};
use ae_paint::{DisplayListBuilder, HitTestScene, fragment_slot};
use ae_raster::Point;
use ae_render_tree::StyleMap;
use ae_style::{ComputedStyle, PropertyValue};

const HTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";

/// Hands `builder` what it cannot read from fragments and styles: DOM
/// parentage, the selection, element scroll offsets and tree order.
///
/// # Errors
/// Returns a boundary error when a fragment's node or the stored selection is
/// not in `document`.
pub fn configure_builder(
    builder: &mut DisplayListBuilder<'_>,
    document: &Document,
    cascade: &StyleMap,
    tree: &FragmentTree,
) -> Result<(), DomError> {
    builder.set_dom_parents(dom_parent_map(document, tree));
    builder.set_selected_fragments(selected_text_slots(&tree.root, document)?);
    if !document.element_scroll_offsets().is_empty() {
        let offsets = document
            .element_scroll_offsets()
            .iter()
            .map(|(&slot, &(x, y))| (slot, Point { x, y }))
            .collect();
        builder.set_element_scroll_offsets(offsets);
    }
    builder.set_tree_order(document_tree_order(document, cascade)?);
    Ok(())
}

/// Sets the canvas background source, `width` by `height` CSS pixels.
///
/// Spec: CSS Backgrounds 3 §2.11.
///
/// # Errors
/// Returns a boundary error when the root element is not in `document`.
pub fn set_canvas_background<'a>(
    builder: &mut DisplayListBuilder<'a>,
    document: &Document,
    cascade: &'a StyleMap,
    tree: &FragmentTree,
    width: u32,
    height: u32,
) -> Result<(), DomError> {
    if let Some(root) = tree.root.node
        && let Some(style) = cascade.style(root)
    {
        let body = first_html_body(document, root)?
            .and_then(|slot| Some((slot, cascade.style(slot)?.as_ref())));
        builder.set_canvas_background((root, style), body, width, height);
    }
    Ok(())
}

/// Moves a document-space fragment tree to viewport coordinates for the given
/// document scroll offset. `position: fixed` boxes stay where layout put them.
///
/// Spec: CSS Position 3 §3.5.
pub fn scroll_into_viewport(tree: &mut FragmentTree, cascade: &StyleMap, scroll: (i32, i32)) {
    if scroll == (0, 0) {
        return;
    }
    tree.translate(-f64::from(scroll.0), -f64::from(scroll.1));
    anchor_fixed(&mut tree.root, cascade, scroll);
}

/// Shifts each `position: fixed` subtree by the scroll offset. Layout places a
/// fixed box against the viewport in root border-box coordinates, so this puts
/// it at the scrolled viewport origin in document space, and undoes a
/// whole-tree scroll translation in viewport space.
///
/// Spec: CSS Position 3 §3.5.
pub fn anchor_fixed(root: &mut Fragment, cascade: &StyleMap, scroll: (i32, i32)) {
    let (dx, dy) = (f64::from(scroll.0), f64::from(scroll.1));
    let mut stack = vec![root];
    while let Some(fragment) = stack.pop() {
        let fixed = fragment
            .node
            .and_then(|node| cascade.style(node))
            .is_some_and(|style| {
                matches!(
                    style.get("position"),
                    Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("fixed")
                )
            });
        if fixed {
            shift_fragment(fragment, dx, dy);
        } else {
            stack.extend(fragment.children.iter_mut());
        }
    }
}

/// Shifts one fragment subtree by `(dx, dy)` in CSS pixels.
fn shift_fragment(root: &mut Fragment, dx: f64, dy: f64) {
    let mut stack = vec![root];
    while let Some(fragment) = stack.pop() {
        fragment.rect.x += dx;
        fragment.rect.y += dy;
        for glyph in &mut fragment.glyphs {
            glyph.x += dx;
            glyph.y += dy;
        }
        stack.extend(fragment.children.iter_mut());
    }
}

/// The hit-test boxes of a laid-out document in viewport coordinates.
///
/// Spec: CSSOM View §5; CSS 2.2 Appendix E; CSS Transforms 2 §4.
///
/// # Errors
/// Returns a boundary error when a fragment's node is not in `document`.
pub fn hit_test_scene(
    document: &Document,
    cascade: &StyleMap,
    root: &Fragment,
) -> Result<HitTestScene, DomError> {
    let mut tree = FragmentTree { root: root.clone() };
    scroll_into_viewport(&mut tree, cascade, document.scroll_offset());
    let (styles, _keying, decorators) = paint_styles(&tree, cascade, document);
    let mut builder = DisplayListBuilder::new(&tree, &styles);
    builder.set_text_decorators(decorators);
    configure_builder(&mut builder, document, cascade, &tree)?;
    let _items = builder.build();
    Ok(builder.hit_test_scene())
}

/// The content box of each fragment whose element `is_frame` names: the size of
/// the viewport a nested browsing context is shown in.
///
/// Spec: WHATWG HTML §15.4.1.
#[must_use]
pub fn frame_content_sizes(
    cascade: &StyleMap,
    root: &Fragment,
    viewport: (f64, f64),
    is_frame: impl Fn(NodeSlot) -> bool,
) -> Vec<(NodeSlot, f64, f64)> {
    let mut sizes = Vec::new();
    // Each fragment with the width percentage padding resolves against.
    let mut stack = vec![(root, viewport.0)];
    while let Some((fragment, basis)) = stack.pop() {
        let style = fragment.node.and_then(|node| cascade.style(node));
        let padding = |name: &str| match style.and_then(|style| style.get(name)) {
            Some(PropertyValue::LengthPercentage(value)) => {
                let mut ctx = ValueContext::with_viewport(viewport.0, viewport.1);
                if let Some(style) = style {
                    ctx.font_size = style.computed_font_size_px(ctx.root_font_size, viewport);
                    ctx.root_metrics = style.root_metrics().unwrap_or_default();
                }
                ctx.percentage_basis = Some(basis);
                value.resolve(&ctx).unwrap_or(0.0).max(0.0)
            }
            _ => 0.0,
        };
        let width = (fragment.rect.width
            - fragment.border.left
            - fragment.border.right
            - padding("padding-left")
            - padding("padding-right"))
        .max(0.0);
        if let Some(slot) = fragment.node
            && fragment.box_pseudo.is_none()
            && !matches!(fragment.kind, FragmentKind::Text)
            && is_frame(slot)
        {
            let height = (fragment.rect.height
                - fragment.border.top
                - fragment.border.bottom
                - padding("padding-top")
                - padding("padding-bottom"))
            .max(0.0);
            sizes.push((slot, width, height));
        }
        for child in fragment.children.iter().rev() {
            stack.push((child, width));
        }
    }
    sizes
}

/// The first `body` child of an HTML root element.
///
/// Spec: CSS Backgrounds 3 §2.11.2. Only the first direct body in the HTML
/// namespace may supply the background of an HTML document.
fn first_html_body(document: &Document, root: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
    if document.element_namespace_uri(root)? != Some(HTML_NAMESPACE)
        || document.element_local_name(root)? != "html"
    {
        return Ok(None);
    }
    let mut child = document.first_child(root)?;
    while let Some(node) = child {
        if document.node_type(node)? == 1
            && document.element_namespace_uri(node)? == Some(HTML_NAMESPACE)
            && document.element_local_name(node)? == "body"
        {
            return Ok(Some(node));
        }
        child = document.next_sibling(node)?;
    }
    Ok(None)
}

/// Counters for the fragment-to-style keying pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StyleKeying {
    /// Fragments visited.
    pub fragments: usize,
    /// Element boxes given a style.
    pub element_fragments: usize,
    /// Text fragments given a style.
    pub text_fragments: usize,
    /// Text fragments with no style to inherit.
    pub text_without_style: usize,
    /// Element boxes the cascade had no style for.
    pub missing_element_styles: usize,
}

/// `::first-line` color active for the fragment currently being keyed.
#[derive(Clone)]
struct FirstLine {
    style: Arc<ComputedStyle>,
    originating: NodeSlot,
    /// Set once the block's first line box has been found.
    active: bool,
}

struct KeyCtx<'a> {
    document: &'a Document,
    cascade: &'a StyleMap,
    propagated_overflow: Option<NodeSlot>,
    styles: &'a mut ae_paint::StyleMap,
    keying: &'a mut StyleKeying,
    index: &'a mut u32,
    decorators: &'a mut ae_paint::TextDecorators,
    slots: &'a OnceCell<SlotAssignments>,
}

/// WHATWG DOM node type of a `Text` node.
const TEXT_NODE: u16 = 3;

/// DOM parent of every fragment node and its element ancestors, so paint can
/// follow the DOM tree for 3D rendering-context membership even where the
/// fragment tree hoists positioned boxes (CSS Transforms 2 §4).
fn dom_parent_map(document: &Document, tree: &FragmentTree) -> HashMap<NodeSlot, NodeSlot> {
    fn collect(fragment: &Fragment, out: &mut Vec<NodeSlot>) {
        if let Some(node) = fragment.node {
            out.push(node);
        }
        for child in &fragment.children {
            collect(child, out);
        }
    }
    let mut nodes = Vec::new();
    collect(&tree.root, &mut nodes);
    let mut parents = HashMap::new();
    for node in nodes {
        let mut cursor = node;
        loop {
            if parents.contains_key(&cursor) {
                break;
            }
            match document.parent(cursor) {
                Ok(Some(parent)) => {
                    parents.insert(cursor, parent);
                    cursor = parent;
                }
                Ok(None) | Err(_) => break,
            }
        }
    }
    parents
}

/// Spec: CSS 2.2 Appendix E and CSS Scoping §4. Positioned paint follows
/// flattened preorder, including assigned nodes at their slot position.
fn document_tree_order(
    document: &Document,
    styles: &StyleMap,
) -> Result<HashMap<NodeSlot, u32>, DomError> {
    let mut order = HashMap::new();
    let mut pending = vec![document.root()];
    while let Some(node) = pending.pop() {
        order.insert(
            node,
            u32::try_from(order.len()).map_err(|_| DomError::Capacity)?,
        );
        let assigned = styles.assigned_nodes(node);
        if !assigned.is_empty() {
            pending.extend(assigned.iter().rev());
            continue;
        }
        let container = if document.node_type(node)? == 1 {
            document.shadow_root_for_rendering(node)?.unwrap_or(node)
        } else {
            node
        };
        let mut child = document.last_child(container)?;
        while let Some(slot) = child {
            pending.push(slot);
            child = document.previous_sibling(slot)?;
        }
    }
    Ok(order)
}

/// Fragment slots of text runs that lie inside the document selection.
///
/// # Errors
/// Returns a boundary error when the stored selection or a fragment node is
/// not a point in `document`.
fn selected_text_slots(
    root: &Fragment,
    document: &Document,
) -> Result<HashSet<NodeSlot>, DomError> {
    let mut selected = HashSet::new();
    collect_selected_text(root, document, &mut 0, &mut selected)?;
    Ok(selected)
}

/// Records text-fragment slots whose characters lie inside the document selection.
///
/// The walk uses the same pre-order index as [`ae_paint::fragment_slot`] and the
/// display-list recorder, so a slot names the fragment paint is about to draw.
/// Geometry is that fragment's border box: layout already stored the line-box
/// slice of the shaped run (`x` at the run's start pen, width the advances,
/// height the line box). A run is selected when its governing element, an
/// ancestor of that element, or every non-empty direct text child is fully
/// contained in the range [`Document::set_selection`] stored. A partial
/// code-unit range inside one text node does not mark the run.
///
/// Spec: CSS Pseudo-Elements 4 §3.2 (highlight overlay) and §4 (highlight
/// bounds may cover the line box). WHATWG DOM §5.6 (range containment).
///
/// # Errors
/// Returns a boundary error when the stored selection or a fragment's node is
/// not a point in `document`.
fn collect_selected_text(
    root: &Fragment,
    document: &Document,
    index: &mut u32,
    selected: &mut HashSet<NodeSlot>,
) -> Result<(), DomError> {
    let mut stack = vec![root];
    while let Some(fragment) = stack.pop() {
        let slot = ae_paint::fragment_slot(*index);
        *index = index.saturating_add(1);
        if matches!(fragment.kind, FragmentKind::Text)
            && let Some(node) = fragment.node
            && text_run_is_selected(document, node)?
        {
            let _inserted = selected.insert(slot);
        }
        for child in fragment.children.iter().rev() {
            stack.push(child);
        }
    }
    Ok(())
}

/// Whether the text shaped for `node` is entirely inside the document selection.
///
/// `node` is the element whose character data the run belongs to.
///
/// # Errors
/// Returns a boundary error when `node` or the stored selection is not in the tree.
fn selection_contains_in_tree(document: &Document, slot: NodeSlot) -> Result<bool, DomError> {
    match document.selection_contains_node(slot) {
        Ok(contained) => Ok(contained),
        // A text run in a Shadow DOM tree is in a different tree than a
        // light-DOM selection range (and vice versa), so it is not selected.
        Err(DomError::WrongDocument) => Ok(false),
        Err(error) => Err(error),
    }
}

fn text_run_is_selected(document: &Document, node: NodeSlot) -> Result<bool, DomError> {
    if document.selection().range().is_none() {
        return Ok(false);
    }
    let mut current = Some(node);
    while let Some(slot) = current {
        if selection_contains_in_tree(document, slot)? {
            return Ok(true);
        }
        current = document.parent(slot)?;
    }
    let mut child = document.first_child(node)?;
    let mut saw_text = false;
    while let Some(slot) = child {
        if document.node_type(slot)? == TEXT_NODE {
            let data = document.character_data(slot)?;
            if !data.is_empty() {
                saw_text = true;
                if !selection_contains_in_tree(document, slot)? {
                    return Ok(false);
                }
            }
        }
        child = document.next_sibling(slot)?;
    }
    Ok(saw_text)
}

/// Builds the paint style side table keyed by fragment pre-order slot.
///
/// A fragment's own DOM slot ([`Fragment::node`]) supplies its style. Text on a
/// block's first line box takes that block's `::first-line` color when no
/// element between the text and the block specified a concrete `color`.
pub fn paint_styles(
    tree: &FragmentTree,
    cascade: &StyleMap,
    document: &Document,
) -> (ae_paint::StyleMap, StyleKeying, ae_paint::TextDecorators) {
    let mut decorators = ae_paint::TextDecorators::default();
    let mut styles = ae_paint::StyleMap::new();
    let mut keying = StyleKeying::default();
    let mut index = 0u32;
    let propagated_overflow = crate::dom::layout_tree::viewport_overflow_source(document, cascade);
    let mut ctx = KeyCtx {
        document,
        cascade,
        propagated_overflow,
        styles: &mut styles,
        keying: &mut keying,
        index: &mut index,
        decorators: &mut decorators,
        slots: &OnceCell::new(),
    };
    key_fragment(&tree.root, None, None, &mut ctx);
    (styles, keying, decorators)
}

fn key_single_fragment(
    fragment: &Fragment,
    inherited: Option<NodeSlot>,
    incoming: Option<&FirstLine>,
    ctx: &mut KeyCtx<'_>,
) -> (Option<NodeSlot>, bool) {
    let generated = fragment
        .node
        .zip(fragment.box_pseudo)
        .and_then(|(node, pseudo)| ctx.cascade.pseudo_style(node, pseudo));
    let slot = ae_paint::fragment_slot(*ctx.index);
    // The display-list recorder counts exactly one index per fragment and saturates the
    // same way, so the two walks cannot diverge on an adversarial tree.
    *ctx.index = ctx.index.saturating_add(1);
    ctx.keying.fragments = ctx.keying.fragments.saturating_add(1);

    let governing = if let Some(style) = generated {
        // Pseudo identity survives inline splitting, line wrapping and
        // anonymous wrappers independently of the originating DOM slot.
        ctx.styles.insert(slot, Arc::clone(style));
        if matches!(fragment.kind, FragmentKind::Text) {
            ctx.keying.text_fragments = ctx.keying.text_fragments.saturating_add(1);
        } else {
            ctx.keying.element_fragments = ctx.keying.element_fragments.saturating_add(1);
        }
        fragment.node
    } else if let Some(node) = fragment.node {
        match ctx.cascade.style(node) {
            Some(style) => {
                let paint_style = if ctx.propagated_overflow == Some(node) {
                    let mut cleared = (**style).clone();
                    cleared.properties.remove("overflow-x");
                    cleared.properties.remove("overflow-y");
                    Arc::new(cleared)
                } else {
                    Arc::clone(style)
                };
                ctx.styles.insert(slot, paint_style);
                ctx.keying.element_fragments = ctx.keying.element_fragments.saturating_add(1);
            }
            None => {
                ctx.keying.missing_element_styles =
                    ctx.keying.missing_element_styles.saturating_add(1);
            }
        }
        Some(node)
    } else {
        if matches!(fragment.kind, FragmentKind::Text) {
            match inherited.and_then(|node| ctx.cascade.style(node)) {
                Some(style) => {
                    ctx.styles.insert(slot, Arc::clone(style));
                    ctx.keying.text_fragments = ctx.keying.text_fragments.saturating_add(1);
                }
                None => {
                    ctx.keying.text_without_style = ctx.keying.text_without_style.saturating_add(1);
                }
            }
        }
        inherited
    };
    decorate(fragment, governing, slot, ctx);
    recolor_first_line(fragment, inherited, incoming, slot, ctx);
    (governing, generated.is_some())
}

/// Records the boxes whose text decorations reach a text fragment.
///
/// Spec: CSS Text Decoration 4 §2.1.
fn decorate(fragment: &Fragment, element: Option<NodeSlot>, slot: NodeSlot, ctx: &mut KeyCtx<'_>) {
    if !matches!(fragment.kind, FragmentKind::Text) {
        return;
    }
    let Some((element, style)) = element.zip(ctx.styles.get(&slot)) else {
        return;
    };
    let (document, cascade) = (ctx.document, ctx.cascade);
    ctx.decorators.reach(
        ae_paint::DecoratedRun {
            fragment: slot,
            element,
            pseudo: fragment
                .is_outside_marker()
                .then_some(ae_style::computed::BoxPseudo::Marker)
                .or(fragment.box_pseudo),
            style,
        },
        // A stale node has no ancestors to decorate it.
        |node| document.flat_tree_parent(node, ctx.slots).ok().flatten(),
        |node| cascade.style(node).cloned(),
        |node| declared_language(document, node),
    );
}

/// The language `node` declares itself (WHATWG HTML §3.2.6.1).
fn declared_language(document: &Document, node: NodeSlot) -> Option<String> {
    ["lang", "xml:lang"].into_iter().find_map(|name| {
        let value = document.attribute(node, name).ok().flatten()?;
        Some(value.to_string())
    })
}

/// Keys every fragment in pre-order using an explicit stack so deeply nested
/// fragment trees never overflow the call stack.
fn key_fragment(
    root: &Fragment,
    root_parent: Option<NodeSlot>,
    root_incoming: Option<FirstLine>,
    ctx: &mut KeyCtx<'_>,
) {
    enum Seek {
        Fixed(Option<FirstLine>),
        From(usize),
    }

    let mut seeks: Vec<Option<FirstLine>> = Vec::new();
    let mut stack = vec![(root, root_parent, Seek::Fixed(root_incoming))];
    while let Some((fragment, parent, seek)) = stack.pop() {
        let (incoming, parent_seek) = match seek {
            Seek::Fixed(line) => (line, None),
            Seek::From(id) => (assign_first_line(&mut seeks[id], fragment).0, Some(id)),
        };
        let (governing, has_generated) =
            key_single_fragment(fragment, parent, incoming.as_ref(), ctx);

        if element_box(&fragment.kind) {
            let seeking = if has_generated {
                None
            } else {
                fragment.node.and_then(|node| {
                    ctx.cascade.first_line(node).map(|style| FirstLine {
                        style: Arc::clone(style),
                        originating: node,
                        active: false,
                    })
                })
            };
            let seek_id = seeks.len();
            seeks.push(seeking);
            for child in fragment.children.iter().rev() {
                stack.push((child, governing, Seek::From(seek_id)));
            }
            continue;
        }
        match fragment.kind {
            FragmentKind::Line => {
                let active = incoming.map(|mut line| {
                    line.active = true;
                    line
                });
                for child in fragment.children.iter().rev() {
                    stack.push((child, parent, Seek::Fixed(active.clone())));
                }
            }
            FragmentKind::AnonymousBlock if incoming.as_ref().is_some_and(|line| !line.active) => {
                let seek_id = parent_seek.unwrap_or_else(|| {
                    let id = seeks.len();
                    seeks.push(incoming);
                    id
                });
                for child in fragment.children.iter().rev() {
                    stack.push((child, parent, Seek::From(seek_id)));
                }
            }
            FragmentKind::AnonymousBlock => {
                for child in fragment.children.iter().rev() {
                    stack.push((child, parent, Seek::Fixed(incoming.clone())));
                }
            }
            _ => {
                let pass = incoming.filter(|line| line.active);
                for child in fragment.children.iter().rev() {
                    stack.push((child, governing, Seek::Fixed(pass.clone())));
                }
            }
        }
    }
}

/// The state a child receives from a block that is still seeking its first line.
fn assign_first_line(
    seeking: &mut Option<FirstLine>,
    child: &Fragment,
) -> (Option<FirstLine>, bool) {
    let Some(arm) = seeking.clone() else {
        return (None, false);
    };
    if arm.active {
        return (Some(arm), false);
    }
    match child.kind {
        FragmentKind::Line => {
            let mut active = arm;
            active.active = true;
            *seeking = None;
            (Some(active), true)
        }
        FragmentKind::AnonymousBlock => (Some(arm), false),
        _ => (None, false),
    }
}

fn element_box(kind: &FragmentKind) -> bool {
    matches!(
        kind,
        FragmentKind::Block
            | FragmentKind::Float { .. }
            | FragmentKind::InlineBlock
            | FragmentKind::Flex
            | FragmentKind::Grid
            | FragmentKind::Table
            | FragmentKind::TableRowGroup
            | FragmentKind::TableRow
            | FragmentKind::TableCell
            | FragmentKind::Math
    )
}

fn recolor_first_line(
    fragment: &Fragment,
    inherited: Option<NodeSlot>,
    line: Option<&FirstLine>,
    slot: NodeSlot,
    ctx: &mut KeyCtx<'_>,
) {
    let Some(line) = line.filter(|line| line.active) else {
        return;
    };
    // An effect fragment is an inline box's `filter` or `opacity` on this
    // line, so its `currentcolor` is the first-line color too.
    if !matches!(fragment.kind, FragmentKind::Text | FragmentKind::Effect) {
        return;
    }
    if matches!(fragment.kind, FragmentKind::Text) {
        ctx.decorators
            .set_first_line_color(slot, line.originating, line.style.current_color());
    }
    let Some(color) = first_line_text_color(fragment, inherited, line, ctx) else {
        return;
    };
    let Some(style) = ctx.styles.get(&slot) else {
        return;
    };
    if style.current_color() == color {
        return;
    }
    let mut owned = (**style).clone();
    owned
        .properties
        .insert("color", PropertyValue::Color(color));
    ctx.styles.insert(slot, Arc::new(owned));
}

/// First-line color for this text, or `None` when a concrete specified color wins.
fn first_line_text_color(
    fragment: &Fragment,
    inherited: Option<NodeSlot>,
    line: &FirstLine,
    ctx: &KeyCtx<'_>,
) -> Option<ae_css::color::Rgba> {
    let mut slot = fragment.node.or(inherited);
    while let Some(current) = slot {
        if current == line.originating {
            return Some(line.style.current_color());
        }
        if ctx
            .cascade
            .style(current)
            .is_some_and(|style| style.specifies_concrete_color())
        {
            return None;
        }
        slot = ctx.document.parent(current).ok().flatten();
    }
    None
}

/// Replaces the transform properties of each fragment named in `transforms`
/// with its SMIL-animated outer SVG matrix.
pub fn apply_svg_root_transforms<S: std::hash::BuildHasher>(
    styles: &mut ae_paint::StyleMap,
    transforms: &HashMap<NodeSlot, [f64; 6], S>,
    tree: &FragmentTree,
) {
    if transforms.is_empty() {
        return;
    }
    let mut index = 0u32;
    let mut stack = vec![&tree.root];
    while let Some(fragment) = stack.pop() {
        let slot = fragment_slot(index);
        index = index.saturating_add(1);
        if let Some(node) = fragment.node
            && let Some(matrix) = transforms.get(&node)
            && let Some(style) = styles.get_mut(&slot)
        {
            let style = Arc::make_mut(style);
            style.properties.remove("transform");
            let [m0, m1, m2, m3, m4, m5] = *matrix;
            style.properties.insert(
                "transform",
                PropertyValue::Tokens(parse_component_values_str(&format!(
                    "matrix({m0}, {m1}, {m2}, {m3}, {m4}, {m5})"
                ))),
            );
        }
        stack.extend(fragment.children.iter().rev());
    }
}
