//! `Node.isSameNode` and `Node.isEqualNode` inside the interpreter.
//!
//! Spec: WHATWG DOM §4.4 (`isSameNode`, `isEqualNode`). Identity is the host
//! handle: the wrapper cache hands out one wrapper per node, so two values name
//! the same node exactly when their handles match. An `Attr` has no tree handle;
//! its identity is the wrapper object and its equality is the §4.9 attribute
//! tuple. Equality compares the node type, the type-specific data, the attribute
//! set independent of order, and the children in tree order.

use ae_gc::Gc;

use super::{Fail, Interp, Val, host};
use crate::cell::{JsCell, KIND_DOM_ATTR, KIND_DOM_NODE};

/// `Node.ELEMENT_NODE`.
const ELEMENT_NODE: u16 = 1;
/// `Node.TEXT_NODE`.
const TEXT_NODE: u16 = 3;
/// `Node.CDATA_SECTION_NODE`.
const CDATA_SECTION_NODE: u16 = 4;
/// `Node.PROCESSING_INSTRUCTION_NODE`.
const PROCESSING_INSTRUCTION_NODE: u16 = 7;
/// `Node.COMMENT_NODE`.
const COMMENT_NODE: u16 = 8;
/// `Node.DOCUMENT_NODE`.
const DOCUMENT_NODE: u16 = 9;
/// `Node.DOCUMENT_TYPE_NODE`.
const DOCUMENT_TYPE_NODE: u16 = 10;
/// `Node.DOCUMENT_FRAGMENT_NODE`.
const DOCUMENT_FRAGMENT_NODE: u16 = 11;

/// A receiver or argument that `Node` equality can compare.
enum EqualityTarget<'gc> {
    /// A node wrapper's host handle.
    Node(u64),
    /// An `Attr` wrapper; attributes live outside the tree handle space.
    Attr(Gc<'gc, JsCell>),
}

impl<'gc> Interp<'gc> {
    /// The identity target of a `Node` receiver.
    fn dom_equality_receiver(&mut self, this: Val<'gc>) -> Result<EqualityTarget<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        match self.kind(cell)? {
            KIND_DOM_NODE => Ok(EqualityTarget::Node(self.dom_cell_handle(cell)?)),
            KIND_DOM_ATTR => Ok(EqualityTarget::Attr(cell)),
            _ => Err(self.type_error("Illegal invocation")),
        }
    }

    /// A `Node?` argument for the equality members.
    fn dom_equality_argument(
        &mut self,
        value: Val<'gc>,
    ) -> Result<Option<EqualityTarget<'gc>>, Fail<'gc>> {
        if self.is_null(value) || self.is_undefined(value) {
            return Ok(None);
        }
        let Some(cell) = value.cell else {
            return Err(self.type_error("parameter is not of type 'Node'"));
        };
        match self.kind(cell)? {
            KIND_DOM_NODE => Ok(Some(EqualityTarget::Node(self.dom_cell_handle(cell)?))),
            KIND_DOM_ATTR => Ok(Some(EqualityTarget::Attr(cell))),
            _ => Err(self.type_error("parameter is not of type 'Node'")),
        }
    }

    /// `Node.isSameNode(other)`, WHATWG DOM §4.4.
    pub(crate) fn dom_is_same_node(
        &mut self,
        this: Val<'gc>,
        other: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let receiver = self.dom_equality_receiver(this)?;
        let same = match (receiver, self.dom_equality_argument(other)?) {
            (EqualityTarget::Node(left), Some(EqualityTarget::Node(right))) => left == right,
            (EqualityTarget::Attr(left), Some(EqualityTarget::Attr(right))) => left == right,
            _ => false,
        };
        Ok(Val::bool(same))
    }

    /// `Node.isEqualNode(other)`, WHATWG DOM §4.4.
    pub(crate) fn dom_is_equal_node(
        &mut self,
        this: Val<'gc>,
        other: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let receiver = self.dom_equality_receiver(this)?;
        let equal = match (receiver, self.dom_equality_argument(other)?) {
            (EqualityTarget::Node(left), Some(EqualityTarget::Node(right))) => {
                left == right || self.dom_nodes_equal(left, right)?
            }
            (EqualityTarget::Attr(left), Some(EqualityTarget::Attr(right))) => {
                left == right || self.dom_attrs_equal(left, right)?
            }
            _ => false,
        };
        Ok(Val::bool(equal))
    }

    /// Attribute equality (WHATWG DOM §4.9): namespace, prefix, local name, and
    /// value; an attribute has no children.
    fn dom_attrs_equal(
        &mut self,
        left: Gc<'gc, JsCell>,
        right: Gc<'gc, JsCell>,
    ) -> Result<bool, Fail<'gc>> {
        let left_parts = self.dom_attr_parts(left)?;
        let right_parts = self.dom_attr_parts(right)?;
        if left_parts.namespace != right_parts.namespace
            || left_parts.prefix != right_parts.prefix
            || left_parts.local_name != right_parts.local_name
        {
            return Ok(false);
        }
        Ok(self.dom_attr_current_value(&left_parts)?
            == self.dom_attr_current_value(&right_parts)?)
    }
    /// Structural equality for two node handles (WHATWG DOM §4.4).
    ///
    /// The worklist keeps the comparison iterative so a deep tree cannot grow
    /// the interpreter stack.
    fn dom_nodes_equal(&mut self, left: u64, right: u64) -> Result<bool, Fail<'gc>> {
        let mut pending = vec![(left, right)];
        while let Some((left, right)) = pending.pop() {
            if left == right {
                continue;
            }
            let left_type = self.dom_host_call(|host| host.node_type(left))?;
            let right_type = self.dom_host_call(|host| host.node_type(right))?;
            if left_type != right_type {
                return Ok(false);
            }
            match left_type {
                ELEMENT_NODE => {
                    if !self.dom_elements_equal(left, right)? {
                        return Ok(false);
                    }
                }
                TEXT_NODE | CDATA_SECTION_NODE | COMMENT_NODE => {
                    let left_data = self.dom_host_call(|host| host.text_content(left))?;
                    let right_data = self.dom_host_call(|host| host.text_content(right))?;
                    if left_data != right_data {
                        return Ok(false);
                    }
                }
                PROCESSING_INSTRUCTION_NODE => {
                    let left_target = self.dom_host_call(|host| host.node_name(left))?;
                    let right_target = self.dom_host_call(|host| host.node_name(right))?;
                    let left_data = self.dom_host_call(|host| host.text_content(left))?;
                    let right_data = self.dom_host_call(|host| host.text_content(right))?;
                    if left_target != right_target || left_data != right_data {
                        return Ok(false);
                    }
                }
                DOCUMENT_TYPE_NODE => {
                    let left_name = self.dom_host_call(|host| host.node_name(left))?;
                    let right_name = self.dom_host_call(|host| host.node_name(right))?;
                    let left_public = self.dom_host_call(|host| host.doctype_public_id(left))?;
                    let right_public = self.dom_host_call(|host| host.doctype_public_id(right))?;
                    let left_system = self.dom_host_call(|host| host.doctype_system_id(left))?;
                    let right_system = self.dom_host_call(|host| host.doctype_system_id(right))?;
                    if left_name != right_name
                        || left_public != right_public
                        || left_system != right_system
                    {
                        return Ok(false);
                    }
                }
                DOCUMENT_NODE | DOCUMENT_FRAGMENT_NODE => {}
                other => {
                    return Err(host(format!(
                        "isEqualNode: node type {other} has no equality rule in this tier"
                    )));
                }
            }
            let left_children = self.dom_host_call(|host| host.child_nodes(left))?;
            let right_children = self.dom_host_call(|host| host.child_nodes(right))?;
            if left_children.len() != right_children.len() {
                return Ok(false);
            }
            pending.extend(
                left_children
                    .into_iter()
                    .zip(right_children)
                    .filter(|(left, right)| left != right),
            );
        }
        Ok(true)
    }

    /// Element equality without its children: namespace, prefix, local name,
    /// and the attribute set (WHATWG DOM §4.4).
    fn dom_elements_equal(&mut self, left: u64, right: u64) -> Result<bool, Fail<'gc>> {
        let left_namespace = self.dom_host_call(|host| host.namespace_uri(left))?;
        let right_namespace = self.dom_host_call(|host| host.namespace_uri(right))?;
        if left_namespace != right_namespace {
            return Ok(false);
        }
        let left_prefix = self.dom_host_call(|host| host.prefix(left))?;
        let right_prefix = self.dom_host_call(|host| host.prefix(right))?;
        if left_prefix != right_prefix {
            return Ok(false);
        }
        let left_local = self.dom_host_call(|host| host.local_name(left))?;
        let right_local = self.dom_host_call(|host| host.local_name(right))?;
        if left_local != right_local {
            return Ok(false);
        }
        let left_attributes = self.dom_host_call(|host| host.attribute_names_ns(left))?;
        let right_attributes = self.dom_host_call(|host| host.attribute_names_ns(right))?;
        if left_attributes.len() != right_attributes.len() {
            return Ok(false);
        }
        for attribute in &left_attributes {
            let left_value = self.dom_host_call(|host| {
                host.get_attribute_ns(left, attribute.namespace.as_deref(), &attribute.local_name)
            })?;
            let right_value = self.dom_host_call(|host| {
                host.get_attribute_ns(right, attribute.namespace.as_deref(), &attribute.local_name)
            })?;
            if left_value != right_value {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
