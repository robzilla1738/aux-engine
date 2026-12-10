//! `NodeIterator` inside the interpreter.
//!
//! Spec: WHATWG DOM §6.1 (`NodeIterator`), §6.2 (filtering a node within a
//! traverser), and `Document.createNodeIterator` (WHATWG DOM §4.5). The host
//! owns the tree, so the iterator keeps only the root handle, the reference
//! node handle, the `whatToShow` bitmask, the pointer-before-reference flag, and
//! the filter value. Every traversal step re-reads the live tree through the
//! `parent`/`first_child`/`last_child`/`next_sibling`/`previous_sibling`
//! accessors, which is what the "iterator collection" (the root and its
//! inclusive descendants) requires: a mutation made after creation is observed
//! by the next `nextNode`/`previousNode` step, never a snapshot.
//!
//! The hidden state lives on the wrapper cell: `text` is the root handle,
//! `keys[0]` the reference node handle, `iter_index` the `whatToShow` mask,
//! `primitive_id` carries the pointer-before-reference and active flags, and
//! `promise_result` owns the filter value as a traced edge. Handles are stored
//! as decimal text so the whole `u64` range stays exact, exactly like the
//! node-wrapper cells in [`super::dom`].
//!
//! `NodeFilter`'s constants and `TreeWalker` are a separate interface (WHATWG
//! DOM §6.1.1/§6.4) and are not installed here; a script passes the numeric
//! `whatToShow` mask, and the filter is either a function or an object with an
//! `acceptNode` operation, both of which this module accepts.

use ae_gc::Gc;

use super::exec_run::{fail_gc, write_slot};
use super::{CallMode, Fail, Interp, Val, host};
use crate::cell::{JsCell, KIND_DOM_NODE, KIND_DOM_NODE_ITERATOR};
use crate::native::DOM_NODE_ITERATOR_PROTO_ROOT;
use crate::value;

/// The reference node is immediately after the reference node's position, so
/// the next traversal step re-tests the reference node itself (WHATWG DOM
/// §6.1: `pointerBeforeReferenceNode` starts as `true`).
const FLAG_POINTER_BEFORE_REFERENCE: u32 = 1 << 0;
/// The iterator is running its filter, which rejects re-entrant traversal
/// (WHATWG DOM §6.2 step 1).
const FLAG_ACTIVE: u32 = 1 << 1;

/// `Node.DOCUMENT_NODE` (WHATWG DOM §4.4).
const NODE_TYPE_DOCUMENT: u16 = 9;

/// `FILTER_ACCEPT` (WHATWG DOM §6.2). `FILTER_REJECT` and `FILTER_SKIP` both
/// mean "not accepted" for a `NodeIterator`: unlike `TreeWalker`, it has no
/// subtree-skipping step.
const FILTER_ACCEPT: u32 = 1;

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
        let text = self.scope.get(cell).map_err(fail_gc)?.text.clone();
        text.parse::<u64>()
            .map_err(|_| host("DOM wrapper holds a corrupt handle"))
    }

    /// The traversal slots of a `NodeIterator` receiver: root, reference node,
    /// and the pointer-before-reference flag.
    fn dom_node_iterator_state(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<(u64, u64, bool), Fail<'gc>> {
        let borrowed = self.scope.get(cell).map_err(fail_gc)?;
        let root = borrowed
            .text
            .parse::<u64>()
            .map_err(|_| host("NodeIterator holds a corrupt root handle"))?;
        let reference = match borrowed.keys.first().filter(|text| !text.is_empty()) {
            Some(text) => text
                .parse::<u64>()
                .map_err(|_| host("NodeIterator holds a corrupt reference handle"))?,
            None => root,
        };
        let before = borrowed.primitive_id & FLAG_POINTER_BEFORE_REFERENCE != 0;
        Ok((root, reference, before))
    }

    /// Stores the reference node and pointer-before-reference flag
    /// (WHATWG DOM §6.1 `nextNode`/`previousNode` step 3).
    fn dom_node_iterator_set_state(
        &mut self,
        cell: Gc<'gc, JsCell>,
        reference: u64,
        before: bool,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(cell, |object, _| {
                if object.keys.is_empty() {
                    object.keys.push(String::new());
                }
                if let Some(slot) = object.keys.first_mut() {
                    slot.clear();
                    reference.to_string().clone_into(slot);
                }
                if before {
                    object.primitive_id |= FLAG_POINTER_BEFORE_REFERENCE;
                } else {
                    object.primitive_id &= !FLAG_POINTER_BEFORE_REFERENCE;
                }
            })
            .map_err(fail_gc)
    }

    /// Sets or clears the iterator's active flag (WHATWG DOM §6.1 "active").
    fn dom_node_iterator_set_active(
        &mut self,
        cell: Gc<'gc, JsCell>,
        active: bool,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(cell, |object, _| {
                if active {
                    object.primitive_id |= FLAG_ACTIVE;
                } else {
                    object.primitive_id &= !FLAG_ACTIVE;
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
            .read_field(cell, |object| &object.promise_result.edge)
            .map_err(fail_gc)?
            .map(Val::from_cell))
    }

    /// `whatToShow` for this iterator.
    fn dom_node_iterator_what_to_show(&mut self, cell: Gc<'gc, JsCell>) -> Result<u32, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.iter_index)
    }

    /// The first node following `node` in the iterator collection (tree order,
    /// confined to the root subtree).
    ///
    /// Spec: WHATWG DOM §6.1 step references "the first node following node in
    /// the iterator collection". A node outside the root subtree (for example
    /// one the script removed after creating the iterator) has no following node
    /// because the walk stops when the parent chain leaves the tree or reaches
    /// the root.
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
    /// Spec: WHATWG DOM §6.1 "the first node preceding node in the iterator
    /// collection". The root itself has no preceding node.
    fn dom_node_iterator_preceding(
        &mut self,
        root: u64,
        node: u64,
    ) -> Result<Option<u64>, Fail<'gc>> {
        if node == root {
            return Ok(None);
        }
        if let Some(previous) = self.dom_host_call(|host| host.previous_sibling(node))? {
            let mut deepest = previous;
            while let Some(last) = self.dom_host_call(|host| host.last_child(deepest))? {
                deepest = last;
            }
            return Ok(Some(deepest));
        }
        self.dom_host_call(|host| host.parent(node))
    }

    /// "Filter a node" for this iterator (WHATWG DOM §6.2), answering whether it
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
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id & FLAG_ACTIVE != 0 {
            return Err(self.dom_exception(
                "InvalidStateError",
                "The NodeIterator is already running its filter",
            ));
        }
        let node_type = self.dom_host_call(|host| host.node_type(node))?;
        let bit = match node_type {
            1..=12 => 1u32 << (node_type - 1),
            _ => return Ok(false),
        };
        if self.dom_node_iterator_what_to_show(cell)? & bit == 0 {
            return Ok(false);
        }
        let Some(filter) = self.dom_node_iterator_filter_value(cell)? else {
            return Ok(true);
        };
        self.dom_node_iterator_set_active(cell, true)?;
        let wrapper = self.dom_wrap(node)?;
        let outcome = if self.is_callable(filter)? {
            self.call_value(filter, Val::undef(), &[wrapper], CallMode::Call)
        } else {
            let accept_node = self.get_str(filter, "acceptNode")?;
            self.call_value(accept_node, filter, &[wrapper], CallMode::Call)
        };
        self.dom_node_iterator_set_active(cell, false)?;
        let code = outcome?;
        Ok(value::to_uint32(self.to_number(code)?) == FILTER_ACCEPT)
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
        let filter = if self.is_undefined(filter) || self.is_null(filter) {
            None
        } else if filter.cell.is_none() {
            return Err(self.type_error("parameter 2 is not of type 'NodeFilter'"));
        } else {
            Some(filter)
        };
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_NODE_ITERATOR_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_NODE_ITERATOR);
            cell.proto = token.field(proto);
            cell.text = root.to_string();
            cell.keys.push(root.to_string());
            cell.iter_index = mask;
            cell.primitive_id = FLAG_POINTER_BEFORE_REFERENCE;
            if let Some(filter) = filter {
                write_slot(token, &mut cell.promise_result, filter);
            }
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// `NodeIterator.root`, `[SameObject]` (WHATWG DOM §6.1).
    pub(crate) fn dom_node_iterator_root(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_node_iterator_cell(this)?;
        let (root, _, _) = self.dom_node_iterator_state(cell)?;
        self.dom_wrap(root)
    }

    /// `NodeIterator.referenceNode` (WHATWG DOM §6.1).
    pub(crate) fn dom_node_iterator_reference(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_node_iterator_cell(this)?;
        let (_, reference, _) = self.dom_node_iterator_state(cell)?;
        self.dom_wrap(reference)
    }

    /// `NodeIterator.pointerBeforeReferenceNode` (WHATWG DOM §6.1).
    pub(crate) fn dom_node_iterator_pointer_before(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_node_iterator_cell(this)?;
        let (_, _, before) = self.dom_node_iterator_state(cell)?;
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
        let (root, mut node, mut before) = self.dom_node_iterator_state(cell)?;
        loop {
            if before {
                before = false;
            } else {
                match self.dom_node_iterator_following(root, node)? {
                    Some(next) => node = next,
                    None => return Ok(Val::null()),
                }
            }
            if self.dom_node_iterator_accepts(cell, node)? {
                self.dom_node_iterator_set_state(cell, node, false)?;
                return self.dom_wrap(node);
            }
        }
    }

    /// `NodeIterator.previousNode()` (WHATWG DOM §6.1).
    pub(crate) fn dom_node_iterator_previous(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_node_iterator_cell(this)?;
        let (root, mut node, mut before) = self.dom_node_iterator_state(cell)?;
        loop {
            if before {
                match self.dom_node_iterator_preceding(root, node)? {
                    Some(previous) => node = previous,
                    None => return Ok(Val::null()),
                }
            } else {
                before = true;
            }
            if self.dom_node_iterator_accepts(cell, node)? {
                self.dom_node_iterator_set_state(cell, node, true)?;
                return self.dom_wrap(node);
            }
        }
    }

    /// `NodeIterator.detach()` (WHATWG DOM §6.1): a no-op that still brand-checks
    /// the receiver.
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
    use crate::{DomHost, DomHostError, Realm, VmError, test_config};

    /// The HTML namespace, WHATWG Infra §6.
    const HTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";

    /// One node of the test tree. The iterator tests need node kind, name, and
    /// child/parent edges only, so the rest of the host surface is a no-op.
    #[derive(Debug)]
    struct TestNode {
        kind: u16,
        name: String,
        text: String,
        children: Vec<u64>,
        parent: Option<u64>,
    }

    /// Minimal `DomHost` over a `Vec` of nodes, mirroring the shape of the
    /// `dom_tests` host in `lib.rs` without its attribute and selector surface.
    #[derive(Debug)]
    struct TestDom {
        nodes: Vec<TestNode>,
    }

    impl TestDom {
        fn new() -> Self {
            Self {
                nodes: vec![TestNode {
                    kind: 9,
                    name: "#document".to_owned(),
                    text: String::new(),
                    children: Vec::new(),
                    parent: None,
                }],
            }
        }

        fn any(&self, handle: u64) -> Result<usize, DomHostError> {
            usize::try_from(handle)
                .ok()
                .filter(|index| *index < self.nodes.len())
                .ok_or_else(|| DomHostError::NotFound("no such node".to_owned()))
        }

        fn allocate(&mut self, node: TestNode) -> u64 {
            let handle = u64::try_from(self.nodes.len()).unwrap_or(u64::MAX);
            self.nodes.push(node);
            handle
        }

        fn element(&mut self, name: &str) -> u64 {
            self.allocate(TestNode {
                kind: 1,
                name: name.to_ascii_lowercase(),
                text: String::new(),
                children: Vec::new(),
                parent: None,
            })
        }
    }

    impl DomHost for TestDom {
        fn create_element(&mut self, name: &str) -> Result<u64, DomHostError> {
            Ok(self.element(name))
        }

        fn create_element_ns(
            &mut self,
            _namespace: Option<&str>,
            qualified_name: &str,
        ) -> Result<u64, DomHostError> {
            let local = qualified_name
                .rsplit_once(':')
                .map_or(qualified_name, |(_, local)| local);
            Ok(self.element(local))
        }

        fn create_text(&mut self, data: &str) -> Result<u64, DomHostError> {
            Ok(self.allocate(TestNode {
                kind: 3,
                name: "#text".to_owned(),
                text: data.to_owned(),
                children: Vec::new(),
                parent: None,
            }))
        }

        fn create_document_fragment(&mut self) -> Result<u64, DomHostError> {
            Ok(self.allocate(TestNode {
                kind: 11,
                name: "#document-fragment".to_owned(),
                text: String::new(),
                children: Vec::new(),
                parent: None,
            }))
        }

        fn create_comment(&mut self, data: &str) -> Result<u64, DomHostError> {
            Ok(self.allocate(TestNode {
                kind: 8,
                name: "#comment".to_owned(),
                text: data.to_owned(),
                children: Vec::new(),
                parent: None,
            }))
        }

        fn create_document_type(
            &mut self,
            name: &str,
            _public_id: &str,
            _system_id: &str,
        ) -> Result<u64, DomHostError> {
            Ok(self.allocate(TestNode {
                kind: 10,
                name: name.to_owned(),
                text: String::new(),
                children: Vec::new(),
                parent: None,
            }))
        }

        fn append_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
            let parent_index = self.any(parent)?;
            let child_index = self.any(child)?;
            if let Some(old_parent) = self.nodes[child_index].parent
                && let Ok(old_index) = self.any(old_parent)
            {
                self.nodes[old_index]
                    .children
                    .retain(|sibling| *sibling != child);
            }
            self.nodes[child_index].parent = Some(parent);
            self.nodes[parent_index].children.push(child);
            Ok(())
        }

        fn insert_before(
            &mut self,
            parent: u64,
            node: u64,
            _child: Option<u64>,
        ) -> Result<u64, DomHostError> {
            self.append_child(parent, node)?;
            Ok(node)
        }

        fn replace_child(
            &mut self,
            parent: u64,
            node: u64,
            child: u64,
        ) -> Result<u64, DomHostError> {
            self.remove_child(parent, child)?;
            self.append_child(parent, node)?;
            Ok(child)
        }

        fn clone_node(&mut self, _handle: u64, _deep: bool) -> Result<u64, DomHostError> {
            Err(DomHostError::NotSupported(
                "clone is unused here".to_owned(),
            ))
        }

        fn get_element_by_id(&mut self, _id: &str) -> Result<Option<u64>, DomHostError> {
            Ok(None)
        }

        fn query_selector(
            &mut self,
            _scope: u64,
            _selector: &str,
        ) -> Result<Option<u64>, DomHostError> {
            Ok(None)
        }

        fn query_selector_all(
            &mut self,
            _scope: u64,
            _selector: &str,
        ) -> Result<Vec<u64>, DomHostError> {
            Ok(Vec::new())
        }

        fn matches_selector(
            &mut self,
            _element: u64,
            _selector: &str,
        ) -> Result<bool, DomHostError> {
            Ok(false)
        }

        fn closest(&mut self, _element: u64, _selector: &str) -> Result<Option<u64>, DomHostError> {
            Ok(None)
        }

        fn get_elements_by_tag_name(
            &mut self,
            _scope: u64,
            _name: &str,
        ) -> Result<Vec<u64>, DomHostError> {
            Ok(Vec::new())
        }

        fn get_elements_by_class_name(
            &mut self,
            _scope: u64,
            _names: &str,
        ) -> Result<Vec<u64>, DomHostError> {
            Ok(Vec::new())
        }

        fn set_attribute(
            &mut self,
            _handle: u64,
            _name: &str,
            _value: &str,
        ) -> Result<(), DomHostError> {
            Ok(())
        }

        fn set_attribute_ns(
            &mut self,
            _handle: u64,
            _namespace: Option<&str>,
            _qualified_name: &str,
            _value: &str,
        ) -> Result<(), DomHostError> {
            Ok(())
        }

        fn create_attribute_ns(
            &mut self,
            _namespace: Option<&str>,
            _qualified_name: &str,
            _value: &str,
        ) -> Result<crate::AttributeValue, DomHostError> {
            Err(DomHostError::NotSupported(
                "attributes are unused here".to_owned(),
            ))
        }

        fn get_attribute(
            &mut self,
            _handle: u64,
            _name: &str,
        ) -> Result<Option<String>, DomHostError> {
            Ok(None)
        }

        fn get_attribute_ns(
            &mut self,
            _handle: u64,
            _namespace: Option<&str>,
            _local_name: &str,
        ) -> Result<Option<String>, DomHostError> {
            Ok(None)
        }

        fn remove_attribute_ns(
            &mut self,
            _handle: u64,
            _namespace: Option<&str>,
            _local_name: &str,
        ) -> Result<(), DomHostError> {
            Ok(())
        }

        fn remove_attribute(&mut self, _handle: u64, _name: &str) -> Result<(), DomHostError> {
            Ok(())
        }

        fn attribute_names(&mut self, _handle: u64) -> Result<Vec<String>, DomHostError> {
            Ok(Vec::new())
        }

        fn attribute_names_ns(
            &mut self,
            _handle: u64,
        ) -> Result<Vec<crate::AttributeName>, DomHostError> {
            Ok(Vec::new())
        }

        fn local_name(&mut self, handle: u64) -> Result<String, DomHostError> {
            let index = self.any(handle)?;
            Ok(self.nodes[index].name.clone())
        }

        fn namespace_uri(&mut self, handle: u64) -> Result<Option<String>, DomHostError> {
            let index = self.any(handle)?;
            Ok((self.nodes[index].kind == 1).then_some(HTML_NAMESPACE.to_owned()))
        }

        fn inner_html(&mut self, _handle: u64) -> Result<String, DomHostError> {
            Ok(String::new())
        }

        fn set_inner_html(&mut self, _handle: u64, _html: &str) -> Result<(), DomHostError> {
            Ok(())
        }

        fn outer_html(&mut self, _handle: u64) -> Result<String, DomHostError> {
            Ok(String::new())
        }

        fn text_content(&mut self, handle: u64) -> Result<String, DomHostError> {
            let index = self.any(handle)?;
            Ok(self.nodes[index].text.clone())
        }

        fn set_text_content(&mut self, handle: u64, text: &str) -> Result<(), DomHostError> {
            let index = self.any(handle)?;
            text.clone_into(&mut self.nodes[index].text);
            Ok(())
        }

        fn remove_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
            let parent_index = self.any(parent)?;
            let child_index = self.any(child)?;
            self.nodes[parent_index]
                .children
                .retain(|sibling| *sibling != child);
            self.nodes[child_index].parent = None;
            Ok(())
        }

        fn node_type(&mut self, handle: u64) -> Result<u16, DomHostError> {
            let index = self.any(handle)?;
            Ok(self.nodes[index].kind)
        }

        fn node_name(&mut self, handle: u64) -> Result<String, DomHostError> {
            let index = self.any(handle)?;
            let node = &self.nodes[index];
            if node.kind == 1 {
                Ok(node.name.to_ascii_uppercase())
            } else {
                Ok(node.name.clone())
            }
        }

        fn handle_of_document(&mut self) -> u64 {
            0
        }

        fn parent(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
            let index = self.any(handle)?;
            Ok(self.nodes[index].parent)
        }

        fn child_nodes(&mut self, handle: u64) -> Result<Vec<u64>, DomHostError> {
            let index = self.any(handle)?;
            Ok(self.nodes[index].children.clone())
        }

        fn first_child(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
            let index = self.any(handle)?;
            Ok(self.nodes[index].children.first().copied())
        }

        fn next_sibling(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
            let index = self.any(handle)?;
            let Some(parent) = self.nodes[index].parent else {
                return Ok(None);
            };
            let parent_index = self.any(parent)?;
            let siblings = &self.nodes[parent_index].children;
            let position = siblings.iter().position(|sibling| *sibling == handle);
            Ok(position.and_then(|position| siblings.get(position + 1).copied()))
        }
        // This fake tree keeps no live-range registry, and no `NodeIterator`
        // test touches `Range`, so every `DomHost` range member reports
        // `NotSupported`. Production hosts implement the real algorithms.
        fn create_range(&mut self, _document: u64) -> Result<u64, DomHostError> {
            range_unsupported()
        }

        fn range_release(&mut self, _range: u64) -> Result<(), DomHostError> {
            range_unsupported()
        }

        fn range_start_container(&mut self, _range: u64) -> Result<u64, DomHostError> {
            range_unsupported()
        }

        fn range_start_offset(&mut self, _range: u64) -> Result<u32, DomHostError> {
            range_unsupported()
        }

        fn range_end_container(&mut self, _range: u64) -> Result<u64, DomHostError> {
            range_unsupported()
        }

        fn range_end_offset(&mut self, _range: u64) -> Result<u32, DomHostError> {
            range_unsupported()
        }

        fn range_collapsed(&mut self, _range: u64) -> Result<bool, DomHostError> {
            range_unsupported()
        }

        fn range_common_ancestor(&mut self, _range: u64) -> Result<u64, DomHostError> {
            range_unsupported()
        }

        fn range_set_start(
            &mut self,
            _range: u64,
            _node: u64,
            _offset: u32,
        ) -> Result<(), DomHostError> {
            range_unsupported()
        }

        fn range_set_end(
            &mut self,
            _range: u64,
            _node: u64,
            _offset: u32,
        ) -> Result<(), DomHostError> {
            range_unsupported()
        }

        fn range_set_start_before(&mut self, _range: u64, _node: u64) -> Result<(), DomHostError> {
            range_unsupported()
        }

        fn range_set_start_after(&mut self, _range: u64, _node: u64) -> Result<(), DomHostError> {
            range_unsupported()
        }

        fn range_set_end_before(&mut self, _range: u64, _node: u64) -> Result<(), DomHostError> {
            range_unsupported()
        }

        fn range_set_end_after(&mut self, _range: u64, _node: u64) -> Result<(), DomHostError> {
            range_unsupported()
        }

        fn range_collapse(&mut self, _range: u64, _to_start: bool) -> Result<(), DomHostError> {
            range_unsupported()
        }

        fn range_select_node(&mut self, _range: u64, _node: u64) -> Result<(), DomHostError> {
            range_unsupported()
        }

        fn range_select_node_contents(
            &mut self,
            _range: u64,
            _node: u64,
        ) -> Result<(), DomHostError> {
            range_unsupported()
        }

        fn range_compare_point(
            &mut self,
            _range: u64,
            _node: u64,
            _offset: u32,
        ) -> Result<i8, DomHostError> {
            range_unsupported()
        }

        fn range_compare_boundary_points(
            &mut self,
            _range: u64,
            _how: u16,
            _source: u64,
        ) -> Result<i8, DomHostError> {
            range_unsupported()
        }

        fn range_clone_contents(&mut self, _range: u64) -> Result<u64, DomHostError> {
            range_unsupported()
        }

        fn range_delete_contents(&mut self, _range: u64) -> Result<(), DomHostError> {
            range_unsupported()
        }

        fn range_extract_contents(&mut self, _range: u64) -> Result<u64, DomHostError> {
            range_unsupported()
        }

        fn range_insert_node(&mut self, _range: u64, _node: u64) -> Result<(), DomHostError> {
            range_unsupported()
        }

        fn range_surround_contents(
            &mut self,
            _range: u64,
            _new_parent: u64,
        ) -> Result<(), DomHostError> {
            range_unsupported()
        }

        fn range_to_string(&mut self, _range: u64) -> Result<String, DomHostError> {
            range_unsupported()
        }

        fn range_is_point_in_range(
            &mut self,
            _range: u64,
            _node: u64,
            _offset: u32,
        ) -> Result<bool, DomHostError> {
            range_unsupported()
        }

        fn range_intersects_node(&mut self, _range: u64, _node: u64) -> Result<bool, DomHostError> {
            range_unsupported()
        }

        fn range_clone(&mut self, _range: u64) -> Result<u64, DomHostError> {
            range_unsupported()
        }

        fn range_detach(&mut self, _range: u64) -> Result<(), DomHostError> {
            range_unsupported()
        }
    }

    /// The shared `NotSupported` answer of this fake host's range members.
    fn range_unsupported<T>() -> Result<T, DomHostError> {
        Err(DomHostError::NotSupported("no live ranges".to_owned()))
    }

    fn realm() -> Result<Realm, VmError> {
        Realm::with_config(test_config())
    }

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    /// A DOM realm with `html > body > div > (span > 't', 'tail')`.
    fn tree_realm() -> Result<Realm, VmError> {
        let mut realm = realm()?;
        realm.install_dom(Box::new(TestDom::new()))?;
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
        // §6.1 nextNode step 2.1), so the reference is the last visited node.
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
        // WHATWG DOM §6.2 step 3: the `1 << (nodeType - 1)` bit gates filtering.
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
        Ok(())
    }

    #[test]
    fn filter_function_and_object_control_acceptance() -> Result<(), VmError> {
        // WHATWG DOM §6.2 steps 4-8: FILTER_ACCEPT (1) accepts; FILTER_REJECT (2)
        // and FILTER_SKIP (3) both skip a NodeIterator node.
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
        // WHATWG DOM §6.2 step 1: an iterator running its filter rejects
        // re-entrant traversal, and the flag clears when the throw unwinds.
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
