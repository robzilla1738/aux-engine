//! Spec: CSS Lists 3 §§3.2–3.5, 4.4 and WHATWG HTML §§4.4.5, 4.4.8.
//! Count boxes in source order before considering flex/grid reordering.
//! An outside marker does not participate in the principal box's line fitting.

use std::collections::HashMap;

use ae_base::NodeSlot;
use ae_style::{ComputedStyle, PropertyValue};
use ae_text::FontSet;

use crate::inline::marker_run;
use crate::used::{Inherited, resolve};
use crate::{BreakToken, ElementNode, Fragment, FragmentKind, LayoutError, Node};

type Items<'a> = HashMap<NodeSlot, (&'a ComputedStyle, i32)>;

pub(crate) fn place(
    root: &ElementNode<'_>,
    fragment: &mut Fragment,
    fonts: &FontSet,
    resume: Option<&BreakToken>,
) -> Result<(), LayoutError> {
    let mut items = Items::new();
    collect(root, &mut Counter { next: 1, step: 1 }, &mut items);
    if items.is_empty() {
        return Ok(());
    }
    // An item continuing from an earlier fragment already had its marker.
    let mut element = root;
    let mut token = resume;
    while let Some(current) = token {
        if let Some(slot) = element.node {
            items.remove(&slot);
        }
        let BreakToken::Block {
            child_index,
            inner: Some(inner),
        } = current
        else {
            break;
        };
        let Some(Node::Element(child)) = element.children.get(*child_index) else {
            break;
        };
        element = child;
        token = Some(inner);
    }
    attach(fragment, &mut items, fonts)
}

struct Counter {
    next: i32,
    step: i32,
}

fn is_list(element: &ElementNode<'_>) -> bool {
    matches!(element.name, "ol" | "ul" | "menu")
}

fn keyword<'a>(style: &'a ComputedStyle, property: &str) -> Option<&'a str> {
    match style.get(property) {
        Some(PropertyValue::Keyword(word)) => Some(word),
        _ => None,
    }
}

/// A reversed list without an explicit start begins at the number of
/// contributing list items. A nested list establishes a separate scope.
fn count_items(parent: &ElementNode<'_>) -> i32 {
    let mut count = 0_i32;
    for child in &parent.children {
        let Node::Element(element) = child else {
            continue;
        };
        match keyword(element.style, "display") {
            Some("none") => continue,
            Some("list-item" | "flow-root list-item") => count = count.saturating_add(1),
            _ => {}
        }
        if !is_list(element) {
            count = count.saturating_add(count_items(element));
        }
    }
    count
}

fn collect<'a>(element: &ElementNode<'a>, counter: &mut Counter, items: &mut Items<'a>) {
    let style = element.style;
    match keyword(style, "display") {
        Some("none") => return,
        Some("list-item" | "flow-root list-item") => {
            let ordinal = if element.name == "li" {
                style.list_ordinal.unwrap_or(counter.next)
            } else {
                counter.next
            };
            counter.next = ordinal.saturating_add(counter.step);
            if let Some(slot) = element.node
                && style.box_pseudo.is_none()
                && keyword(style, "list-style-position") != Some("inside")
                && keyword(style, "writing-mode").is_none_or(|mode| mode == "horizontal-tb")
                && style.solid_list_image().is_none()
            {
                items.insert(slot, (style, ordinal));
            }
        }
        _ => {}
    }
    let mut local;
    let scope = if is_list(element) {
        let reversed = element.name == "ol" && style.reversed_list;
        local = Counter {
            next: style
                .list_ordinal
                .unwrap_or_else(|| if reversed { count_items(element) } else { 1 }),
            step: if reversed { -1 } else { 1 },
        };
        &mut local
    } else {
        counter
    };
    for child in &element.children {
        if let Node::Element(child) = child {
            collect(child, scope, items);
        }
    }
}

/// Align to the first in-flow line, even when it begins inside a block
/// descendant or when its first glyph has a vertical offset.
fn first_baseline(box_: &Fragment) -> Option<f64> {
    match box_.kind {
        FragmentKind::Line => Some(box_.rect.y + box_.line_ascent),
        FragmentKind::Float { .. } | FragmentKind::Text => None,
        _ => box_.children.iter().find_map(first_baseline),
    }
}

fn attach(
    fragment: &mut Fragment,
    items: &mut Items<'_>,
    fonts: &FontSet,
) -> Result<(), LayoutError> {
    if fragment.box_pseudo.is_none()
        && matches!(
            fragment.kind,
            FragmentKind::Block | FragmentKind::Float { .. }
        )
        && let Some((style, ordinal)) = fragment.node.and_then(|slot| items.remove(&slot))
        && let Some(text) = style.marker_text(ordinal)
    {
        let used = resolve(style, &Inherited::detached())?;
        let marker = marker_run(&text, &used, fonts, fragment, first_baseline(fragment))?;
        fragment.children.insert(0, marker);
    }
    for child in &mut fragment.children {
        if items.is_empty() {
            break;
        }
        attach(child, items, fonts)?;
    }
    Ok(())
}
