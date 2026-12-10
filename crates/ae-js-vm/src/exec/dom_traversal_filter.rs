//! `NodeFilter` conversion, invocation, and the tree-order primitives shared by
//! `NodeIterator` and `TreeWalker`.
//!
//! Spec: WHATWG DOM §6 (filter node within traverser), `NodeFilter`
//! (WHATWG DOM §6.3), and Web IDL §3.2.16 (callback interface types) with
//! §3.11.3 (call a user object's operation).
//!
//! A `NodeFilter` is a callback interface, so the conversion only requires an
//! object: a function object is called directly, and any other object has its
//! `acceptNode` operation looked up on **every** invocation (Web IDL §3.11.3
//! step "If IsCallable(O) is false, then: Let getResult be Get(O, opName)"). A
//! throw from that `Get` propagates, and a non-callable result is a `TypeError`;
//! both are observable only when a traversal actually filters a node, never at
//! `createNodeIterator`/`createTreeWalker` conversion time.
//!
//! `whatToShow` is an `unsigned long` bitmask where bit `nodeType - 1` selects a
//! node type (WHATWG DOM §6.3 `SHOW_*` constants, §6 filter node step 2).

use super::{CallMode, Fail, Interp, Val};

/// `NodeFilter.FILTER_ACCEPT` (WHATWG DOM §6.3).
pub(crate) const FILTER_ACCEPT: u16 = 1;
/// `NodeFilter.FILTER_REJECT` (WHATWG DOM §6.3).
pub(crate) const FILTER_REJECT: u16 = 2;
/// `NodeFilter.FILTER_SKIP` (WHATWG DOM §6.3).
pub(crate) const FILTER_SKIP: u16 = 3;

/// The `whatToShow` bit for a node type.
///
/// Spec: WHATWG DOM §6 filter node step 2: "Let n be node's nodeType attribute
/// value − 1. If the nth bit (where 0 is the least significant bit) of
/// traverser's whatToShow is not set, then return FILTER_SKIP." Node types are
/// 1–12, so the shift stays inside a `u32`; a host reporting a larger type takes
/// bit 31, which no defined `SHOW_*` constant names.
pub(crate) fn what_to_show_bit(node_type: u16) -> u32 {
    1u32 << u32::from(node_type).saturating_sub(1).min(31)
}

impl<'gc> Interp<'gc> {
    /// Converts a `NodeFilter?` argument (Web IDL §3.2.16, nullable type §3.2.22).
    ///
    /// `null` and `undefined` convert to the null value (the argument's default).
    /// Any other non-object value is a `TypeError`: a callback interface type is
    /// represented by JavaScript Object values only. A function object is
    /// accepted because functions are objects.
    pub(crate) fn dom_node_filter_argument(
        &mut self,
        value: Val<'gc>,
        position: usize,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if self.is_nullish(value) {
            return Ok(None);
        }
        if self.is_object(value)? {
            return Ok(Some(value));
        }
        Err(self.type_error(&format!("parameter {position} is not of type 'NodeFilter'")))
    }

    /// Calls a `NodeFilter`'s `acceptNode` operation with `node`.
    ///
    /// Spec: Web IDL §3.11.3 (call a user object's operation). A callable filter
    /// is invoked directly with `undefined` as the callback this value; any other
    /// object has `acceptNode` read once per call, that read's exception
    /// propagating, a non-callable result throwing `TypeError`, and the object
    /// itself supplying the callback this value.
    pub(crate) fn dom_call_node_filter(
        &mut self,
        filter: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_callable(filter)? {
            return self.call_value(filter, Val::undef(), &[node], CallMode::Call);
        }
        let accept_node = self.get_str(filter, "acceptNode")?;
        if !self.is_callable(accept_node)? {
            return Err(self.type_error("NodeFilter.acceptNode is not a function"));
        }
        self.call_value(accept_node, filter, &[node], CallMode::Call)
    }
}
