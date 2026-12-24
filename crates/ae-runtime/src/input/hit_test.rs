//! Link lookup and sequential focus navigation for trusted input.
//!
//! Zero JavaScript `eval`: queries the live [`Fragment`] tree and
//! [`Document`] directly. The point under the pointer comes from the paint
//! order hit test (`ae_page::paint::element_painted_at`).

use std::collections::HashSet;

use ae_base::NodeSlot;
use ae_dom::Document;

use super::event_path_elements;
use crate::dom::StyleElement;
use ae_layout::Fragment;

/// One sequential focus stop computed from the live document and fragment tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusCandidate {
    /// Live element slot.
    pub slot: NodeSlot,
    /// Human-readable `tag#id` label matching existing IPC focus stops.
    pub label: String,
    /// Parsed `tabindex` (`0` default; positive values sort before `0`).
    pub tab_index: i64,
}

fn is_element_slot(document: &Document, slot: NodeSlot) -> bool {
    document.node_type(slot).ok() == Some(1)
}

/// Walks upward from `slot` to find the nearest `<a href>` or `<area href>`
/// element and its raw `href` attribute value.
#[must_use]
pub fn closest_link_slot(document: &Document, slot: NodeSlot) -> Option<(NodeSlot, String)> {
    event_path_elements(document, slot)
        .into_iter()
        .find_map(|node| {
            let tag = document.element_local_name(node).ok()?;
            let href = document.attribute(node, "href").ok().flatten()?;
            matches!(tag, "a" | "area").then(|| (node, href.to_owned()))
        })
}

/// Elements with a non-degenerate box or a rendered descendant, in one pass
/// over the fragment tree.
fn rendered_box_slots(root: &Fragment, document: &Document) -> HashSet<NodeSlot> {
    let mut rendered = HashSet::new();
    let mut stack = vec![root];
    while let Some(frag) = stack.pop() {
        if frag.rect.width > 0.0
            && frag.rect.height > 0.0
            && let Some(mut node) = frag.node
        {
            for _ in 0..256 {
                if !rendered.insert(node) {
                    break;
                }
                node = match document.parent(node).ok().flatten() {
                    Some(parent) => parent,
                    None => match document.shadow_host(node).ok().flatten() {
                        Some(host) => host,
                        None => break,
                    },
                };
            }
        }
        for child in &frag.children {
            stack.push(child);
        }
    }
    rendered
}

fn is_hidden_or_disabled(document: &Document, slot: NodeSlot) -> bool {
    if StyleElement::new(document, slot).is_actually_disabled() {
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

/// Base-10 `parseInt` of an element's `tabindex` attribute, as the browser
/// reflection reads it. `None` stands for `NaN`, which sorts as zero.
fn parse_tab_index(raw: Option<&str>) -> Option<i64> {
    let text = raw?.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    let (negative, digits) = match text.as_bytes().first() {
        Some(b'-') => (true, text.get(1..).unwrap_or("")),
        Some(b'+') => (false, text.get(1..).unwrap_or("")),
        _ => (false, text),
    };
    let mut value: i64 = 0;
    let mut saw = false;
    for byte in digits.bytes() {
        if !byte.is_ascii_digit() {
            break;
        }
        saw = true;
        value = value
            .saturating_mul(10)
            .saturating_add(i64::from(byte - b'0'));
    }
    if !saw {
        return None;
    }
    Some(if negative { -value } else { value })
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
    let rendered = rendered_box_slots(root, document);
    let mut positive = Vec::new();
    let mut zero = Vec::new();
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if is_element_slot(document, slot)
            && let Ok(tag) = document.element_local_name(slot)
        {
            let tag = tag.to_ascii_lowercase();
            let ti_attr = parse_tab_index(document.attribute(slot, "tabindex").ok().flatten());
            let naturally_focusable =
                matches!(tag.as_str(), "button" | "input" | "select" | "textarea")
                    || (tag == "a" && document.attribute(slot, "href").ok().flatten().is_some());
            if (naturally_focusable || ti_attr.is_some())
                && !is_hidden_or_disabled(document, slot)
                && rendered.contains(&slot)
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

/// Where input goes when nothing is under the pointer or focused: the body, or
/// the document element without one.
///
/// Spec: UI Events §5.2.
#[must_use]
pub fn document_fallback_target(document: &Document) -> Option<NodeSlot> {
    let mut doc_elem = None;
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot).ok() == Some(1) {
            if doc_elem.is_none() {
                doc_elem = Some(slot);
            }
            if document.element_local_name(slot).ok() == Some("body") {
                return Some(slot);
            }
        }
        let mut children = Vec::new();
        let mut child = document.first_child(slot).ok().flatten();
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node).ok().flatten();
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    doc_elem
}
