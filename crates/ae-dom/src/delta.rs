//! Typed DOM mutation deltas for incremental style, layout, and accessibility consumers.
//!
//! Spec: WHATWG DOM §4.2 (tree mutation), §4.8 (shadow trees), §4.9 (attributes),
//! §4.10 (character data), and CSSOM §6 (stylesheets and `adoptedStyleSheets`).

use ae_base::NodeSlot;
use ae_html::{Namespace, ShadowRootMode};

/// Kind and immutable creation payload recorded in [`DomDelta::NodeCreated`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeltaNodeKind {
    /// Element node with optional known namespace, custom URI, prefix, and local name.
    Element {
        namespace: Option<Namespace>,
        namespace_uri: Option<String>,
        prefix: Option<String>,
        local_name: String,
    },
    /// `Text` node with initial character data.
    Text { data: String },
    /// `CDATASection` node with initial character data.
    Cdata { data: String },
    /// `Comment` node with initial data.
    Comment { data: String },
    /// `ProcessingInstruction` node with target and initial data.
    ProcessingInstruction { target: String, data: String },
    /// `DocumentFragment` node.
    DocumentFragment,
    /// `DocumentType` node with name and identifiers.
    DocumentType {
        name: String,
        public_id: String,
        system_id: String,
    },
    /// `ShadowRoot` node created for a host element.
    ShadowRoot,
}

/// One atomic DOM or CSSOM mutation emitted instead of a blind global epoch bump.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomDelta {
    /// A node was allocated with its immutable kind/name/initial payload.
    NodeCreated { node: NodeSlot, kind: DeltaNodeKind },
    /// `node` was linked into `parent` immediately before `before` (`None` = appended).
    ChildInserted {
        parent: NodeSlot,
        node: NodeSlot,
        before: Option<NodeSlot>,
    },
    /// `node` was unlinked from `parent` (capturing `next_sibling` for exact reversal).
    ChildRemoved {
        parent: NodeSlot,
        node: NodeSlot,
        next_sibling: Option<NodeSlot>,
    },
    /// An element attribute was inserted, replaced, or removed with its previous value.
    AttributeChanged {
        element: NodeSlot,
        namespace: Option<String>,
        local_name: String,
        old_value: Option<String>,
        new_value: Option<String>,
    },
    /// Character data (`Text`, `CDATASection`, `Comment`, or `ProcessingInstruction`) changed.
    CharacterDataChanged {
        node: NodeSlot,
        old_value: String,
        new_value: String,
    },
    /// A shadow root was attached to `host`.
    ShadowAttached {
        host: NodeSlot,
        root: NodeSlot,
        mode: ShadowRootMode,
    },
    /// Manual slot assignment changed on `slot`.
    SlotAssigned {
        slot: NodeSlot,
        old_nodes: Vec<NodeSlot>,
        new_nodes: Vec<NodeSlot>,
    },
    /// Document `:hover` element changed.
    HoverChanged {
        old_element: Option<NodeSlot>,
        new_element: Option<NodeSlot>,
    },
    /// A `<style>`/`<link>` sheet owner's CSSOM override text changed or was cleared.
    StyleSheetChanged {
        owner: NodeSlot,
        old_css_text: Option<String>,
        new_css_text: Option<String>,
    },
    /// `adoptedStyleSheets` changed for `shadow_host` (`None` = document scope).
    AdoptedSheetsChanged {
        shadow_host: Option<NodeSlot>,
        old_count: usize,
        new_count: usize,
    },
    /// A nested browsing context document (`iframe`/`object`) was attached or cleared.
    NestedDocumentChanged {
        host: Option<NodeSlot>,
        old_source: Option<String>,
        new_source: Option<String>,
    },
    /// The backing document root or view was replaced wholesale.
    DocumentReplaced,
}

impl DomDelta {
    /// Primary node affected by this delta, if it targets a single node.
    #[must_use]
    pub const fn target_node(&self) -> Option<NodeSlot> {
        match self {
            Self::NodeCreated { node, .. }
            | Self::ChildInserted { node, .. }
            | Self::ChildRemoved { node, .. }
            | Self::CharacterDataChanged { node, .. } => Some(*node),
            Self::AttributeChanged { element, .. } => Some(*element),
            Self::ShadowAttached { host, .. } => Some(*host),
            Self::SlotAssigned { slot, .. } => Some(*slot),
            Self::HoverChanged { new_element, .. } => *new_element,
            Self::StyleSheetChanged { owner, .. } => Some(*owner),
            Self::AdoptedSheetsChanged { shadow_host, .. } => *shadow_host,
            Self::NestedDocumentChanged { host, .. } => *host,
            Self::DocumentReplaced => None,
        }
    }

    /// Whether this delta modifies the connected `class` attribute.
    #[must_use]
    pub fn is_class_change(&self) -> bool {
        matches!(
            self,
            Self::AttributeChanged {
                namespace: None,
                local_name,
                ..
            } if local_name == "class"
        )
    }

    /// Whether this delta modifies the connected `id` attribute.
    #[must_use]
    pub fn is_id_change(&self) -> bool {
        matches!(
            self,
            Self::AttributeChanged {
                namespace: None,
                local_name,
                ..
            } if local_name == "id"
        )
    }

    /// Whether this delta can invalidate cached layout or computed style maps.
    #[must_use]
    pub const fn invalidates_layout(&self) -> bool {
        !matches!(self, Self::NodeCreated { .. })
    }

    /// Whether this delta can change the document's effective `<base href>` cache.
    #[must_use]
    pub fn invalidates_base_href(&self) -> bool {
        match self {
            Self::AttributeChanged {
                namespace: None,
                local_name,
                ..
            } => local_name == "href",
            Self::NodeCreated { .. }
            | Self::HoverChanged { .. }
            | Self::CharacterDataChanged { .. }
            | Self::StyleSheetChanged { .. }
            | Self::AdoptedSheetsChanged { .. }
            | Self::SlotAssigned { .. }
            | Self::AttributeChanged { .. } => false,
            Self::ChildInserted { .. }
            | Self::ChildRemoved { .. }
            | Self::ShadowAttached { .. }
            | Self::NestedDocumentChanged { .. }
            | Self::DocumentReplaced => true,
        }
    }
}
