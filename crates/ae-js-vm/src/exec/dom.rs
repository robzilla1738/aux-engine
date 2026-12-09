//! Host-backed DOM wrappers inside the interpreter.
//!
//! Spec: WHATWG DOM §4 (nodes), §4.4 (`Node`), §4.5 (`Document`), §4.6
//! (`Element`), §2.9 (events) and WHATWG HTML §7.3 (`Window.document`). The VM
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
//! Event dispatch lives in [`super::dom_event`]; `innerHTML`, selectors, and
//! layout are outside this lane.

use ae_gc::Gc;

use super::exec_run::fail_gc;
use super::{Fail, Interp, PKey, Val, host};
use crate::cell::{JsCell, KIND_DOM_NODE};
use crate::native::{
    DOM_CACHE_ROOT, DOM_ELEMENT_PROTO_ROOT, DOM_NODE_PROTO_ROOT, DOM_TEXT_PROTO_ROOT,
};
use crate::{DomHost, DomHostError};

const NODE_TYPE_ELEMENT: u16 = 1;
const NODE_TYPE_TEXT: u16 = 3;
const NODE_TYPE_DOCUMENT: u16 = 9;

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

    pub(crate) fn dom_text_content(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? == NODE_TYPE_DOCUMENT {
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
        if self.dom_host_call(|host| host.node_type(handle))? == NODE_TYPE_DOCUMENT {
            // WHATWG DOM §4.4: the Document setter does nothing.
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
        let array = self.new_array()?;
        for (index, child) in children.iter().enumerate() {
            let wrapper = self.dom_wrap(*child)?;
            self.set_str(array, &index.to_string(), wrapper, false)?;
        }
        Ok(array)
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
