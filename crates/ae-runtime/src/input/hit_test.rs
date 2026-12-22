//! Pure-Rust fragment hit testing and sequential focus navigation.
//!
//! Zero JavaScript `eval`: queries the live [`Fragment`] tree, [`Document`],
//! and [`StyleMap`] directly.

use ae_base::NodeSlot;
use ae_dom::Document;
use ae_layout::{Fragment, FragmentKind};
use ae_render_tree::StyleMap;
use ae_style::PropertyValue;

/// One sequential focus stop computed from the live document and fragment tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusCandidate {
    /// Live element slot.
    pub slot: NodeSlot,
    /// Human-readable `tag#id` label matching existing IPC focus stops.
    pub label: String,
    /// Parsed `tabindex` (`0` default; positive values sort before `0`).
    pub tab_index: i32,
}

fn pointer_events_none(styles: &StyleMap, slot: NodeSlot) -> bool {
    styles
        .style(slot)
        .and_then(|s| s.get("pointer-events"))
        .is_some_and(
            |v| matches!(v, PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none")),
        )
}

fn visibility_hidden(styles: &StyleMap, slot: NodeSlot) -> bool {
    styles
        .style(slot)
        .and_then(|s| s.get("visibility"))
        .is_some_and(|v| {
            matches!(
                v,
                PropertyValue::Keyword(kw)
                    if kw.eq_ignore_ascii_case("hidden") || kw.eq_ignore_ascii_case("collapse")
            )
        })
}

fn is_element_slot(document: &Document, slot: NodeSlot) -> bool {
    document.node_type(slot).ok() == Some(1)
}

fn element_owner(document: &Document, slot: NodeSlot) -> Option<NodeSlot> {
    if is_element_slot(document, slot) {
        return Some(slot);
    }
    let mut current = document.parent(slot).ok().flatten();
    while let Some(node) = current {
        if is_element_slot(document, node) {
            return Some(node);
        }
        current = document.parent(node).ok().flatten();
    }
    None
}

fn rect_contains(fragment: &Fragment, x: f64, y: f64) -> bool {
    let r = fragment.rect;
    r.width > 0.0
        && r.height > 0.0
        && x >= r.x
        && x < r.x + r.width
        && y >= r.y
        && y < r.y + r.height
}

/// Hit-tests a viewport point `(client_x, client_y)` against `root`, honoring
/// scroll offset, `pointer-events: none`, `visibility: hidden`/`collapse`, and
/// reverse paint order.
///
/// Spec: CSS UI 4 §2.2 (`pointer-events`), CSS 2.2 Appendix E paint order.
#[must_use]
pub fn hit_test_fragment(
    root: &Fragment,
    document: &Document,
    styles: &StyleMap,
    client_x: f64,
    client_y: f64,
) -> Option<NodeSlot> {
    let (sx, sy) = document.scroll_offset();
    let x = client_x + f64::from(sx);
    let y = client_y + f64::from(sy);
    hit_test_point(root, document, styles, x, y)
        .or_else(|| hit_test_point(root, document, styles, client_x, client_y))
}

fn hit_test_point(
    root: &Fragment,
    document: &Document,
    styles: &StyleMap,
    x: f64,
    y: f64,
) -> Option<NodeSlot> {
    let mut stack: Vec<(&Fragment, bool)> = vec![(root, false)];
    while let Some((frag, inherited_none)) = stack.pop() {
        let mut none_here = inherited_none;
        let mut hidden_here = false;
        let elem = frag.node.and_then(|s| element_owner(document, s));
        if let Some(slot) = elem {
            if pointer_events_none(styles, slot) {
                none_here = true;
            }
            if visibility_hidden(styles, slot) {
                hidden_here = true;
            }
        }
        // Children are checked in reverse order so later-painted siblings win.
        let mut matched_child = false;
        for child in frag.children.iter().rev() {
            if rect_contains(child, x, y) || !child.children.is_empty() {
                matched_child = true;
                stack.push((child, none_here));
            }
        }
        let _ = matched_child;
        if frag.children.is_empty()
            && !none_here
            && !hidden_here
            && rect_contains(frag, x, y)
            && frag.kind != FragmentKind::Line
            && let Some(slot) = elem
        {
            return Some(slot);
        }
        // Non-leaf element box whose own padding/background covers the point.
        if !none_here
            && !hidden_here
            && rect_contains(frag, x, y)
            && let Some(slot) = elem
            && is_leaf_interactive_fallback(document, slot)
        {
            // Keep descending children pushed later in LIFO order first.
            if frag.children.is_empty() {
                return Some(slot);
            }
        }
    }
    // Second pass: if no leaf matched, pick the deepest painted element box
    // covering `(x, y)` (e.g. an empty `<div>` or `<button>` padding box).
    hit_test_box_fallback(root, document, styles, x, y)
}

fn is_leaf_interactive_fallback(document: &Document, slot: NodeSlot) -> bool {
    document
        .element_local_name(slot)
        .ok()
        .is_some_and(|tag| matches!(tag, "a" | "button" | "input" | "select" | "textarea"))
}

fn hit_test_box_fallback(
    root: &Fragment,
    document: &Document,
    styles: &StyleMap,
    x: f64,
    y: f64,
) -> Option<NodeSlot> {
    let mut best: Option<(usize, NodeSlot)> = None;
    let mut stack: Vec<(&Fragment, usize, bool)> = vec![(root, 0, false)];
    while let Some((frag, depth, inherited_none)) = stack.pop() {
        let mut none_here = inherited_none;
        let mut hidden_here = false;
        let elem = frag.node.and_then(|s| element_owner(document, s));
        if let Some(slot) = elem {
            if pointer_events_none(styles, slot) {
                none_here = true;
            }
            if visibility_hidden(styles, slot) {
                hidden_here = true;
            }
            if !none_here
                && !hidden_here
                && rect_contains(frag, x, y)
                && frag.kind != FragmentKind::Line
                && best.is_none_or(|(d, _)| depth >= d)
            {
                best = Some((depth, slot));
            }
        }
        // Push in forward order so last-painted child is popped first and wins ties.
        for child in &frag.children {
            stack.push((child, depth + 1, none_here));
        }
    }
    best.map(|(_, slot)| slot)
}

/// Walks upward from `slot` to find the nearest `<a href>` or `<area href>`
/// element and its raw `href` attribute value.
#[must_use]
pub fn closest_link_slot(document: &Document, slot: NodeSlot) -> Option<(NodeSlot, String)> {
    let mut current = element_owner(document, slot);
    while let Some(node) = current {
        if let Ok(tag) = document.element_local_name(node)
            && matches!(tag, "a" | "area")
            && let Ok(Some(href)) = document.attribute(node, "href")
        {
            return Some((node, href.to_owned()));
        }
        current = document.parent(node).ok().flatten();
    }
    None
}

fn has_rendered_box(root: &Fragment, target: NodeSlot) -> bool {
    let mut stack = vec![root];
    while let Some(frag) = stack.pop() {
        if frag.node == Some(target) && frag.rect.width > 0.0 && frag.rect.height > 0.0 {
            return true;
        }
        for child in &frag.children {
            stack.push(child);
        }
    }
    false
}

fn is_hidden_or_disabled(document: &Document, slot: NodeSlot) -> bool {
    if document.attribute(slot, "disabled").ok().flatten().is_some() {
        return true;
    }
    let mut cur = Some(slot);
    while let Some(node) = cur {
        if document.attribute(node, "hidden").ok().flatten().is_some() {
            return true;
        }
        cur = document.parent(node).ok().flatten();
    }
    false
}

/// Collects sequential focus stops in HTML §6.6.3 order (positive `tabindex`
/// ascending by value then tree order, followed by `tabindex == 0` controls),
/// skipping `disabled`, `hidden` subtrees, negative `tabindex`, and zero-size
/// boxes.
#[must_use]
pub fn collect_focusables(root: &Fragment, document: &Document, limit: usize) -> Vec<FocusCandidate> {
    let mut positive = Vec::new();
    let mut zero = Vec::new();
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if is_element_slot(document, slot)
            && let Ok(tag) = document.element_local_name(slot)
        {
            let ti_attr = document
                .attribute(slot, "tabindex")
                .ok()
                .flatten()
                .and_then(|raw| raw.trim().parse::<i32>().ok());
            let naturally_focusable = matches!(
                tag,
                "button" | "input" | "select" | "textarea"
            ) || (tag == "a"
                && document.attribute(slot, "href").ok().flatten().is_some());
            if (naturally_focusable || ti_attr.is_some())
                && !is_hidden_or_disabled(document, slot)
                && has_rendered_box(root, slot)
            {
                let tab_index = ti_attr.unwrap_or(0);
                if tab_index >= 0 {
                    let id = document
                        .attribute(slot, "id")
                        .ok()
                        .flatten()
                        .unwrap_or("");
                    let entry = FocusCandidate {
                        slot,
                        label: format!("{tag}#{id}"),
                        tab_index,
                    };
                    if tab_index > 0 {
                        positive.push(entry);
                    } else {
                        zero.push(entry);
                    }
                }
            }
        }
        let mut children = Vec::new();
        let mut child = document.first_child(slot).ok().flatten();
        while let Some(c) = child {
            children.push(c);
            child = document.next_sibling(c).ok().flatten();
        }
        for c in children.into_iter().rev() {
            stack.push(c);
        }
    }
    positive.sort_by_key(|c| c.tab_index);
    positive.extend(zero);
    positive.truncate(limit);
    positive
}
