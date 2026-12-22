//! `NodeIterator` inside the interpreter.
//!
//! Spec: WHATWG DOM §6.1 (`NodeIterator`), §6 (filter node within traverser),
//! and §4.5 (`Document.createNodeIterator`). The host owns the tree, so the
//! iterator keeps only the root handle, its reference node pointer, its
//! candidate reference node pointer, the `whatToShow` bitmask, and the filter
//! value. Every traversal step re-reads the live tree through the
//! `parent`/`first_child`/`last_child`/`next_sibling`/`previous_sibling`
//! accessors, which is what the iterator collection (the root and its inclusive
//! descendants) requires: a mutation made after creation is observed by the
//! next traversal step, never a snapshot.
//!
//! The traversal is the standard's two-pointer algorithm: `reference` is the
//! last accepted position and `candidate reference` is the position the current
//! step is testing (§6.1 "to traverse"). Keeping the candidate in the iterator
//! state is what makes a removal performed **inside** the filter observable: the
//! host callbacks run before the node is unlinked, so
//! [`Interp::dom_node_iterator_pre_remove`] can retire both pointers exactly as
//! the spec's "NodeIterator pre-remove steps" and "adjust a node pointer" say.
//! Only iterators whose traversal is in flight (the filter callback is running)
//! are registered for that adjustment, because the VM's removal entry points are
//! the only place the pre-remove steps can run; see `exec::dom`. The steps run
//! immediately before the host mutation. A pre-insert call that the host then
//! rejects has already retired the pointers, where the spec would have thrown
//! before touching them; a failed `removeChild`/`replaceChild` is exact because
//! the parent check precedes the steps there.
//!
//! The hidden state lives on the wrapper cell: `text` is the root handle,
//! `keys[0]` the reference node handle, `keys[1]` the candidate node handle
//! (empty when there is no candidate), `iter_index` the `whatToShow` mask,
//! `primitive_id` carries the boolean flags, and `promise_result` owns the filter
//! value as a traced edge. Handles are stored as decimal text so the whole `u64`
//! range stays exact, exactly like the node-wrapper cells in [`super::dom`].

use ae_gc::Gc;

use super::dom_traversal_filter::{FILTER_ACCEPT, what_to_show_bit};
use super::exec_run::{fail_gc, write_slot};
use super::{Fail, Interp, Val, host};
use crate::cell::{JsCell, KIND_DOM_NODE, KIND_DOM_NODE_ITERATOR};
use crate::native::DOM_NODE_ITERATOR_PROTO_ROOT;
use crate::value;

/// The reference pointer's `pointer before` value (WHATWG DOM §6.1: it starts
/// as `true`, so the next traversal step re-tests the reference node itself).
const FLAG_POINTER_BEFORE_REFERENCE: u32 = 1 << 0;
/// The iterator is running its filter, which rejects re-entrant traversal
/// (WHATWG DOM §6, filter node step 1).
const FLAG_ACTIVE: u32 = 1 << 1;
/// The iterator has a non-null candidate reference (WHATWG DOM §6.1).
const FLAG_HAS_CANDIDATE: u32 = 1 << 2;
/// The candidate reference's `pointer before` value.
const FLAG_CANDIDATE_BEFORE: u32 = 1 << 3;

/// `Node.DOCUMENT_NODE` (WHATWG DOM §4.4).
const NODE_TYPE_DOCUMENT: u16 = 9;

impl<'gc> Interp<'gc> {
    /// The receiver as a `NodeIterator` cell, with the Web IDL brand check.
    fn dom_node_iterator_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_NODE_ITERATOR {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    /// A `Node` argument converted to its host handle, with the Web IDL typed
    /// argument message used for a mistyped platform-object argument.
    fn dom_node_iterator_node(&mut self, value: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Err(self.type_error("parameter 1 is not of type 'Node'"));
        };
        if self.kind(cell)? != KIND_DOM_NODE {
            return Err(self.type_error("parameter 1 is not of type 'Node'"));
        }
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        text.parse::<u64>()
            .map_err(|_| host("DOM wrapper holds a corrupt handle"))
    }

    /// The iterator's root handle.
    fn dom_node_iterator_root_handle(&mut self, cell: Gc<'gc, JsCell>) -> Result<u64, Fail<'gc>> {
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        text.parse::<u64>()
            .map_err(|_| host("NodeIterator holds a corrupt root handle"))
    }

    /// The reference node pointer (node handle, pointer-before flag).
    fn dom_node_iterator_reference_pointer(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<(u64, bool), Fail<'gc>> {
        let root = self.dom_node_iterator_root_handle(cell)?;
        let borrowed = self.scope.get(cell).map_err(fail_gc)?;
        let reference = match borrowed
            .keys_slice()
            .first()
            .filter(|text| !text.is_empty())
        {
            Some(text) => text
                .parse::<u64>()
                .map_err(|_| host("NodeIterator holds a corrupt reference handle"))?,
            None => root,
        };
        let before = borrowed.primitive_id() & FLAG_POINTER_BEFORE_REFERENCE != 0;
        Ok((reference, before))
    }

    /// Stores the reference node pointer (WHATWG DOM §6.1, reference).
    fn dom_node_iterator_set_reference(
        &mut self,
        cell: Gc<'gc, JsCell>,
        reference: u64,
        before: bool,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(cell, |object, _| {
                let keys = object.extra_mut().keys_mut();
                if keys.is_empty() {
                    keys.push(String::new());
                }
                if let Some(slot) = keys.first_mut() {
                    slot.clear();
                    reference.to_string().clone_into(slot);
                }
                if before {
                    object.set_primitive_id(object.primitive_id() | FLAG_POINTER_BEFORE_REFERENCE);
                } else {
                    object.set_primitive_id(object.primitive_id() & !FLAG_POINTER_BEFORE_REFERENCE);
                }
            })
            .map_err(fail_gc)
    }

    /// The candidate reference node pointer, or `None` when it is null.
    fn dom_node_iterator_candidate(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Option<(u64, bool)>, Fail<'gc>> {
        let borrowed = self.scope.get(cell).map_err(fail_gc)?;
        if borrowed.primitive_id() & FLAG_HAS_CANDIDATE == 0 {
            return Ok(None);
        }
        let Some(text) = borrowed.keys_slice().get(1).filter(|text| !text.is_empty()) else {
            return Err(host("NodeIterator lost its candidate handle"));
        };
        let candidate = text
            .parse::<u64>()
            .map_err(|_| host("NodeIterator holds a corrupt candidate handle"))?;
        let before = borrowed.primitive_id() & FLAG_CANDIDATE_BEFORE != 0;
        Ok(Some((candidate, before)))
    }

    /// Stores or clears the candidate reference node pointer (WHATWG DOM §6.1).
    fn dom_node_iterator_set_candidate(
        &mut self,
        cell: Gc<'gc, JsCell>,
        candidate: Option<(u64, bool)>,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(cell, |object, _| {
                let keys = object.extra_mut().keys_mut();
                if keys.len() < 2 {
                    keys.resize(2, String::new());
                }
                match candidate {
                    Some((node, before)) => {
                        if let Some(slot) = keys.get_mut(1) {
                            slot.clear();
                            node.to_string().clone_into(slot);
                        }
                        object.set_primitive_id(object.primitive_id() | FLAG_HAS_CANDIDATE);
                        if before {
                            object.set_primitive_id(object.primitive_id() | FLAG_CANDIDATE_BEFORE);
                        } else {
                            object.set_primitive_id(object.primitive_id() & !FLAG_CANDIDATE_BEFORE);
                        }
                    }
                    None => {
                        if let Some(slot) = keys.get_mut(1) {
                            slot.clear();
                        }
                        object.set_primitive_id(object.primitive_id() & !FLAG_HAS_CANDIDATE);
                        object.set_primitive_id(object.primitive_id() & !FLAG_CANDIDATE_BEFORE);
                    }
                }
            })
            .map_err(fail_gc)
    }

    /// Sets or clears the iterator's `is active` flag (WHATWG DOM §6).
    fn dom_node_iterator_set_active(
        &mut self,
        cell: Gc<'gc, JsCell>,
        active: bool,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(cell, |object, _| {
                if active {
                    object.set_primitive_id(object.primitive_id() | FLAG_ACTIVE);
                } else {
                    object.set_primitive_id(object.primitive_id() & !FLAG_ACTIVE);
                }
            })
            .map_err(fail_gc)
    }

    /// The filter value, or `None` for the `null` filter.
    fn dom_node_iterator_filter_value(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        Ok(self
            .scope
            .read_field(cell, JsCell::promise_result_field)
            .map_err(fail_gc)?
            .map(Val::from_cell))
    }

    /// `whatToShow` for this iterator.
    fn dom_node_iterator_what_to_show(&mut self, cell: Gc<'gc, JsCell>) -> Result<u32, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.iter_index())
    }

    /// The first node following `node` in the iterator collection (tree order,
    /// confined to the root subtree).
    ///
    /// Spec: WHATWG DOM §6.1 (traverse), "the first node following iterator's
    /// candidate reference's node in iterator's iterator collection". A node
    /// outside the root subtree (one the script moved after creating the
    /// iterator) has no following node because the walk stops when the parent
    /// chain leaves the tree or reaches the root.
    fn dom_node_iterator_following(
        &mut self,
        root: u64,
        node: u64,
    ) -> Result<Option<u64>, Fail<'gc>> {
        if let Some(child) = self.dom_host_call(|host| host.first_child(node))? {
            return Ok(Some(child));
        }
        let mut cursor = node;
        while cursor != root {
            if let Some(sibling) = self.dom_host_call(|host| host.next_sibling(cursor))? {
                return Ok(Some(sibling));
            }
            match self.dom_host_call(|host| host.parent(cursor))? {
                Some(parent) => cursor = parent,
                None => return Ok(None),
            }
        }
        Ok(None)
    }

    /// The first node preceding `node` in the iterator collection: the deepest
    /// last descendant of the previous sibling, else the parent.
    ///
    /// Spec: WHATWG DOM §6.1 (traverse), "the first node preceding iterator's
    /// candidate reference's node in iterator's iterator collection". The root
    /// itself has no preceding node.
    fn dom_node_iterator_preceding(
        &mut self,
        root: u64,
        node: u64,
    ) -> Result<Option<u64>, Fail<'gc>> {
        if node == root {
            return Ok(None);
        }
        if let Some(previous) = self.dom_host_call(|host| host.previous_sibling(node))? {
            return self
                .dom_node_iterator_last_inclusive_descendant(previous)
                .map(Some);
        }
        self.dom_host_call(|host| host.parent(node))
    }

    /// The inclusive descendant of `node` that appears last in tree order.
    fn dom_node_iterator_last_inclusive_descendant(&mut self, node: u64) -> Result<u64, Fail<'gc>> {
        let mut deepest = node;
        while let Some(last) = self.dom_host_call(|host| host.last_child(deepest))? {
            deepest = last;
        }
        Ok(deepest)
    }

    /// "Filter a node" for this iterator (WHATWG DOM §6), answering whether it
    /// is accepted.
    ///
    /// The active flag test comes first, then the `whatToShow` bit for the
    /// node's type, then the filter. The flag is cleared before a thrown filter
    /// exception resumes the unwind, so a script that catches the exception can
    /// keep traversing.
    fn dom_node_iterator_accepts(
        &mut self,
        cell: Gc<'gc, JsCell>,
        node: u64,
    ) -> Result<bool, Fail<'gc>> {
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id() & FLAG_ACTIVE != 0 {
            return Err(self.dom_exception(
                "InvalidStateError",
                "The NodeIterator is already running its filter",
            ));
        }
        let node_type = self.dom_host_call(|host| host.node_type(node))?;
        if self.dom_node_iterator_what_to_show(cell)? & what_to_show_bit(node_type) == 0 {
            return Ok(false);
        }
        let Some(filter) = self.dom_node_iterator_filter_value(cell)? else {
            return Ok(true);
        };
        let wrapper = self.dom_wrap(node)?;
        self.dom_node_iterator_set_active(cell, true)?;
        // The traversal registers itself so a removal inside the callback runs
        // the pre-remove steps against this iterator (WHATWG DOM §6.1).
        self.dom_traversal_enter(cell);
        let outcome = self.dom_call_node_filter(filter, wrapper);
        self.dom_traversal_leave();
        self.dom_node_iterator_set_active(cell, false)?;
        let code = outcome?;
        Ok(value::to_uint32(self.to_number(code)?) == u32::from(FILTER_ACCEPT))
    }

    /// Registers an iterator whose filter is running so a removal performed by
    /// the callback runs the pre-remove steps against it (WHATWG DOM §6.1).
    fn dom_traversal_enter(&mut self, cell: Gc<'gc, JsCell>) {
        self.dom_active_traversers.push(cell);
    }

    /// Removes the innermost in-flight iterator.
    fn dom_traversal_leave(&mut self) {
        self.dom_active_traversers.pop();
    }

    /// Runs the `NodeIterator` pre-remove steps for every direct child of
    /// `parent`, in tree order, before a bulk mutation replaces them.
    ///
    /// Spec: WHATWG DOM §4.2.3, replace all (each child is removed by the
    /// remove algorithm, which runs the pre-remove steps). This covers the
    /// host-internal bulk setters (`textContent`, `innerHTML`) whose removals
    /// never re-enter the VM one node at a time.
    pub(crate) fn dom_pre_remove_children(&mut self, parent: u64) -> Result<(), Fail<'gc>> {
        if self.dom_live_node_iterators.is_empty() && self.dom_active_traversers.is_empty() {
            return Ok(());
        }
        for child in self.dom_host_call(|host| host.child_nodes(parent))? {
            self.dom_pre_remove_node(child)?;
        }
        Ok(())
    }

    /// Runs the `NodeIterator` pre-remove steps for `child` when it really is a
    /// child of `parent`.
    ///
    /// Spec: WHATWG DOM §4.2.3, the remove algorithm's parent validity check
    /// precedes the pre-remove steps, so a failing `removeChild`/`replaceChild`
    /// must not move an in-flight pointer.
    pub(crate) fn dom_pre_remove_child_of(
        &mut self,
        parent: u64,
        child: u64,
    ) -> Result<(), Fail<'gc>> {
        if self.dom_live_node_iterators.is_empty() && self.dom_active_traversers.is_empty() {
            return Ok(());
        }
        if self.dom_host_call(|host| host.parent(child))? == Some(parent) {
            self.dom_node_iterator_pre_remove(child)?;
        }
        Ok(())
    }

    /// Runs the `NodeIterator` pre-remove steps for a node the VM is about to
    /// detach, while it is still linked.
    ///
    /// Spec: WHATWG DOM §4.2.3 (`remove`) runs this for every live
    /// `NodeIterator` in the realm (held weakly in `dom_live_node_iterators`)
    /// plus any pinned active traversers.
    pub(crate) fn dom_pre_remove_node(&mut self, node: u64) -> Result<(), Fail<'gc>> {
        if self.dom_live_node_iterators.is_empty() && self.dom_active_traversers.is_empty() {
            return Ok(());
        }
        self.dom_node_iterator_pre_remove(node)
    }

    fn dom_node_iterator_adjust_one(
        &mut self,
        cell: Gc<'gc, JsCell>,
        node: u64,
    ) -> Result<(), Fail<'gc>> {
        let root = self.dom_node_iterator_root_handle(cell)?;
        let (reference, before) = self.dom_node_iterator_reference_pointer(cell)?;
        let (reference, before) =
            self.dom_node_iterator_adjust_pointer(root, reference, before, node)?;
        self.dom_node_iterator_set_reference(cell, reference, before)?;
        if let Some((candidate, candidate_before)) = self.dom_node_iterator_candidate(cell)? {
            let (candidate, candidate_before) =
                self.dom_node_iterator_adjust_pointer(root, candidate, candidate_before, node)?;
            self.dom_node_iterator_set_candidate(cell, Some((candidate, candidate_before)))?;
        }
        Ok(())
    }

    /// The `NodeIterator` pre-remove steps (WHATWG DOM §6.1).
    ///
    /// The VM calls this immediately before `node` leaves its parent, while it
    /// is still linked, for every live `NodeIterator` in the realm (and any
    /// pinned active traverser not yet seen).
    ///
    /// Spec: "Set nodeIterator's reference to the result of adjusting a node
    /// pointer given nodeIterator's reference, nodeIterator, and toBeRemovedNode.
    /// If nodeIterator's candidate reference is non-null, then set
    /// nodeIterator's candidate reference to the result of adjusting a node
    /// pointer given nodeIterator's candidate reference, nodeIterator, and
    /// toBeRemovedNode."
    pub(crate) fn dom_node_iterator_pre_remove(&mut self, node: u64) -> Result<(), Fail<'gc>> {
        let mut live_cells = Vec::new();
        let mut seen = Vec::new();
        let weak_list = std::mem::take(&mut self.dom_live_node_iterators);
        let mut kept = Vec::with_capacity(weak_list.len());
        for weak in weak_list {
            if let Ok(Some(cell)) = self.scope.upgrade_weak::<JsCell>(&weak) {
                seen.push(cell.compressed());
                live_cells.push(cell);
                kept.push(weak);
            }
        }
        self.dom_live_node_iterators = kept;
        for cell in live_cells {
            self.dom_node_iterator_adjust_one(cell, node)?;
        }
        for index in 0..self.dom_active_traversers.len() {
            let cell = self.dom_active_traversers[index];
            if !seen.contains(&cell.compressed()) {
                self.dom_node_iterator_adjust_one(cell, node)?;
            }
        }
        Ok(())
    }

    /// "Adjust a node pointer" (WHATWG DOM §6.1).
    ///
    /// Step 1 keeps a pointer whose node is not inside the removed subtree, and
    /// every pointer of an iterator whose root is being removed or removed above.
    /// A pointer before the subtree moves to the first node following the
    /// subtree that is still inside the iterator's root; otherwise the pointer
    /// moves to the removed node's parent or the last inclusive descendant of
    /// its previous sibling, with `pointer before` cleared.
    fn dom_node_iterator_adjust_pointer(
        &mut self,
        root: u64,
        pointer: u64,
        before: bool,
        removed: u64,
    ) -> Result<(u64, bool), Fail<'gc>> {
        if !self.dom_host_call(|host| host.contains(removed, pointer))?
            || self.dom_host_call(|host| host.contains(removed, root))?
        {
            return Ok((pointer, before));
        }
        if before && let Some(next) = self.dom_node_iterator_following_outside(root, removed)? {
            return Ok((next, true));
        }
        let previous = self.dom_host_call(|host| host.previous_sibling(removed))?;
        let new_node = match previous {
            Some(previous) => self.dom_node_iterator_last_inclusive_descendant(previous)?,
            None => self
                .dom_host_call(|host| host.parent(removed))?
                .ok_or_else(|| host("pre-remove node has no parent"))?,
        };
        Ok((new_node, false))
    }

    /// The first node following `removed` that is an inclusive descendant of
    /// `root` and not an inclusive descendant of `removed` (WHATWG DOM §6.1,
    /// adjust a node pointer step 2.1).
    ///
    /// The removed node's subtree is being retired, so the first such node is
    /// the next sibling of the removed node or of its nearest ancestor below the
    /// root.
    fn dom_node_iterator_following_outside(
        &mut self,
        root: u64,
        removed: u64,
    ) -> Result<Option<u64>, Fail<'gc>> {
        let mut cursor = removed;
        while cursor != root {
            if let Some(sibling) = self.dom_host_call(|host| host.next_sibling(cursor))? {
                return Ok(Some(sibling));
            }
            match self.dom_host_call(|host| host.parent(cursor))? {
                Some(parent) => cursor = parent,
                None => return Ok(None),
            }
        }
        Ok(None)
    }

    /// The traversal loop (WHATWG DOM §6.1 "to traverse").
    fn dom_node_iterator_traverse(
        &mut self,
        cell: Gc<'gc, JsCell>,
        next: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // A reentrant traversal reaches "filter node" and throws there, but it
        // must not disturb the in-flight outer traversal's candidate reference,
        // so the same condition is rejected before any state is written.
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id() & FLAG_ACTIVE != 0 {
            return Err(self.dom_exception(
                "InvalidStateError",
                "The NodeIterator is already running its filter",
            ));
        }
        let root = self.dom_node_iterator_root_handle(cell)?;
        let (reference, before) = self.dom_node_iterator_reference_pointer(cell)?;
        self.dom_node_iterator_set_candidate(cell, Some((reference, before)))?;
        loop {
            let Some((candidate, before)) = self.dom_node_iterator_candidate(cell)? else {
                return Err(host("NodeIterator lost its candidate reference"));
            };
            let (node, before) = if next {
                if before {
                    (candidate, false)
                } else {
                    match self.dom_node_iterator_following(root, candidate)? {
                        Some(following) => (following, false),
                        None => break,
                    }
                }
            } else if before {
                match self.dom_node_iterator_preceding(root, candidate)? {
                    Some(preceding) => (preceding, true),
                    None => break,
                }
            } else {
                (candidate, true)
            };
            self.dom_node_iterator_set_candidate(cell, Some((node, before)))?;
            match self.dom_node_iterator_accepts(cell, node) {
                Ok(true) => {
                    let Some((reference, before)) = self.dom_node_iterator_candidate(cell)? else {
                        return Err(host("NodeIterator lost its candidate reference"));
                    };
                    self.dom_node_iterator_set_reference(cell, reference, before)?;
                    self.dom_node_iterator_set_candidate(cell, None)?;
                    return self.dom_wrap(node);
                }
                Ok(false) => {}
                Err(fail) => {
                    // Spec: if filtering throws, the candidate reference is
                    // cleared before the exception is rethrown.
                    self.dom_node_iterator_set_candidate(cell, None)?;
                    return Err(fail);
                }
            }
        }
        self.dom_node_iterator_set_candidate(cell, None)?;
        Ok(Val::null())
    }

    /// `Document.createNodeIterator(root, whatToShow, filter)`, WHATWG DOM §4.5.
    ///
    /// The arguments are already `undefined`-filled by the caller. Web IDL
    /// §3.2.15 applies the declared default only when the argument is missing or
    /// `undefined`, so the default `whatToShow` is `0xFFFFFFFF` and the default
    /// filter is `null` before any conversion runs.
    pub(crate) fn dom_create_node_iterator(
        &mut self,
        this: Val<'gc>,
        root: Val<'gc>,
        what_to_show: Val<'gc>,
        filter: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(document))? != NODE_TYPE_DOCUMENT {
            return Err(self.type_error("Illegal invocation"));
        }
        let root = self.dom_node_iterator_node(root)?;
        let mask = if self.is_undefined(what_to_show) {
            u32::MAX
        } else {
            value::to_uint32(self.to_number(what_to_show)?)
        };
        let filter = self.dom_node_filter_argument(filter, 2)?;
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_NODE_ITERATOR_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_NODE_ITERATOR);
            cell.set_proto(token.field(proto));
            cell.set_text(root.to_string());
            let extra = cell.extra_mut();
            extra.keys_mut().push(root.to_string());
            extra.keys_mut().push(String::new());
            if let Some(filter) = filter {
                write_slot(token, extra.promise_result_mut(), filter);
            }
            cell.set_iter_index(mask);
            cell.set_primitive_id(FLAG_POINTER_BEFORE_REFERENCE);
            cell
        })?;
        let weak = self.scope.weak(cell).map_err(fail_gc)?;
        if self.dom_live_node_iterators.len() >= 64 {
            let weak_list = std::mem::take(&mut self.dom_live_node_iterators);
            let mut kept = Vec::with_capacity(weak_list.len());
            for entry in weak_list {
                if self
                    .scope
                    .upgrade_weak::<JsCell>(&entry)
                    .ok()
                    .flatten()
                    .is_some()
                {
                    kept.push(entry);
                }
            }
            self.dom_live_node_iterators = kept;
        }
        self.dom_live_node_iterators.push(weak);
        Ok(Val::from_cell(cell))
    }

    /// `NodeIterator.root`, `[SameObject]` (WHATWG DOM §6.1).
    pub(crate) fn dom_node_iterator_root(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_node_iterator_cell(this)?;
        let root = self.dom_node_iterator_root_handle(cell)?;
        self.dom_wrap(root)
    }

    /// `NodeIterator.referenceNode` (WHATWG DOM §6.1).
    pub(crate) fn dom_node_iterator_reference(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_node_iterator_cell(this)?;
        let (reference, _) = self.dom_node_iterator_reference_pointer(cell)?;
        self.dom_wrap(reference)
    }

    /// `NodeIterator.pointerBeforeReferenceNode` (WHATWG DOM §6.1).
    pub(crate) fn dom_node_iterator_pointer_before(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_node_iterator_cell(this)?;
        let (_, before) = self.dom_node_iterator_reference_pointer(cell)?;
        Ok(Val::bool(before))
    }

    /// `NodeIterator.whatToShow` (WHATWG DOM §6.1).
    pub(crate) fn dom_node_iterator_mask(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_node_iterator_cell(this)?;
        let mask = self.dom_node_iterator_what_to_show(cell)?;
        Ok(Val::number(f64::from(mask)))
    }

    /// `NodeIterator.filter` (WHATWG DOM §6.1): the stored value, or `null`.
    pub(crate) fn dom_node_iterator_filter(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_node_iterator_cell(this)?;
        Ok(self
            .dom_node_iterator_filter_value(cell)?
            .unwrap_or_else(Val::null))
    }

    /// `NodeIterator.nextNode()` (WHATWG DOM §6.1).
    pub(crate) fn dom_node_iterator_next(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_node_iterator_cell(this)?;
        self.dom_node_iterator_traverse(cell, true)
    }

    /// `NodeIterator.previousNode()` (WHATWG DOM §6.1).
    pub(crate) fn dom_node_iterator_previous(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_node_iterator_cell(this)?;
        self.dom_node_iterator_traverse(cell, false)
    }

    /// `NodeIterator.detach()` (WHATWG DOM §6.1): a no-op that still
    /// brand-checks the receiver.
    pub(crate) fn dom_node_iterator_detach(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_node_iterator_cell(this)?;
        Ok(Val::undef())
    }
}

#[cfg(test)]
mod tests {
    use super::super::dom_traversal_test_host::TraversalDom;
    use crate::{Realm, VmError, test_config};

    fn realm() -> Result<Realm, VmError> {
        Realm::with_config(test_config())
    }

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    /// A DOM realm with `html > body > div > (span > 't', 'tail')`.
    fn tree_realm() -> Result<Realm, VmError> {
        let mut realm = realm()?;
        realm.install_dom(Box::new(TraversalDom::new()))?;
        eval(
            &mut realm,
            "var html = document.createElement('html');
             var body = document.createElement('body');
             document.appendChild(html);
             html.appendChild(body);
             var div = document.createElement('div');
             var span = document.createElement('span');
             span.appendChild(document.createTextNode('t'));
             div.appendChild(span);
             div.appendChild(document.createTextNode('tail'));
             body.appendChild(div);",
        )?;
        Ok(realm)
    }

    #[test]
    fn create_node_iterator_shape_and_defaults() -> Result<(), VmError> {
        // WHATWG DOM §4.5 `createNodeIterator`: `whatToShow` defaults to
        // 0xFFFFFFFF, `filter` to null, and the method length is 1.
        let mut realm = tree_realm()?;
        for source in [
            "typeof NodeIterator === 'function'",
            "NodeIterator.length === 0",
            "document.createNodeIterator.length === 1",
            "document.createNodeIterator(document).whatToShow === 0xFFFFFFFF",
            "document.createNodeIterator(document).filter === null",
            "document.createNodeIterator(document).root === document",
            "document.createNodeIterator(document).referenceNode === document",
            "document.createNodeIterator(document).pointerBeforeReferenceNode === true",
            "document.createNodeIterator(document, 1) instanceof NodeIterator",
            "Object.prototype.toString.call(document.createNodeIterator(document)) ===
             '[object NodeIterator]'",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        assert_eq!(
            eval(&mut realm, "document.createNodeIterator(document).detach()")?,
            "undefined"
        );
        assert!(
            eval(&mut realm, "new NodeIterator()").is_err(),
            "NodeIterator has no constructor"
        );
        Ok(())
    }

    #[test]
    fn next_node_walks_the_live_tree_in_document_order() -> Result<(), VmError> {
        // WHATWG DOM §6.1 `nextNode`: the iterator collection is the root and
        // its inclusive descendants, in tree order.
        let mut realm = tree_realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var it = document.createNodeIterator(document);
                 var names = [];
                 for (var node = it.nextNode(); node !== null; node = it.nextNode()) {
                   names.push(node.nodeName);
                 }
                 names.join(',')"
            )?,
            "#document,HTML,BODY,DIV,SPAN,#text,#text"
        );
        assert_eq!(eval(&mut realm, "it.nextNode() === null",)?, "true");
        // A null result leaves the reference and pointer untouched (WHATWG DOM
        // §6.1 traverse step 3), so the reference is the last visited node.
        assert_eq!(
            eval(
                &mut realm,
                "it.referenceNode === div.firstChild.nextSibling",
            )?,
            "true"
        );
        assert_eq!(
            eval(&mut realm, "it.pointerBeforeReferenceNode === false",)?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn what_to_show_filters_by_node_type() -> Result<(), VmError> {
        // WHATWG DOM §6 filter node step 2: the `1 << (nodeType - 1)` bit gates
        // filtering before the callback runs.
        let mut realm = tree_realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var elements = document.createNodeIterator(document, 1);
                 var names = [];
                 for (var node = elements.nextNode(); node !== null; node = elements.nextNode()) {
                   names.push(node.nodeName);
                 }
                 names.join(',')"
            )?,
            "HTML,BODY,DIV,SPAN"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var texts = document.createNodeIterator(document, 4);
                 var count = 0;
                 while (texts.nextNode() !== null) { count++; }
                 count"
            )?,
            "2"
        );
        // A bit outside 1..=12 accepts nothing.
        assert_eq!(
            eval(
                &mut realm,
                "document.createNodeIterator(document, 0).nextNode() === null"
            )?,
            "true"
        );
        // `whatToShow` is an `unsigned long`: the mask wraps modulo 2^32 and a
        // node type outside the mask answers without invoking the filter.
        assert_eq!(
            eval(
                &mut realm,
                "var mask = document.createNodeIterator(document, -1);
                 mask.whatToShow === 0xFFFFFFFF"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn filter_function_and_object_control_acceptance() -> Result<(), VmError> {
        // WHATWG DOM §6 filter node steps 4-8: FILTER_ACCEPT (1) accepts;
        // FILTER_REJECT (2) and FILTER_SKIP (3) both skip a NodeIterator node.
        let mut realm = tree_realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var it = document.createNodeIterator(document, 0xFFFFFFFF,
                   function(node) { return node.nodeName === 'SPAN' ? 1 : 3; });
                 var names = [];
                 for (var node = it.nextNode(); node !== null; node = it.nextNode()) {
                   names.push(node.nodeName);
                 }
                 names.join(',') + '|' + (it.filter === null)"
            )?,
            "SPAN|false"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var seen = null;
                 var filter = { acceptNode: function(node) { seen = this; return 2; } };
                 var object = document.createNodeIterator(document, 0xFFFFFFFF, filter);
                 [object.nextNode() === null, seen === filter, object.filter === filter].join(',')"
            )?,
            "true,true,true"
        );
        Ok(())
    }

    #[test]
    fn filter_conversion_is_deferred_and_reads_accept_node_per_traverse() -> Result<(), VmError> {
        // WHATWG Web IDL §3.2.16: any object converts; §3.11.3: a non-callable
        // object has `acceptNode` read on every invocation, and a throwing read
        // propagates.
        let mut realm = tree_realm()?;
        for source in [
            "var walker = document.createNodeIterator(document, 0xFFFFFFFF, {});
             var threw = false;
             try { walker.nextNode(); } catch (e) { threw = e instanceof TypeError; }
             threw",
            "var walker = document.createNodeIterator(document, 0xFFFFFFFF, { acceptNode: 5 });
             var threw = false;
             try { walker.nextNode(); } catch (e) { threw = e instanceof TypeError; }
             threw",
            "var error = { name: 'test' };
             var filter = { get acceptNode() { throw error; } };
             var walker = document.createNodeIterator(document, 0xFFFFFFFF, filter);
             var caught = null;
             try { walker.nextNode(); } catch (e) { caught = e; }
             caught === error",
            "var threw = false;
             try { document.createNodeIterator(document, 0xFFFFFFFF, 5); }
             catch (e) { threw = e instanceof TypeError; }
             threw",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        // The filter value is stored as converted; `acceptNode` is looked up once
        // per invocation, never at creation.
        assert_eq!(
            eval(
                &mut realm,
                "var calls = 0;
                 var filter = { get acceptNode() { calls++; return function() { return 1; }; } };
                 var walker = document.createNodeIterator(document, 0xFFFFFFFF, filter);
                 walker.nextNode(); walker.nextNode();
                 String(calls)"
            )?,
            "2"
        );
        Ok(())
    }

    #[test]
    fn previous_node_restores_the_reference_and_pointer() -> Result<(), VmError> {
        // WHATWG DOM §6.1 `previousNode`: the pointer lands before the returned
        // node, so a following `nextNode` yields it again.
        let mut realm = tree_realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var it = document.createNodeIterator(document);
                 var first = it.nextNode();
                 var second = it.nextNode();
                 var back = it.previousNode();
                 var again = it.nextNode();
                 var beforeStart = it.previousNode() === it.referenceNode;
                 [first === document, second.nodeName, back.nodeName,
                  it.pointerBeforeReferenceNode, again === second].join(',')"
            )?,
            "true,HTML,HTML,true,true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var start = document.createNodeIterator(document);
                 [start.previousNode() === null,
                  start.referenceNode === document,
                  start.pointerBeforeReferenceNode].join(',')"
            )?,
            "true,true,true"
        );
        Ok(())
    }

    #[test]
    fn traversal_observes_mutations_made_after_creation() -> Result<(), VmError> {
        // WHATWG DOM §6.1: the iterator collection is not a snapshot, so a node
        // inserted after creation is visited by later steps.
        let mut realm = tree_realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var it = document.createNodeIterator(document, 1);
                 var first = it.nextNode().nodeName;
                 var em = document.createElement('em');
                 div.appendChild(em);
                 var rest = [];
                 for (var node = it.nextNode(); node !== null; node = it.nextNode()) {
                   rest.push(node.nodeName);
                 }
                 first + '|' + rest.join(',')"
            )?,
            "HTML|BODY,DIV,SPAN,EM"
        );
        Ok(())
    }

    #[test]
    fn reentrant_filter_throws_invalid_state_error() -> Result<(), VmError> {
        // WHATWG DOM §6 filter node step 1: an iterator running its filter
        // rejects re-entrant traversal, and the flag clears when the throw
        // unwinds.
        let mut realm = tree_realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var caught = false;
                 var it;
                 var filter = function(node) {
                   if (!caught) {
                     try { it.nextNode(); }
                     catch (e) { caught = e.name === 'InvalidStateError'; }
                   }
                   return 1;
                 };
                 it = document.createNodeIterator(document, 0xFFFFFFFF, filter);
                 var first = it.nextNode();
                 var second = it.nextNode();
                 [caught, first === document, second.nodeName].join(',')"
            )?,
            "true,true,HTML"
        );
        Ok(())
    }

    #[test]
    fn removing_the_filtered_node_retargets_the_reference() -> Result<(), VmError> {
        // WHATWG DOM §6.1 pre-remove steps + adjust a node pointer. The filter
        // removes its own candidate; the step still returns that node, while the
        // reference retires to the previously accepted node.
        let mut realm = tree_realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var root = document.createElement('div');
                 var a = document.createElement('a-el');
                 var b = document.createElement('b-el');
                 var c = document.createElement('c-el');
                 root.append(a, b, c);
                 var removed = false;
                 var it = document.createNodeIterator(root, 1, {
                   acceptNode: function(node) {
                     if (node === b) { b.remove(); removed = true; }
                     return 1;
                   }
                 });
                 var first = it.nextNode();
                 var second = it.nextNode();
                 var returned = it.nextNode();
                 [first === root, second === a, removed, returned === b,
                  it.referenceNode === a, it.pointerBeforeReferenceNode,
                  it.nextNode() === c].join(',')"
            )?,
            "true,true,true,true,true,false,true"
        );
        Ok(())
    }

    #[test]
    fn removing_an_ancestor_with_pointer_before_retargets_to_the_following_node()
    -> Result<(), VmError> {
        // WHATWG DOM §6.1 adjust a node pointer step 2: with the pointer before
        // the reference inside the removed subtree, the reference moves to the
        // first node following the subtree within the root, keeping the pointer
        // before.
        let mut realm = tree_realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var root = document.createElement('div');
                 var a = document.createElement('a-el');
                 var b = document.createElement('b-el');
                 var b1 = document.createElement('b1-el');
                 var c = document.createElement('c-el');
                 a.appendChild(document.createElement('a1-el'));
                 b.appendChild(b1);
                 root.append(a, b, c);
                 var armed = false;
                 var it = document.createNodeIterator(root, 1, {
                   acceptNode: function(node) {
                     if (armed && node === b1) { b.remove(); }
                     return 1;
                   }
                 });
                 // root, a, a1, b, b1: the next previousNode() filters b1 with
                 // the pointer before it, and that filter removes b.
                 for (var i = 0; i < 5; i++) it.nextNode();
                 armed = true;
                 var returned = it.previousNode();
                 [returned === b1, it.referenceNode === c,
                  it.pointerBeforeReferenceNode].join(',')"
            )?,
            "true,true,true"
        );
        Ok(())
    }

    #[test]
    fn removing_an_ancestor_without_a_following_node_flips_the_pointer() -> Result<(), VmError> {
        // WHATWG DOM §6.1 adjust a node pointer step 3 when step 2 finds no
        // following node within the root: the reference becomes the last
        // inclusive descendant of the removed node's previous sibling and the
        // pointer is no longer before it.
        let mut realm = tree_realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var root = document.createElement('div');
                 var a = document.createElement('a-el');
                 var a1 = document.createElement('a1-el');
                 var b = document.createElement('b-el');
                 var b1 = document.createElement('b1-el');
                 a.appendChild(a1);
                 b.appendChild(b1);
                 root.append(a, b);
                 var armed = false;
                 var it = document.createNodeIterator(root, 1, {
                   acceptNode: function(node) {
                     if (armed && node === b1) { b.remove(); }
                     return 1;
                   }
                 });
                 for (var i = 0; i < 5; i++) it.nextNode();
                 armed = true;
                 var returned = it.previousNode();
                 [returned === b1, it.referenceNode === a1,
                  it.pointerBeforeReferenceNode].join(',')"
            )?,
            "true,true,false"
        );
        Ok(())
    }

    #[test]
    fn bulk_host_removal_during_filtering_retargets_the_reference() -> Result<(), VmError> {
        // Spec: WHATWG DOM §4.2.3 replace all runs the remove algorithm for each
        // child, so a `textContent` write inside a filter retires the in-flight
        // pointers exactly like `removeChild` does.
        let mut realm = tree_realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var root = document.createElement('div');
                 var a = document.createElement('a-el');
                 var a1 = document.createElement('a1-el');
                 a.appendChild(a1);
                 root.appendChild(a);
                 var armed = false;
                 var it = document.createNodeIterator(root, 1, {
                   acceptNode: function(node) {
                     if (armed && node === a1) { root.textContent = ''; }
                     return 1;
                   }
                 });
                 it.nextNode();
                 it.nextNode();
                 armed = true;
                 var returned = it.nextNode();
                 [returned === a1, it.referenceNode === root,
                  it.pointerBeforeReferenceNode, it.nextNode() === null].join(',')"
            )?,
            "true,true,false,true"
        );
        Ok(())
    }

    #[test]
    fn receiver_and_argument_checks_throw_type_error() -> Result<(), VmError> {
        // Web IDL §3.7.10 brand checks and §3.2.15 argument conversion.
        let mut realm = tree_realm()?;
        for source in [
            "var threw = false;
             try { NodeIterator.prototype.nextNode.call({}); }
             catch (e) { threw = e instanceof TypeError; }
             threw",
            "var threw = false;
             try { document.createNodeIterator.call(document.createElement('div'), document); }
             catch (e) { threw = e instanceof TypeError; }
             threw",
            "var threw = false;
             try { document.createNodeIterator(5); }
             catch (e) { threw = e instanceof TypeError; }
             threw",
            "var threw = false;
             try { document.createNodeIterator(document, 0xFFFFFFFF, 5); }
             catch (e) { threw = e instanceof TypeError; }
             threw",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        Ok(())
    }
}
