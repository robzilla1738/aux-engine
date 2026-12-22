//! Pure-Rust fragment hit testing and sequential focus navigation.
//!
//! Zero JavaScript `eval`: queries the live [`Fragment`] tree, [`Document`],
//! and [`StyleMap`] directly.

use ae_base::NodeSlot;
use ae_dom::Document;
use ae_layout::Fragment;
use ae_render_tree::StyleMap;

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

/// Hit-tests a viewport point `(client_x, client_y)` against `root`.
///
/// Spec: CSSOM View §5. This is the engine's own `elementFromPoint` hit test
/// (transforms, scroll, `pointer-events`, paint order), without the final
/// shadow-root retargeting step: trusted input targets the innermost element
/// and event dispatch performs the retargeting (WHATWG DOM §2.9).
#[must_use]
pub fn hit_test_fragment(
    root: &Fragment,
    document: &Document,
    styles: &StyleMap,
    client_x: f64,
    client_y: f64,
) -> Option<NodeSlot> {
    let viewport = (root.rect.width, root.rect.height);
    let hit = crate::dom::hit_test::unretargeted_element_from_point_in(
        styles, root, viewport, document, client_x, client_y,
    )?;
    element_owner(document, hit)
}

/// The first `<a href>`/`<area href>` element, in tree order, whose
/// transform-aware border boxes contain the viewport point `(x, y)`.
///
/// Spec: CSSOM View §6 box containment. The `elementFromPoint`-style hit test
/// resolves most pointer targets; this fallback keeps links inside
/// CSS-transformed subtrees clickable the same way the shell's previous
/// `getBoundingClientRect` lookup did, without evaluating script.
#[must_use]
pub fn link_box_at_point(
    root: &Fragment,
    document: &Document,
    styles: &StyleMap,
    x: f64,
    y: f64,
) -> Option<NodeSlot> {
    let viewport = (root.rect.width, root.rect.height);
    let mut found = None;
    let _ = document.visit_shadow_including_elements(|slot, _| {
        if found.is_some() {
            return Ok(());
        }
        let tag = document.element_local_name(slot)?;
        if !matches!(tag, "a" | "area") || document.attribute(slot, "href")?.is_none() {
            return Ok(());
        }
        let Ok(boxes) =
            crate::dom::hit_test::boxes_in(styles, root, viewport, document, slot, None)
        else {
            return Ok(());
        };
        if boxes.iter().any(|rect| {
            rect.width > 0.0
                && rect.height > 0.0
                && x >= rect.x
                && x < rect.x + rect.width
                && y >= rect.y
                && y < rect.y + rect.height
        }) {
            found = Some(slot);
        }
        Ok(())
    });
    found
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
    if document
        .attribute(slot, "disabled")
        .ok()
        .flatten()
        .is_some()
    {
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
pub fn collect_focusables(
    root: &Fragment,
    document: &Document,
    limit: usize,
) -> Vec<FocusCandidate> {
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
            let naturally_focusable = matches!(tag, "button" | "input" | "select" | "textarea")
                || (tag == "a" && document.attribute(slot, "href").ok().flatten().is_some());
            if (naturally_focusable || ti_attr.is_some())
                && !is_hidden_or_disabled(document, slot)
                && has_rendered_box(root, slot)
            {
                let tab_index = ti_attr.unwrap_or(0);
                if tab_index >= 0 {
                    let id = document.attribute(slot, "id").ok().flatten().unwrap_or("");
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
