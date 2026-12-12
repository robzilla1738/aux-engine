//! Tree-order walk over a parsed [`ae_dom::Document`].
//!
//! Spec: WHATWG DOM §4.4 (`Node.nodeType`, tree order). The walk reads only the public
//! sibling/child/parent links, so it observes exactly the tree the document exposes.

use ae_base::NodeSlot;
use ae_dom::{Document, DomError};

/// `Node.ELEMENT_NODE` (WHATWG DOM §4.4).
const NODE_TYPE_ELEMENT: u16 = 1;

/// Whether `node` is an element node (WHATWG DOM §4.4 `Node.nodeType`).
pub(crate) fn is_element(document: &Document, node: NodeSlot) -> bool {
    document
        .node_type(node)
        .is_ok_and(|node_type| node_type == NODE_TYPE_ELEMENT)
}

/// Visits every element reachable from the document node in tree order.
///
/// Element nodes only: text, comments, doctypes, and processing instructions are traversed
/// for their position but never passed to `visit`. The walk is iterative, so hostile tree
/// depth cannot overflow the stack.
///
/// Returns the number of tree-link reads that failed. A live, immutably borrowed document
/// cannot produce one; the count exists so a corrupt slot table truncates the walk loudly
/// instead of silently dropping the remaining elements.
pub(crate) fn visit_elements(
    document: &Document,
    mut visit: impl FnMut(NodeSlot) -> Result<(), DomError>,
) -> usize {
    let mut errors = 0usize;
    let root = document.root();
    let Ok(mut current) = document.first_child(root) else {
        return 1;
    };
    while let Some(node) = current {
        if is_element(document, node) && visit(node).is_err() {
            errors = errors.saturating_add(1);
        }
        match document.first_child(node) {
            Ok(Some(child)) => {
                current = Some(child);
                continue;
            }
            Ok(None) => {}
            Err(_) => errors = errors.saturating_add(1),
        }
        // No child to descend into: advance to the next sibling of the nearest ancestor that
        // has one. The document node's own siblings do not belong to this document tree, so
        // the ascent stops once it reaches a child of the root.
        current = None;
        let mut cursor = Some(node);
        while let Some(ancestor) = cursor {
            match document.next_sibling(ancestor) {
                Ok(Some(sibling)) => {
                    current = Some(sibling);
                    break;
                }
                Ok(None) => {}
                Err(_) => errors = errors.saturating_add(1),
            }
            match document.parent(ancestor) {
                Ok(parent) if parent != Some(root) => cursor = parent,
                Ok(_) => cursor = None,
                Err(_) => {
                    errors = errors.saturating_add(1);
                    cursor = None;
                }
            }
        }
    }
    errors
}
