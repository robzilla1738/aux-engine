//! Host-backed DOM wrappers inside the interpreter.
//!
//! Spec: WHATWG DOM §4 (nodes), §4.4 (`Node`), §4.5 (`Document`), §4.6
//! (`Element`), §4.12 (`DocumentFragment`), §4.13 (`DocumentType`), §4.14
//! (`Comment`), §2.9 (events) and WHATWG HTML §7.3 (`Window.document`). The VM
//! owns object capability, receiver branding, wrapper identity, and error
//! translation; the embedder-owned [`DomHost`] owns the tree.
//!
//! Every wrapper is a [`KIND_DOM_NODE`] cell whose `text` holds the host handle
//! as decimal. That is GC-safe (an owned string, no heap edge) and exact for the
//! whole `u64` range, unlike `number`, whose 53-bit mantissa would round handles
//! above `2^53`. A script cannot write the handle: the field is not a property.
//! Wrappers are cached in a hidden rooted object keyed by handle, so a handle
//! keeps one JavaScript identity for the life of the realm. The cache is a
//! strong reference, so a wrapper outlives its node after removal.
//!
//! `childNodes` returns a fresh array snapshot on every read. It is not live.
//! `children` is the same kind of snapshot, filtered to elements. `attributes` is a
//! snapshot of plain `{ name, value }` objects rather than a live `NamedNodeMap` of
//! `Attr` wrappers (WHATWG DOM §4.9 is a later lane); `innerHTML`/`outerHTML` are host
//! parse/serialize services. Selector queries
//! (`querySelector`, `querySelectorAll`, `getElementsBy*`, `matches`, `closest`) are host
//! services: the VM checks the receiver and converts the selector, the host parses and
//! matches. Event dispatch lives in [`super::dom_event`]; layout is
//! outside this lane. `DocumentType` is reachable only from `Document.doctype`; its
//! `before`/`after`/`replaceWith` ChildNode members are not installed, and
//! `remove` comes from [`Node.prototype`] like every other wrapper.

use ae_gc::Gc;

use super::exec_run::fail_gc;
use super::{Fail, Interp, PKey, Val, host};
use crate::cell::{JsCell, KIND_DOM_NODE};
use crate::native::{
    DOM_CACHE_ROOT, DOM_COMMENT_PROTO_ROOT, DOM_DOCTYPE_PROTO_ROOT, DOM_DOCUMENT_PROTO_ROOT,
    DOM_ELEMENT_PROTO_ROOT, DOM_FRAGMENT_PROTO_ROOT, DOM_NODE_PROTO_ROOT, DOM_TEXT_PROTO_ROOT,
};
use crate::{DomHost, DomHostError};

const NODE_TYPE_ELEMENT: u16 = 1;
const NODE_TYPE_TEXT: u16 = 3;
const NODE_TYPE_COMMENT: u16 = 8;
const NODE_TYPE_DOCUMENT: u16 = 9;
const NODE_TYPE_DOCUMENT_TYPE: u16 = 10;
const NODE_TYPE_FRAGMENT: u16 = 11;

/// The HTML namespace, WHATWG Infra §6.
const HTML_NAMESPACE_URI: &str = "http://www.w3.org/1999/xhtml";
/// The SVG namespace, WHATWG Infra §6. `Document.title` has a special case for an
/// SVG `svg` document element (WHATWG HTML, `Document.title`).
const SVG_NAMESPACE_URI: &str = "http://www.w3.org/2000/svg";

impl<'gc> Interp<'gc> {
    /// Wraps `handle`, returning the cached wrapper when one already exists.
    pub(crate) fn dom_wrap(&mut self, handle: u64) -> Result<Val<'gc>, Fail<'gc>> {
        let cache_cell = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("n{handle}");
        let cached = self.get_str(Val::from_cell(cache_cell), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        let proto_root = match node_type {
            NODE_TYPE_ELEMENT => DOM_ELEMENT_PROTO_ROOT,
            NODE_TYPE_TEXT => DOM_TEXT_PROTO_ROOT,
            NODE_TYPE_COMMENT => DOM_COMMENT_PROTO_ROOT,
            NODE_TYPE_DOCUMENT => DOM_DOCUMENT_PROTO_ROOT,
            NODE_TYPE_DOCUMENT_TYPE => DOM_DOCTYPE_PROTO_ROOT,
            NODE_TYPE_FRAGMENT => DOM_FRAGMENT_PROTO_ROOT,
            _ => DOM_NODE_PROTO_ROOT,
        };
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(proto_root)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_NODE);
            cell.proto = token.field(proto);
            cell.text = handle.to_string();
            cell
        })?;
        let value = Val::from_cell(cell);
        self.def_val(cache_cell, &PKey::Str(key), value, true, false, false)?;
        Ok(value)
    }

    fn dom_cell_handle(&mut self, cell: Gc<'gc, JsCell>) -> Result<u64, Fail<'gc>> {
        let text = self.scope.get(cell).map_err(fail_gc)?.text.clone();
        text.parse::<u64>()
            .map_err(|_| host("DOM wrapper holds a corrupt handle"))
    }

    /// The receiver's handle, with the Web IDL brand check.
    pub(crate) fn dom_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_NODE {
            return Err(self.type_error("Illegal invocation"));
        }
        self.dom_cell_handle(cell)
    }

    /// A `Node` argument, with the Web IDL typed-argument message.
    fn dom_node_argument(&mut self, value: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Err(self.type_error("parameter is not of type 'Node'"));
        };
        if self.kind(cell)? != KIND_DOM_NODE {
            return Err(self.type_error("parameter is not of type 'Node'"));
        }
        self.dom_cell_handle(cell)
    }

    /// A `Node?` argument: `null`/`undefined` is `None`, anything else must
    /// still be a branded wrapper.
    fn dom_nullable_node_argument(&mut self, value: Val<'gc>) -> Result<Option<u64>, Fail<'gc>> {
        if self.is_null(value) || self.is_undefined(value) {
            return Ok(None);
        }
        self.dom_node_argument(value).map(Some)
    }

    /// Converts one `(Node or DOMString)` argument: a wrapper is its handle,
    /// anything else is stringified into a new `Text` node.
    ///
    /// Spec: WHATWG DOM §4.4, converting nodes into a node, and the
    /// `ParentNode`/`ChildNode` union conversions in §4.2.3.
    fn dom_node_or_text(&mut self, value: Val<'gc>) -> Result<u64, Fail<'gc>> {
        if let Some(cell) = value.cell
            && self.kind(cell)? == KIND_DOM_NODE
        {
            return self.dom_cell_handle(cell);
        }
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.create_text(&text))
    }

    /// Builds the throwaway `DocumentFragment` that `append`/`prepend`/
    /// `replaceChildren` convert their arguments into.
    ///
    /// Spec: WHATWG DOM §4.4, converting nodes into a node. Moving the nodes
    /// into the fragment first also fixes the insertion point when one of the
    /// arguments is the current first child.
    fn dom_build_fragment(&mut self, args: &[Val<'gc>]) -> Result<u64, Fail<'gc>> {
        let fragment = self.dom_host_call(|host| host.create_document_fragment())?;
        for value in args {
            let node = self.dom_node_or_text(*value)?;
            self.dom_host_call(|host| host.append_child(fragment, node))?;
        }
        Ok(fragment)
    }

    /// Converts an absent or explicitly `undefined` Web IDL optional string to
    /// its default; any other value goes through `ToString`.
    fn dom_optional_string(&mut self, value: Val<'gc>) -> Result<String, Fail<'gc>> {
        if self.is_undefined(value) {
            return Ok(String::new());
        }
        self.to_string(value)
    }

    /// The receiver's handle, requiring the document node brand.
    fn dom_document_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_TYPE_DOCUMENT {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    pub(crate) fn dom_create_element(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        let name = self.to_string(name)?;
        let handle = self.dom_host_call(|host| host.create_element(&name))?;
        self.dom_wrap(handle)
    }

    pub(crate) fn dom_create_text(
        &mut self,
        this: Val<'gc>,
        data: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        let data = self.to_string(data)?;
        let handle = self.dom_host_call(|host| host.create_text(&data))?;
        self.dom_wrap(handle)
    }

    pub(crate) fn dom_create_document_fragment(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        let handle = self.dom_host_call(|host| host.create_document_fragment())?;
        self.dom_wrap(handle)
    }

    pub(crate) fn dom_create_comment(
        &mut self,
        this: Val<'gc>,
        data: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        let data = self.to_string(data)?;
        let handle = self.dom_host_call(|host| host.create_comment(&data))?;
        self.dom_wrap(handle)
    }

    pub(crate) fn dom_create_document_type(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        public_id: Val<'gc>,
        system_id: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        let name = self.to_string(name)?;
        let public_id = self.dom_optional_string(public_id)?;
        let system_id = self.dom_optional_string(system_id)?;
        let handle =
            self.dom_host_call(|host| host.create_document_type(&name, &public_id, &system_id))?;
        self.dom_wrap(handle)
    }

    pub(crate) fn dom_doctype(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        match self.dom_host_call(|host| host.doctype())? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_get_element_by_id(
        &mut self,
        this: Val<'gc>,
        id: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        let id = self.to_string(id)?;
        match self.dom_host_call(|host| host.get_element_by_id(&id))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    /// The receiver's handle, requiring the element node brand.
    fn dom_element_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_TYPE_ELEMENT {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// The receiver's handle for `ParentNode` query methods.
    ///
    /// Spec: WHATWG DOM §4.2.6 — `querySelector`/`querySelectorAll` are on `ParentNode`,
    /// so a Document, Element, or DocumentFragment receiver is valid and a Text, Comment,
    /// or DocumentType receiver is not.
    fn dom_parent_node_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if !matches!(
            node_type,
            NODE_TYPE_ELEMENT | NODE_TYPE_DOCUMENT | NODE_TYPE_FRAGMENT
        ) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// The receiver's handle for `Document`/`Element` members that exclude fragments
    /// (`getElementsByTagName`, `getElementsByClassName`, WHATWG DOM §4.2.6).
    fn dom_document_or_element_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if !matches!(node_type, NODE_TYPE_ELEMENT | NODE_TYPE_DOCUMENT) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// A fresh array wrapping each handle, reusing cached wrappers for identity stability.
    fn dom_wrap_all(&mut self, handles: &[u64]) -> Result<Val<'gc>, Fail<'gc>> {
        let array = self.new_array()?;
        for (index, handle) in handles.iter().enumerate() {
            let wrapper = self.dom_wrap(*handle)?;
            self.set_str(array, &index.to_string(), wrapper, false)?;
        }
        Ok(array)
    }

    pub(crate) fn dom_query_selector(
        &mut self,
        this: Val<'gc>,
        selector: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_parent_node_handle(this)?;
        let selector = self.to_string(selector)?;
        match self.dom_host_call(|host| host.query_selector(scope, &selector))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_query_selector_all(
        &mut self,
        this: Val<'gc>,
        selector: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_parent_node_handle(this)?;
        let selector = self.to_string(selector)?;
        let found = self.dom_host_call(|host| host.query_selector_all(scope, &selector))?;
        self.dom_wrap_all(&found)
    }

    pub(crate) fn dom_matches(
        &mut self,
        this: Val<'gc>,
        selector: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let selector = self.to_string(selector)?;
        let matched = self.dom_host_call(|host| host.matches_selector(element, &selector))?;
        Ok(Val::bool(matched))
    }

    pub(crate) fn dom_closest(
        &mut self,
        this: Val<'gc>,
        selector: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let selector = self.to_string(selector)?;
        match self.dom_host_call(|host| host.closest(element, &selector))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_get_elements_by_tag_name(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_document_or_element_handle(this)?;
        let name = self.to_string(name)?;
        let found = self.dom_host_call(|host| host.get_elements_by_tag_name(scope, &name))?;
        self.dom_wrap_all(&found)
    }

    pub(crate) fn dom_get_elements_by_class_name(
        &mut self,
        this: Val<'gc>,
        names: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_document_or_element_handle(this)?;
        let names = self.to_string(names)?;
        let found = self.dom_host_call(|host| host.get_elements_by_class_name(scope, &names))?;
        self.dom_wrap_all(&found)
    }

    pub(crate) fn dom_get_element_by_id_in(
        &mut self,
        this: Val<'gc>,
        id: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_element_handle(this)?;
        let id = self.to_string(id)?;
        match self.dom_host_call(|host| host.get_element_by_id_in(scope, &id))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_append_child(
        &mut self,
        this: Val<'gc>,
        child: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parent = self.dom_handle(this)?;
        let child = self.dom_node_argument(child)?;
        self.dom_host_call(|host| host.append_child(parent, child))?;
        self.dom_wrap(child)
    }

    pub(crate) fn dom_remove_child(
        &mut self,
        this: Val<'gc>,
        child: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parent = self.dom_handle(this)?;
        let child = self.dom_node_argument(child)?;
        self.dom_host_call(|host| host.remove_child(parent, child))?;
        self.dom_wrap(child)
    }

    pub(crate) fn dom_insert_before(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        child: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parent = self.dom_handle(this)?;
        let node = self.dom_node_argument(node)?;
        let child = self.dom_nullable_node_argument(child)?;
        let inserted = self.dom_host_call(|host| host.insert_before(parent, node, child))?;
        self.dom_wrap(inserted)
    }

    pub(crate) fn dom_replace_child(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        child: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parent = self.dom_handle(this)?;
        let node = self.dom_node_argument(node)?;
        let child = self.dom_node_argument(child)?;
        let replaced = self.dom_host_call(|host| host.replace_child(parent, node, child))?;
        self.dom_wrap(replaced)
    }

    pub(crate) fn dom_clone_node(
        &mut self,
        this: Val<'gc>,
        deep: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let deep = self.to_boolean(deep)?;
        let clone = self.dom_host_call(|host| host.clone_node(handle, deep))?;
        self.dom_wrap(clone)
    }

    pub(crate) fn dom_contains(
        &mut self,
        this: Val<'gc>,
        other: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let Some(other) = self.dom_nullable_node_argument(other)? else {
            return Ok(Val::bool(false));
        };
        let contains = self.dom_host_call(|host| host.contains(handle, other))?;
        Ok(Val::bool(contains))
    }

    pub(crate) fn dom_remove(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if let Some(parent) = self.dom_host_call(|host| host.parent(handle))? {
            self.dom_host_call(|host| host.remove_child(parent, handle))?;
        }
        Ok(Val::undef())
    }

    pub(crate) fn dom_has_child_nodes(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let has_children = self
            .dom_host_call(|host| host.first_child(handle))?
            .is_some();
        Ok(Val::bool(has_children))
    }

    pub(crate) fn dom_append(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parent = self.dom_handle(this)?;
        let fragment = self.dom_build_fragment(args)?;
        self.dom_host_call(|host| host.append_child(parent, fragment))?;
        Ok(Val::undef())
    }

    pub(crate) fn dom_prepend(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parent = self.dom_handle(this)?;
        let fragment = self.dom_build_fragment(args)?;
        let first = self.dom_host_call(|host| host.first_child(parent))?;
        self.dom_host_call(|host| host.insert_before(parent, fragment, first))?;
        Ok(Val::undef())
    }

    pub(crate) fn dom_replace_children(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parent = self.dom_handle(this)?;
        let fragment = self.dom_build_fragment(args)?;
        for child in self.dom_host_call(|host| host.child_nodes(parent))? {
            self.dom_host_call(|host| host.remove_child(parent, child))?;
        }
        self.dom_host_call(|host| host.append_child(parent, fragment))?;
        Ok(Val::undef())
    }

    pub(crate) fn dom_set_attribute(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let name = self.to_string(name)?;
        let value = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute(handle, &name, &value))?;
        Ok(Val::undef())
    }

    pub(crate) fn dom_get_attribute(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let name = self.to_string(name)?;
        match self.dom_host_call(|host| host.get_attribute(handle, &name))? {
            Some(value) => self.new_string(&value),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_id(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        // `Element.id` reflects an absent attribute as the empty string.
        match self.dom_host_call(|host| host.get_attribute(handle, "id"))? {
            Some(value) => self.new_string(&value),
            None => self.new_string(""),
        }
    }

    pub(crate) fn dom_set_id(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute(handle, "id", &text))?;
        Ok(Val::undef())
    }

    pub(crate) fn dom_text_content(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if matches!(node_type, NODE_TYPE_DOCUMENT | NODE_TYPE_DOCUMENT_TYPE) {
            // WHATWG DOM §4.4: the Document and DocumentType getters return null.
            return Ok(Val::null());
        }
        let text = self.dom_host_call(|host| host.text_content(handle))?;
        self.new_string(&text)
    }

    pub(crate) fn dom_set_text_content(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if matches!(node_type, NODE_TYPE_DOCUMENT | NODE_TYPE_DOCUMENT_TYPE) {
            // WHATWG DOM §4.4: the Document and DocumentType setters do nothing.
            return Ok(Val::undef());
        }
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.set_text_content(handle, &text))?;
        Ok(Val::undef())
    }

    pub(crate) fn dom_node_type(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        Ok(Val::number(f64::from(node_type)))
    }

    /// `Element.innerHTML` getter.
    ///
    /// Spec: WHATWG DOM §4.6, `Element.innerHTML`; WHATWG HTML §13.3
    /// (serializing HTML fragments). The host parses and serializes; the VM
    /// enforces the element brand.
    pub(crate) fn dom_inner_html(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let html = self.dom_host_call(|host| host.inner_html(element))?;
        self.new_string(&html)
    }

    /// `Element.innerHTML` setter.
    ///
    /// Spec: WHATWG DOM §4.6, `Element.innerHTML` setter. Reflection-only markup
    /// is not executable here: no handler attributes are compiled, so the setter
    /// only mutates the tree.
    pub(crate) fn dom_set_inner_html(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let html = self.to_string(value)?;
        self.dom_host_call(|host| host.set_inner_html(element, &html))?;
        Ok(Val::undef())
    }

    /// `Element.outerHTML` getter.
    ///
    /// Spec: WHATWG DOM §4.6; WHATWG HTML §13.3. The setter is not installed:
    /// WHATWG DOM §4.6's setter requires replacing the receiver with a parsed
    /// sibling list in the parent's context, which needs a parse-into-parent host
    /// service this lane does not have. The property is therefore read-only, and
    /// an assignment is a silent no-op in sloppy mode like any accessor without a
    /// setter.
    pub(crate) fn dom_outer_html(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let html = self.dom_host_call(|host| host.outer_html(element))?;
        self.new_string(&html)
    }

    /// `Element.tagName`.
    ///
    /// Spec: WHATWG DOM §4.6: the qualified name, ASCII-uppercased for HTML.
    pub(crate) fn dom_tag_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let name = self.dom_host_call(|host| host.tag_name(element))?;
        self.new_string(&name)
    }

    /// `Node.localName`, WHATWG DOM §4.4: the local name for an element and
    /// `null` for every other node kind.
    pub(crate) fn dom_local_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_TYPE_ELEMENT {
            return Ok(Val::null());
        }
        let name = self.dom_host_call(|host| host.local_name(handle))?;
        self.new_string(&name)
    }

    /// `Node.namespaceURI`, WHATWG DOM §4.4; `null` for a non-element (and for
    /// an element in the null namespace).
    pub(crate) fn dom_namespace_uri(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_TYPE_ELEMENT {
            return Ok(Val::null());
        }
        match self.dom_host_call(|host| host.namespace_uri(handle))? {
            Some(uri) => self.new_string(&uri),
            None => Ok(Val::null()),
        }
    }

    /// `Node.prefix`, WHATWG DOM §4.4: `null` unless the node was created with a
    /// namespace prefix, which this tree never stores.
    pub(crate) fn dom_prefix(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.prefix(handle))? {
            Some(prefix) => self.new_string(&prefix),
            None => Ok(Val::null()),
        }
    }

    /// `Node.ownerDocument`, WHATWG DOM §4.4. A document reports `null`; every
    /// other node reports its document, and the wrapper cache keeps identity.
    pub(crate) fn dom_owner_document(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? == NODE_TYPE_DOCUMENT {
            return Ok(Val::null());
        }
        let document = self.dom_host_call(|host| host.owner_document(handle))?;
        self.dom_wrap(document)
    }

    /// `Element.className` getter, WHATWG DOM §4.6: reflects the `class`
    /// attribute, absent meaning the empty string.
    pub(crate) fn dom_class_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let name = self.dom_host_call(|host| host.class_name(element))?;
        self.new_string(&name)
    }

    /// `Element.className` setter, WHATWG DOM §4.6.
    pub(crate) fn dom_set_class_name(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let name = self.to_string(value)?;
        self.dom_host_call(|host| host.set_class_name(element, &name))?;
        Ok(Val::undef())
    }

    /// `Element.attributes`, WHATWG DOM §4.6.
    ///
    /// This tier returns a fresh array snapshot of plain `{ name, value }`
    /// objects (with the array's own `length`), not a live `NamedNodeMap` of
    /// `Attr` nodes: `Attr` wrappers, `attributes.item(index)`, and
    /// `setAttributeNode` are outside this lane. Each read reflects the tree at
    /// that moment, so `arr.length` and the entries are a snapshot the way
    /// `childNodes` is (WHATWG DOM §4.4).
    pub(crate) fn dom_attributes(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let names = self.dom_host_call(|host| host.attribute_names(element))?;
        let array = self.new_array()?;
        for (index, name) in names.iter().enumerate() {
            let value = self
                .dom_host_call(|host| host.get_attribute(element, name))?
                .unwrap_or_default();
            let attr = self.new_object()?;
            let name_value = self.new_string(name)?;
            let attr_value = self.new_string(&value)?;
            self.set_str(attr, "name", name_value, false)?;
            self.set_str(attr, "value", attr_value, false)?;
            self.set_str(array, &index.to_string(), attr, false)?;
        }
        Ok(array)
    }

    /// `Element.hasAttribute(name)`, WHATWG DOM §4.6.
    pub(crate) fn dom_has_attribute(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let name = self.to_string(name)?;
        let present = self
            .dom_host_call(|host| host.get_attribute(element, &name))?
            .is_some();
        Ok(Val::bool(present))
    }

    /// `Element.removeAttribute(name)`, WHATWG DOM §4.6.
    pub(crate) fn dom_remove_attribute(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let name = self.to_string(name)?;
        self.dom_host_call(|host| host.remove_attribute(element, &name))?;
        Ok(Val::undef())
    }

    /// `Element.getAttributeNames()`, WHATWG DOM §4.6: insertion order.
    pub(crate) fn dom_get_attribute_names(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let names = self.dom_host_call(|host| host.attribute_names(element))?;
        let array = self.new_array()?;
        for (index, name) in names.iter().enumerate() {
            let value = self.new_string(name)?;
            self.set_str(array, &index.to_string(), value, false)?;
        }
        Ok(array)
    }

    /// `Element.toggleAttribute(name, force)`, WHATWG DOM §4.6.
    ///
    /// `force` absent is the three-state `boolean?`: `undefined`/missing toggles,
    /// an explicit boolean forces add (`true`) or remove (`false`). Presence is
    /// read before any mutation, and the name is converted and validated through
    /// the host before the result is computed, so an invalid name throws even
    /// when nothing would change.
    pub(crate) fn dom_toggle_attribute(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        force: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let name = self.to_string(name)?;
        let force = if self.is_undefined(force) {
            None
        } else {
            Some(self.to_boolean(force)?)
        };
        let present = self
            .dom_host_call(|host| host.get_attribute(element, &name))?
            .is_some();
        let result = match force {
            Some(true) if present => true,
            Some(true) => {
                self.dom_host_call(|host| host.set_attribute(element, &name, ""))?;
                true
            }
            Some(false) if present => {
                self.dom_host_call(|host| host.remove_attribute(element, &name))?;
                false
            }
            Some(false) => false,
            None if present => {
                self.dom_host_call(|host| host.remove_attribute(element, &name))?;
                false
            }
            None => {
                self.dom_host_call(|host| host.set_attribute(element, &name, ""))?;
                true
            }
        };
        Ok(Val::bool(result))
    }

    /// `Node.nodeValue` getter, WHATWG DOM §4.4: character data, or `null`.
    pub(crate) fn dom_node_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.node_value(handle))? {
            Some(data) => self.new_string(&data),
            None => Ok(Val::null()),
        }
    }

    /// `Node.nodeValue` setter, WHATWG DOM §4.4.
    ///
    /// Spec: "On setting, if the given value is null, act as if it was the empty
    /// string instead." A `Text` or `Comment` receiver replaces its data;
    /// element, document, fragment, and doctype receivers ignore the assignment.
    pub(crate) fn dom_set_node_value(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let text = if self.is_null(value) {
            String::new()
        } else {
            self.to_string(value)?
        };
        self.dom_host_call(|host| host.set_node_value(handle, &text))?;
        Ok(Val::undef())
    }

    /// `Document.title` getter, WHATWG HTML (`Document.title`).
    ///
    /// Spec: an SVG `svg` document element reports its descendant text; a
    /// non-HTML document element reports the empty string; otherwise the child
    /// text content of the first `title` element in the document element's
    /// subtree in tree order, or the empty string when there is none. The spec
    /// prefers a title that is a child of `head` and falls back to tree order;
    /// the two differ only when a `title` inside `body` precedes the head's, and
    /// this implementation takes the tree-order answer.
    pub(crate) fn dom_title(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        let Some(root) = self.dom_host_call(|host| host.document_element())? else {
            return self.new_string("");
        };
        let namespace = self.dom_host_call(|host| host.namespace_uri(root))?;
        if namespace.as_deref() == Some(SVG_NAMESPACE_URI)
            && self.dom_host_call(|host| host.local_name(root))? == "svg"
        {
            let text = self.dom_host_call(|host| host.text_content(root))?;
            return self.new_string(&text);
        }
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
            return self.new_string("");
        }
        match self.dom_title_element(root)? {
            Some(title) => {
                let text = self.dom_host_call(|host| host.text_content(title))?;
                self.new_string(&text)
            }
            None => self.new_string(""),
        }
    }

    /// `Document.title` setter, WHATWG HTML (`Document.title`).
    ///
    /// Spec: an SVG `svg` document element has its children replaced by one text
    /// node carrying the value; a `null` or non-HTML document element makes the
    /// assignment a no-op; otherwise the first `title` element in tree order is
    /// replaced, and when none exists a `head` (created only if absent) receives
    /// a new `title`.
    pub(crate) fn dom_set_title(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        let text = self.to_string(value)?;
        let Some(root) = self.dom_host_call(|host| host.document_element())? else {
            return Ok(Val::undef());
        };
        let namespace = self.dom_host_call(|host| host.namespace_uri(root))?;
        if namespace.as_deref() == Some(SVG_NAMESPACE_URI)
            && self.dom_host_call(|host| host.local_name(root))? == "svg"
        {
            self.dom_host_call(|host| host.set_text_content(root, &text))?;
            return Ok(Val::undef());
        }
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
            return Ok(Val::undef());
        }
        if let Some(title) = self.dom_title_element(root)? {
            self.dom_host_call(|host| host.set_text_content(title, &text))?;
            return Ok(Val::undef());
        }
        let head = match self.dom_head_element(root)? {
            Some(head) => head,
            None => {
                let head = self.dom_host_call(|host| host.create_element("head"))?;
                self.dom_host_call(|host| host.append_child(root, head))?;
                head
            }
        };
        let title = self.dom_host_call(|host| host.create_element("title"))?;
        self.dom_host_call(|host| host.append_child(head, title))?;
        self.dom_host_call(|host| host.set_text_content(title, &text))?;
        Ok(Val::undef())
    }

    /// The first HTML `title` element in `root`'s subtree, in tree order.
    ///
    /// Spec: WHATWG HTML (`Document.title`). The host performs the tag search;
    /// the namespace and local-name filters keep an SVG `title` out, which is a
    /// different element with a different namespace.
    fn dom_title_element(&mut self, root: u64) -> Result<Option<u64>, Fail<'gc>> {
        for candidate in self.dom_host_call(|host| host.get_elements_by_tag_name(root, "title"))? {
            if self
                .dom_host_call(|host| host.namespace_uri(candidate))?
                .as_deref()
                == Some(HTML_NAMESPACE_URI)
                && self.dom_host_call(|host| host.local_name(candidate))? == "title"
            {
                return Ok(Some(candidate));
            }
        }
        Ok(None)
    }

    /// The HTML `head` child of `root`, if any.
    ///
    /// Spec: WHATWG HTML (`Document.title` setter) only needs a head *child* of
    /// the document element; a nested `head` is not a title container.
    fn dom_head_element(&mut self, root: u64) -> Result<Option<u64>, Fail<'gc>> {
        for child in self.dom_host_call(|host| host.children(root))? {
            if self
                .dom_host_call(|host| host.namespace_uri(child))?
                .as_deref()
                == Some(HTML_NAMESPACE_URI)
                && self.dom_host_call(|host| host.local_name(child))? == "head"
            {
                return Ok(Some(child));
            }
        }
        Ok(None)
    }

    pub(crate) fn dom_node_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let name = self.dom_host_call(|host| host.node_name(handle))?;
        self.new_string(&name)
    }

    pub(crate) fn dom_parent(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.parent(handle))? {
            Some(parent) => self.dom_wrap(parent),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_child_nodes(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let children = self.dom_host_call(|host| host.child_nodes(handle))?;
        self.dom_wrap_all(&children)
    }

    pub(crate) fn dom_first_child(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.first_child(handle))? {
            Some(child) => self.dom_wrap(child),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_next_sibling(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.next_sibling(handle))? {
            Some(sibling) => self.dom_wrap(sibling),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_previous_sibling(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.previous_sibling(handle))? {
            Some(sibling) => self.dom_wrap(sibling),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_last_child(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.last_child(handle))? {
            Some(child) => self.dom_wrap(child),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_is_connected(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let document = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        let connected = self.dom_host_call(|host| host.contains(document, handle))?;
        Ok(Val::bool(connected))
    }

    pub(crate) fn dom_parent_element(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.parent(handle))? {
            Some(parent)
                if self.dom_host_call(|host| host.node_type(parent))? == NODE_TYPE_ELEMENT =>
            {
                self.dom_wrap(parent)
            }
            _ => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_children(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let children = self.dom_host_call(|host| host.children(handle))?;
        self.dom_wrap_all(&children)
    }

    pub(crate) fn dom_child_element_count(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let count = self.dom_host_call(|host| host.children(handle))?.len();
        Ok(Val::number(f64::from(
            u32::try_from(count).unwrap_or(u32::MAX),
        )))
    }

    pub(crate) fn dom_first_element_child(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.first_element_child(handle))? {
            Some(child) => self.dom_wrap(child),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_last_element_child(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.last_element_child(handle))? {
            Some(child) => self.dom_wrap(child),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_next_element_sibling(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.next_element_sibling(handle))? {
            Some(sibling) => self.dom_wrap(sibling),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_previous_element_sibling(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.previous_element_sibling(handle))? {
            Some(sibling) => self.dom_wrap(sibling),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_data(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let data = self.dom_host_call(|host| host.text_content(handle))?;
        self.new_string(&data)
    }

    pub(crate) fn dom_doctype_public_id(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let id = self.dom_host_call(|host| host.doctype_public_id(handle))?;
        self.new_string(&id)
    }

    pub(crate) fn dom_doctype_system_id(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let id = self.dom_host_call(|host| host.doctype_system_id(handle))?;
        self.new_string(&id)
    }

    pub(crate) fn dom_document_element(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        match self.dom_host_call(|host| host.document_element())? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_body(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        match self.dom_host_call(|host| host.body())? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_host_call<T>(
        &mut self,
        call: impl FnOnce(&mut dyn DomHost) -> Result<T, DomHostError>,
    ) -> Result<T, Fail<'gc>> {
        let Some(dom) = self.dom_host.as_mut() else {
            return Err(host("DOM host is not installed"));
        };
        match call(dom.as_mut()) {
            Ok(value) => Ok(value),
            Err(error) => Err(self.dom_host_fail(error)),
        }
    }

    fn dom_host_fail(&mut self, error: DomHostError) -> Fail<'gc> {
        let (name, message) = match error {
            DomHostError::TypeMismatch(message) => return self.type_error(&message),
            DomHostError::NotFound(message) => ("NotFoundError", message),
            DomHostError::HierarchyRequest(message) => ("HierarchyRequestError", message),
            DomHostError::InvalidCharacter(message) => ("InvalidCharacterError", message),
            DomHostError::NotSupported(message) => ("NotSupportedError", message),
            DomHostError::Syntax(message) => ("SyntaxError", message),
            DomHostError::Host(message) => ("UnknownError", message),
        };
        self.dom_exception(name, &message)
    }

    /// A `DOMException` with `name`, using the realm's `Error` prototype chain.
    ///
    /// Spec: WHATWG DOM §2.9 (`DOMException` names).
    pub(crate) fn dom_exception(&mut self, name: &str, message: &str) -> Fail<'gc> {
        match self.make_error(self.error_proto, name, message) {
            Ok(value) => {
                // DOMException names are not on the Error prototype chain, so
                // `name` installs as an own data property (WHATWG DOM §2.9).
                if let (Some(cell), Ok(text)) = (value.cell, self.new_string(name)) {
                    let _ =
                        self.def_val(cell, &PKey::Str("name".to_owned()), text, true, false, true);
                }
                Fail::Throw(value)
            }
            Err(fail) => fail,
        }
    }
}
