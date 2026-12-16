//! The `Node` members of `Attr` inside the interpreter.
//!
//! Spec: WHATWG DOM §4.9 (`Attr`) and §4.4 (`Node`). `Attr` is a `Node`
//! subclass: `nodeType` is `ATTRIBUTE_NODE` (2), `nodeName` is the qualified
//! name, `nodeValue` and `textContent` are the value, and the tree members
//! answer the detached shape (an attribute has no parent and no children). The
//! attribute bridge in [`super::dom_attr`] owns the value and the owner-element
//! identity; this module only adds the `Node`-shaped surface to
//! `Attr.prototype`, which deliberately does not route through the ordinary
//! `Node` handlers: a `KIND_DOM_ATTR` receiver has no node handle.

use super::dom_attr::AttrParts;
use super::{Fail, Interp, Val, host};
use crate::cell::KIND_DOM_ATTR;
use crate::native::DOM_NODE_LIST_PROTO_ROOT;

/// `Node.ATTRIBUTE_NODE` (WHATWG DOM §4.4, `Node` constants).
const ATTRIBUTE_NODE_TYPE: u16 = 2;
/// [`super::dom_attr`]'s detached mode tag: the wrapper owns its value.
const DETACHED_MODE: u32 = 0;

impl<'gc> Interp<'gc> {
    /// The receiver's attribute parts with the `Attr` brand check.
    fn attr_node_parts(&mut self, this: Val<'gc>) -> Result<AttrParts, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_ATTR {
            return Err(self.type_error("Illegal invocation"));
        }
        self.dom_attr_parts(cell)
    }

    /// `Attr.nodeType`, WHATWG DOM §4.9: `ATTRIBUTE_NODE`.
    pub(crate) fn dom_attr_node_type(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.attr_node_parts(this)?;
        Ok(Val::number(f64::from(ATTRIBUTE_NODE_TYPE)))
    }

    /// `Attr.nodeName`, WHATWG DOM §4.9: the qualified name.
    pub(crate) fn dom_attr_node_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let parts = self.attr_node_parts(this)?;
        self.new_string(&parts.name)
    }

    /// `Attr.nodeValue` getter, WHATWG DOM §4.9: the value.
    pub(crate) fn dom_attr_node_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_attr_value(this)
    }

    /// `Attr.nodeValue` setter, WHATWG DOM §4.9 and §4.4: setting `null` acts as
    /// the empty string, and any other value replaces the attribute's value.
    pub(crate) fn dom_attr_set_node_value(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let text = if self.is_null(value) {
            String::new()
        } else {
            self.to_string(value)?
        };
        let text = self.new_string(&text)?;
        self.dom_attr_set_value(this, text)
    }

    /// `Attr.textContent` getter, WHATWG DOM §4.9: the value.
    pub(crate) fn dom_attr_text_content(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_attr_value(this)
    }

    /// `Attr.textContent` setter, WHATWG DOM §4.9 and §4.4: "replace all" on an
    /// attribute leaves only that string, which is the attribute's value.
    pub(crate) fn dom_attr_set_text_content(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_attr_set_node_value(this, value)
    }

    /// `Attr.ownerDocument`, WHATWG DOM §4.9.
    ///
    /// An attached attribute belongs to its owner element's document; a wrapper
    /// the host detached keeps the document it was created in (or last detached
    /// from), which [`super::dom_attr`] records on the wrapper.
    pub(crate) fn dom_attr_owner_document(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parts = self.attr_node_parts(this)?;
        if self.dom_attr_present(&parts)?
            && let Some(element) = self.dom_attr_element(&parts)
        {
            let document = self.dom_host_call(|host| host.owner_document(element))?;
            return self.dom_wrap(document);
        }
        match parts.document {
            Some(document) => self.dom_wrap(document),
            None => Err(host("attribute wrapper carries no creating document")),
        }
    }

    /// `Attr.parentNode` and `Attr.parentElement`, WHATWG DOM §4.9: attributes
    /// are not children, so `null`. The same handler serves both keys.
    pub(crate) fn dom_attr_null_parent(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.attr_node_parts(this)?;
        Ok(Val::null())
    }

    /// `Attr.previousSibling`, `nextSibling`, `firstChild`, and `lastChild`:
    /// attributes have no siblings and no children (WHATWG DOM §4.9).
    pub(crate) fn dom_attr_null_sibling(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.attr_node_parts(this)?;
        Ok(Val::null())
    }

    /// `Attr.isConnected`, WHATWG DOM §4.4: an attribute is never connected.
    pub(crate) fn dom_attr_not_connected(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.attr_node_parts(this)?;
        Ok(Val::bool(false))
    }

    /// `Attr.baseURI`, WHATWG DOM §4.4: returns the attribute's node document's
    /// serialized document base URL.
    pub(crate) fn dom_attr_base_uri(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let parts = self.attr_node_parts(this)?;
        let document = if self.dom_attr_present(&parts)?
            && let Some(element) = self.dom_attr_element(&parts)
        {
            self.dom_host_call(|host| host.owner_document(element))?
        } else {
            parts
                .document
                .ok_or_else(|| host("attribute wrapper carries no creating document"))?
        };
        let base = self.dom_document_base_url(document, false)?;
        self.new_string(&base.href())
    }

    /// `Attr.childNodes`, WHATWG DOM §4.9: the empty list.
    pub(crate) fn dom_attr_child_nodes(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.attr_node_parts(this)?;
        self.dom_collection(&[], DOM_NODE_LIST_PROTO_ROOT, 0)
    }

    /// `Attr.cloneNode(deep)`, WHATWG DOM §4.9 and §4.2.3.
    ///
    /// The clone is a detached attribute with the same name, namespace, prefix,
    /// and value; `deep` has no effect because an attribute has no children.
    pub(crate) fn dom_attr_clone_node(
        &mut self,
        this: Val<'gc>,
        _deep: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parts = self.attr_node_parts(this)?;
        let value = if self.dom_attr_present(&parts)? {
            let element = self
                .dom_attr_element(&parts)
                .ok_or_else(|| host("attribute wrapper has no owner element"))?;
            self.dom_host_call(|host| {
                host.get_attribute_ns(element, parts.namespace.as_deref(), &parts.local_name)
            })?
            .unwrap_or_default()
        } else {
            parts.text.clone()
        };
        let document = if self.dom_attr_present(&parts)? {
            let element = self
                .dom_attr_element(&parts)
                .ok_or_else(|| host("attribute wrapper has no owner element"))?;
            Some(self.dom_host_call(|host| host.owner_document(element))?)
        } else {
            parts.document
        };
        let cell = self.dom_attr_allocate(AttrParts {
            mode: DETACHED_MODE,
            name: parts.name,
            local_name: parts.local_name,
            prefix: parts.prefix,
            namespace: parts.namespace,
            text: value,
            document,
        })?;
        Ok(Val::from_cell(cell))
    }
}
