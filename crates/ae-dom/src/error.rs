//! DOM operation failures.
//!
//! These are the host-facing failures for the algorithms in WHATWG DOM §4.2–§4.8
//! and WHATWG HTML custom element definition. They are values, not panics.

use std::fmt;

use ae_base::SlotError;
use ae_gc::GcError;

/// Failure from a DOM operation on page or script input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomError {
    /// The [`ae_base::NodeSlot`] is stale or does not name a live node.
    InvalidNode,
    /// A boundary-point container is a node kind the operation forbids, or the
    /// node has no parent where one is required (`InvalidNodeTypeError`,
    /// WHATWG DOM §5.6).
    InvalidNodeType,
    /// The node does not implement the operation.
    TypeMismatch,
    /// A name failed the DOM character check.
    InvalidCharacter,
    /// A namespace or qualified name violated a DOM namespace constraint
    /// (`NamespaceError`, WHATWG DOM §1.4 and §4.5).
    Namespace,
    /// A custom element name failed the HTML production.
    Syntax,
    /// The tree would violate a DOM hierarchy constraint.
    HierarchyRequest,
    /// `child` is not a child of `parent`.
    NotFound,
    /// The operation is defined and this node cannot accept it.
    NotSupported,
    /// The node is connected and supports the operation, but its current state
    /// does not. Popover showing and hiding use this for `InvalidStateError`.
    InvalidState,
    /// An offset is outside the node or splits a Unicode scalar.
    IndexSize,
    /// The boundary points are not in the same tree.
    WrongDocument,
    /// A `SoA` column index did not fit in `u32`.
    Capacity,
    /// The [`ae_base::SlotAllocator`] has no free index.
    SlotsExhausted,
    /// A slot-allocator or root-registry lock was poisoned.
    Poisoned,
    /// The pinned `WebIDL` snapshot did not lower.
    Bindings(String),
    /// The `GC` heap rejected the node cell.
    Gc(String),
}

impl fmt::Display for DomError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidNode => formatter.write_str("stale or unknown DOM node"),
            Self::InvalidNodeType => {
                formatter.write_str("node kind is not allowed as a boundary container")
            }
            Self::TypeMismatch => formatter.write_str("node has the wrong DOM type"),
            Self::InvalidCharacter => formatter.write_str("invalid DOM name"),
            Self::Namespace => formatter.write_str("DOM namespace constraint violated"),
            Self::Syntax => formatter.write_str("invalid custom element name"),
            Self::HierarchyRequest => formatter.write_str("DOM hierarchy request rejected"),
            Self::NotFound => formatter.write_str("child is not in the parent"),
            Self::NotSupported => {
                formatter.write_str("DOM operation is not supported on this node")
            }
            Self::InvalidState => {
                formatter.write_str("DOM operation is invalid in the node's current state")
            }
            Self::IndexSize => formatter.write_str("offset is outside the node or splits a scalar"),
            Self::WrongDocument => formatter.write_str("boundary points are in different trees"),
            Self::Capacity => formatter.write_str("DOM table index exhausted"),
            Self::SlotsExhausted => formatter.write_str("node slot table exhausted"),
            Self::Poisoned => formatter.write_str("DOM lock poisoned"),
            Self::Bindings(message) => write!(formatter, "WebIDL bindings: {message}"),
            Self::Gc(message) => write!(formatter, "GC error: {message}"),
        }
    }
}

impl std::error::Error for DomError {}

impl From<GcError> for DomError {
    fn from(error: GcError) -> Self {
        Self::Gc(error.to_string())
    }
}

impl From<SlotError> for DomError {
    fn from(error: SlotError) -> Self {
        match error {
            SlotError::Exhausted => Self::SlotsExhausted,
        }
    }
}
