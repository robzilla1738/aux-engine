//! `Node.normalize()` inside the interpreter.
//!
//! Spec: WHATWG DOM §4.4 (`Node.normalize`). The algorithm walks every Text
//! descendant in tree order: an empty Text node is removed, and a Text node
//! followed by contiguous Text siblings has its data replaced with the
//! concatenation before those siblings are removed. The host owns the tree and
//! the character data; this module only sequences those calls so the mutation
//! records appear in the spec's order.

use super::{Fail, Interp, Val};

/// `Node.TEXT_NODE` (WHATWG DOM §4.4, `Node` constants).
const TEXT_NODE_TYPE: u16 = 3;

impl<'gc> Interp<'gc> {
    /// `Node.normalize()`, WHATWG DOM §4.4.
    pub(crate) fn dom_node_normalize(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        self.dom_normalize_children(handle)?;
        Ok(Val::undef())
    }

    /// Normalizes `parent`'s descendants, one sibling group at a time.
    fn dom_normalize_children(&mut self, parent: u64) -> Result<(), Fail<'gc>> {
        let children = self.dom_host_call(|host| host.child_nodes(parent))?;
        let mut index = 0;
        while index < children.len() {
            let child = children[index];
            let node_type = self.dom_host_call(|host| host.node_type(child))?;
            if node_type != TEXT_NODE_TYPE {
                self.dom_normalize_children(child)?;
                index += 1;
                continue;
            }
            let data = self.dom_host_call(|host| host.text_content(child))?;
            if data.is_empty() {
                self.dom_host_call(|host| host.remove_child(parent, child))?;
                index += 1;
                continue;
            }
            // Collect the contiguous Text run first: the first node's data is
            // replaced with the concatenation and only then are the following
            // nodes removed (WHATWG DOM §4.4 steps 2-3), which is the order the
            // mutation records use.
            let mut merged = data;
            let mut following = Vec::new();
            let mut cursor = index + 1;
            while cursor < children.len() {
                let sibling = children[cursor];
                let sibling_type = self.dom_host_call(|host| host.node_type(sibling))?;
                if sibling_type != TEXT_NODE_TYPE {
                    break;
                }
                let sibling_data = self.dom_host_call(|host| host.text_content(sibling))?;
                merged.push_str(&sibling_data);
                following.push(sibling);
                cursor += 1;
            }
            if following.is_empty() {
                index = cursor;
                continue;
            }
            self.dom_host_call(|host| host.set_text_content(child, &merged))?;
            for sibling in following {
                self.dom_host_call(|host| host.remove_child(parent, sibling))?;
            }
            index = cursor;
        }
        Ok(())
    }
}
