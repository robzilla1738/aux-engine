//! `Node.lookupNamespaceURI` and `Node.isDefaultNamespace`.
//!
//! Spec: WHATWG DOM §4.4 (`lookupNamespaceURI`, `isDefaultNamespace`) and the
//! "locate a namespace" algorithm. An element answers with its own namespace
//! when the prefix matches, then with an `xmlns`/`xmlns:*` declaration in the
//! XMLNS namespace, then with a recursive answer from its parent element. The
//! `xml` and `xmlns` prefixes are bound on every element. A document answers
//! from its document element; a document type and a fragment have no namespace;
//! any other node answers from its parent element. An `Attr` answers through its
//! owner element, so a detached attribute has no namespace.

use super::{Fail, Interp, Val};
use crate::cell::KIND_DOM_ATTR;

/// WHATWG HTML §2.1.3: the namespace bound to the `xml` prefix.
const XML_NAMESPACE_URI: &str = "http://www.w3.org/XML/1998/namespace";
/// WHATWG DOM §1.4: the namespace of `xmlns` declarations.
const XMLNS_NAMESPACE_URI: &str = "http://www.w3.org/2000/xmlns/";

/// `Node.ELEMENT_NODE`.
const ELEMENT_NODE: u16 = 1;
/// `Node.DOCUMENT_NODE`.
const DOCUMENT_NODE: u16 = 9;
/// `Node.DOCUMENT_TYPE_NODE`.
const DOCUMENT_TYPE_NODE: u16 = 10;
/// `Node.DOCUMENT_FRAGMENT_NODE`.
const DOCUMENT_FRAGMENT_NODE: u16 = 11;

impl<'gc> Interp<'gc> {
    /// The node the namespace lookup starts at.
    ///
    /// A node wrapper starts at itself; an `Attr` starts at its owner element,
    /// and a detached attribute has no start node at all.
    fn dom_namespace_start(&mut self, this: Val<'gc>) -> Result<Option<u64>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? == KIND_DOM_ATTR {
            let parts = self.dom_attr_parts(cell)?;
            if self.dom_attr_present(&parts)? {
                return Ok(self.dom_attr_element(&parts));
            }
            return Ok(None);
        }
        Ok(Some(self.dom_handle(this)?))
    }

    /// A `DOMString?` namespace argument: `null`/`undefined` and the empty
    /// string are the null namespace (WHATWG DOM §4.4).
    fn dom_namespace_value(&mut self, value: Val<'gc>) -> Result<Option<String>, Fail<'gc>> {
        if self.is_null(value) || self.is_undefined(value) {
            return Ok(None);
        }
        let text = self.to_string(value)?;
        Ok(if text.is_empty() { None } else { Some(text) })
    }

    /// `Node.lookupNamespaceURI(prefix)`, WHATWG DOM §4.4.
    pub(crate) fn dom_lookup_namespace_uri(
        &mut self,
        this: Val<'gc>,
        prefix: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let start = self.dom_namespace_start(this)?;
        let prefix = self.dom_namespace_value(prefix)?;
        let Some(start) = start else {
            return Ok(Val::null());
        };
        match self.dom_locate_namespace(start, prefix.as_deref())? {
            Some(namespace) => self.new_string(&namespace),
            None => Ok(Val::null()),
        }
    }

    /// `Node.lookupPrefix(namespace)`, WHATWG DOM §4.4.
    ///
    /// Spec: the "locate a namespace prefix" algorithm. For an element, return
    /// its own prefix when its namespace matches, else inspect `xmlns:`-prefixed
    /// attributes for a matching declaration and return the suffix; otherwise
    /// recurse through the parent element (a document starts at its document
    /// element, other nodes at their parent element). A null namespace has no
    /// prefix.
    pub(crate) fn dom_lookup_prefix(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let start = self.dom_namespace_start(this)?;
        let namespace = self.dom_namespace_value(namespace)?;
        let Some(start) = start else {
            return Ok(Val::null());
        };
        match self.dom_locate_prefix(start, namespace.as_deref())? {
            Some(prefix) => self.new_string(&prefix),
            None => Ok(Val::null()),
        }
    }

    /// "Locate a namespace prefix" for `node` and `namespace` (WHATWG DOM §4.4).
    fn dom_locate_prefix(
        &mut self,
        node: u64,
        namespace: Option<&str>,
    ) -> Result<Option<String>, Fail<'gc>> {
        if namespace.is_none() {
            return Ok(None);
        }
        let node_type = self.dom_host_call(|host| host.node_type(node))?;
        match node_type {
            ELEMENT_NODE => {
                let node_namespace = self.dom_host_call(|host| host.namespace_uri(node))?;
                if node_namespace.as_deref() == namespace
                    && let Some(prefix) = self.dom_host_call(|host| host.prefix(node))?
                {
                    return Ok(Some(prefix));
                }
                let attributes = self.dom_host_call(|host| host.attribute_names_ns(node))?;
                for attribute in attributes {
                    if attribute.namespace.as_deref() != Some(XMLNS_NAMESPACE_URI)
                        || attribute.prefix.as_deref() != Some("xmlns")
                    {
                        continue;
                    }
                    let value = self.dom_host_call(|host| {
                        host.get_attribute_ns(
                            node,
                            Some(XMLNS_NAMESPACE_URI),
                            &attribute.local_name,
                        )
                    })?;
                    if value.as_deref() == namespace {
                        return Ok(Some(attribute.local_name));
                    }
                }
                match self.dom_host_call(|host| host.parent(node))? {
                    Some(parent)
                        if self.dom_host_call(|host| host.node_type(parent))? == ELEMENT_NODE =>
                    {
                        self.dom_locate_prefix(parent, namespace)
                    }
                    _ => Ok(None),
                }
            }
            DOCUMENT_NODE => match self.dom_host_call(|host| host.document_element_of(node))? {
                Some(root) => self.dom_locate_prefix(root, namespace),
                None => Ok(None),
            },
            DOCUMENT_TYPE_NODE | DOCUMENT_FRAGMENT_NODE => Ok(None),
            _ => match self.dom_host_call(|host| host.parent(node))? {
                Some(parent)
                    if self.dom_host_call(|host| host.node_type(parent))? == ELEMENT_NODE =>
                {
                    self.dom_locate_prefix(parent, namespace)
                }
                _ => Ok(None),
            },
        }
    }

    /// `Node.isDefaultNamespace(namespace)`, WHATWG DOM §4.4.
    pub(crate) fn dom_is_default_namespace(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let start = self.dom_namespace_start(this)?;
        let namespace = self.dom_namespace_value(namespace)?;
        let Some(start) = start else {
            return Ok(Val::bool(namespace.is_none()));
        };
        let located = self.dom_locate_namespace(start, None)?;
        Ok(Val::bool(located == namespace))
    }

    /// "Locate a namespace" for `node` and `prefix` (WHATWG DOM §4.4).
    fn dom_locate_namespace(
        &mut self,
        node: u64,
        prefix: Option<&str>,
    ) -> Result<Option<String>, Fail<'gc>> {
        let node_type = self.dom_host_call(|host| host.node_type(node))?;
        match node_type {
            ELEMENT_NODE => {
                // WHATWG HTML §2.1.3 binds `xml` and `xmlns` on every element.
                if prefix == Some("xml") {
                    return Ok(Some(XML_NAMESPACE_URI.to_owned()));
                }
                if prefix == Some("xmlns") {
                    return Ok(Some(XMLNS_NAMESPACE_URI.to_owned()));
                }
                let namespace = self.dom_host_call(|host| host.namespace_uri(node))?;
                let node_prefix = self.dom_host_call(|host| host.prefix(node))?;
                if namespace.is_some() && node_prefix.as_deref() == prefix {
                    return Ok(namespace);
                }
                let local_name = prefix.unwrap_or("xmlns");
                let attributes = self.dom_host_call(|host| host.attribute_names_ns(node))?;
                let declaration = attributes.iter().find(|attribute| {
                    attribute.namespace.as_deref() == Some(XMLNS_NAMESPACE_URI)
                        && attribute.local_name == local_name
                });
                if declaration.is_some() {
                    let value = self.dom_host_call(|host| {
                        host.get_attribute_ns(node, Some(XMLNS_NAMESPACE_URI), local_name)
                    })?;
                    return Ok(value.filter(|value| !value.is_empty()));
                }
                match self.dom_host_call(|host| host.parent(node))? {
                    Some(parent)
                        if self.dom_host_call(|host| host.node_type(parent))? == ELEMENT_NODE =>
                    {
                        self.dom_locate_namespace(parent, prefix)
                    }
                    _ => Ok(None),
                }
            }
            DOCUMENT_NODE => match self.dom_host_call(|host| host.document_element_of(node))? {
                Some(root) => self.dom_locate_namespace(root, prefix),
                None => Ok(None),
            },
            DOCUMENT_TYPE_NODE | DOCUMENT_FRAGMENT_NODE => Ok(None),
            _ => match self.dom_host_call(|host| host.parent(node))? {
                Some(parent)
                    if self.dom_host_call(|host| host.node_type(parent))? == ELEMENT_NODE =>
                {
                    self.dom_locate_namespace(parent, prefix)
                }
                _ => Ok(None),
            },
        }
    }
}
