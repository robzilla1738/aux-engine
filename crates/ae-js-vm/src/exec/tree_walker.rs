//! `TreeWalker` and `NodeFilter` objects inside the interpreter.
//!
//! Spec: WHATWG DOM §6.3 (`NodeFilter`), §6.2 (`TreeWalker`), and §4.5
//! (`Document.createTreeWalker`). The embedder-owned [`crate::DomHost`] owns the
//! tree, so a walker reads only `node_type`, `parent`, `first_child`,
//! `last_child`, `next_sibling`, and `previous_sibling`; the walker's own state
//! (`root`, `current`, `whatToShow`, `filter`, and the `is active` reentrancy
//! guard) lives on the JavaScript heap so it survives the per-evaluation
//! interpreter epoch.
//!
//! The four traversal algorithms are transcribed from the standard: they walk
//! by node handles and filter every candidate through
//! [`Interp::walker_filter`], which applies the `whatToShow` bitmask first,
//! then the callback. A `FILTER_REJECT` result prunes a subtree, a
//! `FILTER_SKIP` result visits a node's children without accepting the node,
//! and every other result behaves like a rejection without pruning because the
//! algorithms test only for `FILTER_ACCEPT` and `FILTER_SKIP`.
//!
//! `NodeFilter` is a callback interface: the VM accepts a function or an object
//! with a callable `acceptNode`, and only the constant members are reachable
//! through the interface object. Calling `acceptNode` while the same walker is
//! already filtering is the spec's `InvalidStateError`.

use ae_gc::Gc;

use super::exec_run::{fail_gc, write_slot};
use super::{CallMode, Fail, Interp, Val, host};
use crate::cell::{JsCell, KIND_DOM_NODE, KIND_DOM_TREE_WALKER};
use crate::native::DOM_TREE_WALKER_PROTO_ROOT;
use crate::value;

/// `NodeFilter.FILTER_ACCEPT`: the node is part of the traversal's result.
const FILTER_ACCEPT: u16 = 1;
/// `NodeFilter.FILTER_REJECT`: the node and its subtree are not visited.
const FILTER_REJECT: u16 = 2;
/// `NodeFilter.FILTER_SKIP`: the node is skipped but its children are visited.
const FILTER_SKIP: u16 = 3;
/// `NodeFilter.SHOW_ALL`, the `whatToShow` default.
const SHOW_ALL: u32 = 0xFFFF_FFFF;
/// `Document` node type, WHATWG DOM §4.4.
const NODE_TYPE_DOCUMENT: u16 = 9;

/// The `whatToShow` bit for a node type (WHATWG DOM §6.1).
///
/// Spec: "Let n be node's nodeType attribute value − 1. If the nth bit … of
/// traverser's whatToShow is not set, then return FILTER_SKIP." The DOM defines
/// node types 1–12, so the shift stays inside a `u32`; a host that reported a
/// larger type would take bit 31, which no defined `SHOW_*` constant names.
fn what_to_show_bit(node_type: u16) -> u32 {
    1u32 << u32::from(node_type).saturating_sub(1).min(31)
}

impl<'gc> Interp<'gc> {
    /// The receiver as a `TreeWalker` cell, with the Web IDL brand check.
    fn walker_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_TREE_WALKER {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    /// The handle a DOM wrapper carries, without a brand check.
    ///
    /// The wrapper stores its handle as decimal text (see `exec::dom`), which is
    /// exact for the whole `u64` range, unlike a `number` field.
    fn dom_wrapper_handle(&mut self, wrapper: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = wrapper.cell else {
            return Err(host("DOM wrapper is not an object"));
        };
        let text = self.scope.get(cell).map_err(fail_gc)?.text.clone();
        text.parse::<u64>()
            .map_err(|_| host("DOM wrapper holds a corrupt handle"))
    }

    /// A `Node` argument, with the Web IDL typed-argument message.
    fn walker_node_argument(&mut self, value: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Err(self.type_error("parameter is not of type 'Node'"));
        };
        if self.kind(cell)? != KIND_DOM_NODE {
            return Err(self.type_error("parameter is not of type 'Node'"));
        }
        self.dom_wrapper_handle(value)
    }

    /// Web IDL `unsigned long` conversion (WHATWG Web IDL §3.2.7).
    fn walker_unsigned_long(&mut self, value: Val<'gc>) -> Result<u32, Fail<'gc>> {
        let number = self.to_number(value)?;
        Ok(value::to_uint32(number))
    }

    fn walker_root(&mut self, cell: Gc<'gc, JsCell>) -> Result<u64, Fail<'gc>> {
        let text = self.scope.get(cell).map_err(fail_gc)?.text.clone();
        text.parse::<u64>()
            .map_err(|_| host("TreeWalker holds a corrupt root handle"))
    }

    /// The walker's current node wrapper.
    fn walker_current(&mut self, cell: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        match self
            .scope
            .read_field(cell, |object| &object.target)
            .map_err(fail_gc)?
        {
            Some(current) => Ok(Val::from_cell(current)),
            None => Err(host("TreeWalker lost its current node")),
        }
    }

    /// The handle of the walker's current node.
    fn walker_current_handle(&mut self, cell: Gc<'gc, JsCell>) -> Result<u64, Fail<'gc>> {
        let current = self.walker_current(cell)?;
        self.dom_wrapper_handle(current)
    }

    /// The walker's filter: `null` or the callback value given at creation.
    fn walker_filter_value(&mut self, cell: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        let imm = self.scope.get(cell).map_err(fail_gc)?.promise_result.imm;
        match self
            .scope
            .read_field(cell, |object| &object.promise_result.edge)
            .map_err(fail_gc)?
        {
            Some(filter) => Ok(Val::from_cell(filter)),
            None => Ok(Val::bits(imm)),
        }
    }

    /// Sets the walker's current node and returns its wrapper.
    fn walker_set_current(
        &mut self,
        cell: Gc<'gc, JsCell>,
        node: u64,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let wrapper = self.dom_wrap(node)?;
        let Some(wrapper_cell) = wrapper.cell else {
            return Err(host("DOM wrapper is not an object"));
        };
        self.scope
            .mutate_cell(cell, |object, token| {
                object.target = token.field(wrapper_cell);
            })
            .map_err(fail_gc)?;
        Ok(wrapper)
    }

    /// The spec `is active` reentrancy flag (WHATWG DOM §6.1).
    fn walker_active(&mut self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.iter_done)
    }

    fn walker_set_active(&mut self, cell: Gc<'gc, JsCell>, on: bool) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(cell, |object, _| object.iter_done = on)
            .map_err(fail_gc)
    }

    /// "Filter node within traverser" (WHATWG DOM §6.1).
    ///
    /// The `whatToShow` mask answers `FILTER_SKIP` without invoking the filter;
    /// a null filter answers `FILTER_ACCEPT`; otherwise the callback runs with
    /// the `is active` guard set and its return value converts to an
    /// `unsigned short`. A throwing filter clears the guard and rethrows.
    fn walker_filter(&mut self, cell: Gc<'gc, JsCell>, node: u64) -> Result<u16, Fail<'gc>> {
        // Spec step 1: a reentrant filter call is an InvalidStateError, tested
        // before the `whatToShow` mask can answer `FILTER_SKIP`.
        if self.walker_active(cell)? {
            return Err(self.dom_exception(
                "InvalidStateError",
                "The traverser's filter is already running",
            ));
        }
        let mask = self.scope.get(cell).map_err(fail_gc)?.length;
        let node_type = self.dom_host_call(|host| host.node_type(node))?;
        let mask = value::to_uint32(mask);
        if mask & what_to_show_bit(node_type) == 0 {
            return Ok(FILTER_SKIP);
        }
        let filter = self.walker_filter_value(cell)?;
        if self.is_null(filter) {
            return Ok(FILTER_ACCEPT);
        }
        self.walker_set_active(cell, true)?;
        let argument = self.dom_wrap(node)?;
        let called = if self.is_callable(filter)? {
            self.call_value(filter, Val::undef(), &[argument], CallMode::Call)
        } else {
            let method = self.get_str(filter, "acceptNode")?;
            if !self.is_callable(method)? {
                Err(self.type_error("NodeFilter.acceptNode is not a function"))
            } else {
                self.call_value(method, filter, &[argument], CallMode::Call)
            }
        };
        self.walker_set_active(cell, false)?;
        let returned = called?;
        let number = self.to_number(returned)?;
        // Web IDL `unsigned short`: modulo 2^16 after truncation.
        let converted = value::to_uint32(number) & 0xFFFF;
        Ok(u16::try_from(converted).unwrap_or(FILTER_SKIP))
    }

    /// `Document.createTreeWalker(root, whatToShow = 0xFFFFFFFF, filter = null)`.
    ///
    /// Spec: WHATWG DOM §4.5 and §6.2. The walker's `current` starts at `root`.
    pub(crate) fn dom_create_tree_walker(
        &mut self,
        this: Val<'gc>,
        root: Val<'gc>,
        what_to_show: Val<'gc>,
        filter: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(document))? != NODE_TYPE_DOCUMENT {
            return Err(self.type_error("Illegal invocation"));
        }
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let root = self.walker_node_argument(root)?;
        let mask = if arg_count < 2 || self.is_undefined(what_to_show) {
            SHOW_ALL
        } else {
            self.walker_unsigned_long(what_to_show)?
        };
        let filter = if arg_count < 3 || self.is_nullish(filter) {
            None
        } else {
            self.walker_node_filter(filter)?
        };
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_TREE_WALKER_PROTO_ROOT)
            .map_err(fail_gc)?;
        let current = self.dom_wrap(root)?;
        let Some(current_cell) = current.cell else {
            return Err(host("DOM wrapper is not an object"));
        };
        let filter_value = filter.unwrap_or_else(Val::null);
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_TREE_WALKER);
            cell.proto = token.field(proto);
            cell.text = root.to_string();
            cell.target = token.field(current_cell);
            cell.length = f64::from(mask);
            write_slot(token, &mut cell.promise_result, filter_value);
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// Callback-interface conversion for `NodeFilter?` (WHATWG Web IDL §3.3).
    ///
    /// A function is directly callable; any other object must expose a callable
    /// `acceptNode`. A primitive is a `TypeError` because the interface is a
    /// callback interface rather than a callable type.
    fn walker_node_filter(&mut self, value: Val<'gc>) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if self.is_callable(value)? {
            return Ok(Some(value));
        }
        if self.is_object(value)? {
            let method = self.get_str(value, "acceptNode")?;
            if self.is_callable(method)? {
                return Ok(Some(value));
            }
        }
        Err(self.type_error("parameter 3 is not of type 'NodeFilter'"))
    }

    /// `TreeWalker.root`, WHATWG DOM §6.2.
    pub(crate) fn dom_tree_walker_root(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.walker_cell(this)?;
        let root = self.walker_root(cell)?;
        self.dom_wrap(root)
    }

    /// `TreeWalker.whatToShow`, WHATWG DOM §6.2.
    pub(crate) fn dom_tree_walker_what_to_show(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.walker_cell(this)?;
        let mask = self.scope.get(cell).map_err(fail_gc)?.length;
        Ok(Val::number(mask))
    }

    /// `TreeWalker.filter`, WHATWG DOM §6.2: the value given at creation.
    pub(crate) fn dom_tree_walker_filter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.walker_cell(this)?;
        self.walker_filter_value(cell)
    }

    /// `TreeWalker.currentNode` getter, WHATWG DOM §6.2.
    pub(crate) fn dom_tree_walker_current_node(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.walker_cell(this)?;
        self.walker_current(cell)
    }

    /// `TreeWalker.currentNode` setter, WHATWG DOM §6.2: any `Node`, with no
    /// containment check, so a script may move the cursor outside the root.
    pub(crate) fn dom_tree_walker_set_current_node(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.walker_cell(this)?;
        let node = self.walker_node_argument(node)?;
        self.walker_set_current(cell, node)?;
        Ok(Val::undef())
    }

    /// `TreeWalker.parentNode()`, WHATWG DOM §6.2.
    pub(crate) fn dom_tree_walker_parent_node(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.walker_cell(this)?;
        let root = self.walker_root(cell)?;
        let mut node = self.walker_current_handle(cell)?;
        while node != root {
            let Some(parent) = self.dom_host_call(|host| host.parent(node))? else {
                return Ok(Val::null());
            };
            node = parent;
            if self.walker_filter(cell, node)? == FILTER_ACCEPT {
                return self.walker_set_current(cell, node);
            }
        }
        Ok(Val::null())
    }

    /// `TreeWalker.firstChild()`; `TreeWalker.lastChild()` selects the other
    /// direction. Both are "traverse children" (WHATWG DOM §6.2).
    fn walker_traverse_children(
        &mut self,
        cell: Gc<'gc, JsCell>,
        first: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self.walker_root(cell)?;
        let current = self.walker_current_handle(cell)?;
        let start = self.dom_host_call(|host| {
            if first {
                host.first_child(current)
            } else {
                host.last_child(current)
            }
        })?;
        let mut node = start;
        while let Some(candidate) = node {
            let result = self.walker_filter(cell, candidate)?;
            if result == FILTER_ACCEPT {
                return self.walker_set_current(cell, candidate);
            }
            if result == FILTER_SKIP {
                let child = self.dom_host_call(|host| {
                    if first {
                        host.first_child(candidate)
                    } else {
                        host.last_child(candidate)
                    }
                })?;
                if let Some(child) = child {
                    node = Some(child);
                    continue;
                }
            }
            // Climb until a sibling of an ancestor appears; the spec stops at the
            // root or at the walker's current node.
            let mut cursor = candidate;
            loop {
                let sibling = self.dom_host_call(|host| {
                    if first {
                        host.next_sibling(cursor)
                    } else {
                        host.previous_sibling(cursor)
                    }
                })?;
                if let Some(sibling) = sibling {
                    node = Some(sibling);
                    break;
                }
                let Some(parent) = self.dom_host_call(|host| host.parent(cursor))? else {
                    return Ok(Val::null());
                };
                if parent == root || parent == current {
                    return Ok(Val::null());
                }
                cursor = parent;
            }
        }
        Ok(Val::null())
    }

    /// `TreeWalker.firstChild()`, WHATWG DOM §6.2.
    pub(crate) fn dom_tree_walker_first_child(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.walker_cell(this)?;
        self.walker_traverse_children(cell, true)
    }

    /// `TreeWalker.lastChild()`, WHATWG DOM §6.2.
    pub(crate) fn dom_tree_walker_last_child(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.walker_cell(this)?;
        self.walker_traverse_children(cell, false)
    }

    /// `TreeWalker.nextSibling()` / `previousSibling()`: "traverse siblings"
    /// (WHATWG DOM §6.2).
    fn walker_traverse_siblings(
        &mut self,
        cell: Gc<'gc, JsCell>,
        next: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self.walker_root(cell)?;
        let mut node = self.walker_current_handle(cell)?;
        if node == root {
            return Ok(Val::null());
        }
        loop {
            let mut sibling = self.dom_host_call(|host| {
                if next {
                    host.next_sibling(node)
                } else {
                    host.previous_sibling(node)
                }
            })?;
            while let Some(candidate) = sibling {
                node = candidate;
                let result = self.walker_filter(cell, node)?;
                if result == FILTER_ACCEPT {
                    return self.walker_set_current(cell, node);
                }
                sibling = self.dom_host_call(|host| {
                    if next {
                        host.first_child(node)
                    } else {
                        host.last_child(node)
                    }
                })?;
                if result == FILTER_REJECT || sibling.is_none() {
                    sibling = self.dom_host_call(|host| {
                        if next {
                            host.next_sibling(node)
                        } else {
                            host.previous_sibling(node)
                        }
                    })?;
                }
            }
            let Some(parent) = self.dom_host_call(|host| host.parent(node))? else {
                return Ok(Val::null());
            };
            node = parent;
            if node == root {
                return Ok(Val::null());
            }
            if self.walker_filter(cell, node)? == FILTER_ACCEPT {
                return Ok(Val::null());
            }
        }
    }

    /// `TreeWalker.nextSibling()`, WHATWG DOM §6.2.
    pub(crate) fn dom_tree_walker_next_sibling(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.walker_cell(this)?;
        self.walker_traverse_siblings(cell, true)
    }

    /// `TreeWalker.previousSibling()`, WHATWG DOM §6.2.
    pub(crate) fn dom_tree_walker_previous_sibling(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.walker_cell(this)?;
        self.walker_traverse_siblings(cell, false)
    }

    /// `TreeWalker.previousNode()`, WHATWG DOM §6.2.
    pub(crate) fn dom_tree_walker_previous_node(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.walker_cell(this)?;
        let root = self.walker_root(cell)?;
        let mut node = self.walker_current_handle(cell)?;
        while node != root {
            let mut sibling = self.dom_host_call(|host| host.previous_sibling(node))?;
            while let Some(candidate) = sibling {
                node = candidate;
                let mut result = self.walker_filter(cell, node)?;
                loop {
                    if result == FILTER_REJECT {
                        break;
                    }
                    let Some(child) = self.dom_host_call(|host| host.last_child(node))? else {
                        break;
                    };
                    node = child;
                    result = self.walker_filter(cell, node)?;
                }
                if result == FILTER_ACCEPT {
                    return self.walker_set_current(cell, node);
                }
                sibling = self.dom_host_call(|host| host.previous_sibling(node))?;
            }
            if node == root {
                return Ok(Val::null());
            }
            let Some(parent) = self.dom_host_call(|host| host.parent(node))? else {
                return Ok(Val::null());
            };
            node = parent;
            if self.walker_filter(cell, node)? == FILTER_ACCEPT {
                return self.walker_set_current(cell, node);
            }
        }
        Ok(Val::null())
    }

    /// `TreeWalker.nextNode()`, WHATWG DOM §6.2.
    pub(crate) fn dom_tree_walker_next_node(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.walker_cell(this)?;
        let root = self.walker_root(cell)?;
        let mut node = self.walker_current_handle(cell)?;
        let mut result = FILTER_ACCEPT;
        loop {
            while result != FILTER_REJECT {
                let Some(child) = self.dom_host_call(|host| host.first_child(node))? else {
                    break;
                };
                node = child;
                result = self.walker_filter(cell, node)?;
                if result == FILTER_ACCEPT {
                    return self.walker_set_current(cell, node);
                }
            }
            // The next node is the first following sibling of the current node or
            // of one of its ancestors, stopping at the root.
            let mut sibling = None;
            let mut temporary = Some(node);
            while let Some(cursor) = temporary {
                if cursor == root {
                    return Ok(Val::null());
                }
                sibling = self.dom_host_call(|host| host.next_sibling(cursor))?;
                if sibling.is_some() {
                    break;
                }
                temporary = self.dom_host_call(|host| host.parent(cursor))?;
            }
            let Some(candidate) = sibling else {
                return Ok(Val::null());
            };
            node = candidate;
            result = self.walker_filter(cell, node)?;
            if result == FILTER_ACCEPT {
                return self.walker_set_current(cell, node);
            }
        }
    }
}
