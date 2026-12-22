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
    let mut stack: Vec<&ElementNode<'_>> = vec![parent];
    while let Some(current) = stack.pop() {
        for child in &current.children {
            let Node::Element(element) = child else {
                continue;
            };
            match keyword(element.style, "display") {
                Some("none") => continue,
                Some("list-item" | "flow-root list-item") => count = count.saturating_add(1),
                _ => {}
            }
            if !is_list(element) {
                stack.push(element);
            }
        }
    }
    count
}

fn collect<'a>(root: &'a ElementNode<'a>, root_counter: &mut Counter, items: &mut Items<'a>) {
    enum Task<'a> {
        Enter {
            element: &'a ElementNode<'a>,
            scope_idx: usize,
        },
        PopScope,
    }

    let mut scopes = vec![Counter {
        next: root_counter.next,
        step: root_counter.step,
    }];
    let mut stack = vec![Task::Enter {
        element: root,
        scope_idx: 0,
    }];
    while let Some(task) = stack.pop() {
        match task {
            Task::PopScope => {
                let _ = scopes.pop();
            }
            Task::Enter { element, scope_idx } => {
                let style = element.style;
                match keyword(style, "display") {
                    Some("none") => continue,
                    Some("list-item" | "flow-root list-item") => {
                        let counter = &mut scopes[scope_idx];
                        let ordinal = if element.name == "li" {
                            style.list_ordinal.unwrap_or(counter.next)
                        } else {
                            counter.next
                        };
                        counter.next = ordinal.saturating_add(counter.step);
                        if let Some(slot) = element.node
                            && style.box_pseudo.is_none()
                            && keyword(style, "list-style-position") != Some("inside")
                            && keyword(style, "writing-mode")
                                .is_none_or(|mode| mode == "horizontal-tb")
                            && style.solid_list_image().is_none()
                        {
                            items.insert(slot, (style, ordinal));
                        }
                    }
                    _ => {}
                }
                let child_scope = if is_list(element) {
                    let reversed = element.name == "ol" && style.reversed_list;
                    let next = style
                        .list_ordinal
                        .unwrap_or_else(|| if reversed { count_items(element) } else { 1 });
                    scopes.push(Counter {
                        next,
                        step: if reversed { -1 } else { 1 },
                    });
                    stack.push(Task::PopScope);
                    scopes.len() - 1
                } else {
                    scope_idx
                };
                for child in element.children.iter().rev() {
                    if let Node::Element(child) = child {
                        stack.push(Task::Enter {
                            element: child,
                            scope_idx: child_scope,
                        });
                    }
                }
            }
        }
    }
    root_counter.next = scopes[0].next;
    root_counter.step = scopes[0].step;
}

/// Align to the first in-flow line, even when it begins inside a block
/// descendant or when its first glyph has a vertical offset.
fn first_baseline(root: &Fragment) -> Option<f64> {
    let mut stack = vec![root];
    while let Some(box_) = stack.pop() {
        match box_.kind {
            FragmentKind::Line => return Some(box_.rect.y + box_.line_ascent),
            FragmentKind::Float { .. } | FragmentKind::Text => {}
            _ => {
                for child in box_.children.iter().rev() {
                    stack.push(child);
                }
            }
        }
    }
    None
}

fn attach(root: &mut Fragment, items: &mut Items<'_>, fonts: &FontSet) -> Result<(), LayoutError> {
    let mut stack = vec![root];
    while let Some(fragment) = stack.pop() {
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
        if items.is_empty() {
            break;
        }
        for child in fragment.children.iter_mut().rev() {
            stack.push(child);
        }
    }
    Ok(())
}
