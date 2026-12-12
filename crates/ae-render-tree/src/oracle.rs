//! Test oracle: the projection used before element facts were snapshotted.
//!
//! Copied verbatim from the pre-change `element.rs` (only the type is renamed) and compiled
//! for tests only. The differential test in `crate::tests` resolves the same documents
//! through this projection and through [`crate::element::DomElement`] and requires the
//! computed styles to be equal value for value. Keeping the old code rather than a second
//! consumer of the new snapshot logic is what makes the comparison evidence: the two paths
//! share no read path after the constructor.

use ae_base::NodeSlot;
use ae_dom::Document;
use ae_style::element::{Element, ElementState};

use crate::walk::is_element;

/// `Node.DOCUMENT_NODE` (WHATWG DOM §4.4).
const NODE_TYPE_DOCUMENT: u16 = 9;

/// One element handle borrowing the document it belongs to.
///
/// `Clone` is cheap, equality is `(document, slot)` identity, and every accessor reads the
/// live tree on demand. Construct one only for a slot [`is_element`] accepted: the trait's
/// accessors cannot report a stale handle, so the invariant lives in the constructor.
#[derive(Clone, Copy, Debug)]
pub(crate) struct UncachedElement<'a> {
    document: &'a Document,
    pub(crate) slot: NodeSlot,
}

impl PartialEq for UncachedElement<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.slot == other.slot && std::ptr::eq(self.document, other.document)
    }
}

impl<'a> UncachedElement<'a> {
    /// Wraps an element slot of `document`.
    ///
    /// The caller must pass a slot that [`is_element`] accepted for this document.
    pub(crate) const fn new(document: &'a Document, slot: NodeSlot) -> Self {
        Self { document, slot }
    }

    /// Attribute text by qualified name, falling back to a local-name match.
    ///
    /// Spec: WHATWG DOM §4.9 `getAttribute` matches the qualified name. CSS attribute
    /// selectors name the local part (CSS Namespaces 3 §2.2), so `[href]` must see
    /// `xlink:href`; the namespace gate in the matcher then rejects it unless the selector
    /// asked for that namespace.
    fn attr(&self, name: &str) -> Option<String> {
        if let Ok(Some(value)) = self.document.attribute(self.slot, name) {
            return Some(value.to_owned());
        }
        self.document
            .attribute_pairs_ns(self.slot)
            .ok()?
            .into_iter()
            .find(|attribute| attribute.local_name == name)
            .map(|attribute| attribute.value)
    }

    /// First element child, skipping text, comments, and doctypes.
    fn child_element(&self) -> Option<Self> {
        let mut child = self.document.first_child(self.slot).ok().flatten();
        while let Some(node) = child {
            if is_element(self.document, node) {
                return Some(Self::new(self.document, node));
            }
            child = self.document.next_sibling(node).ok().flatten();
        }
        None
    }

    /// Adjacent element sibling in `forward` direction.
    fn sibling_element(&self, forward: bool) -> Option<Self> {
        let mut sibling = if forward {
            self.document.next_sibling(self.slot).ok().flatten()
        } else {
            self.document.previous_sibling(self.slot).ok().flatten()
        };
        while let Some(node) = sibling {
            if is_element(self.document, node) {
                return Some(Self::new(self.document, node));
            }
            sibling = if forward {
                self.document.next_sibling(node).ok().flatten()
            } else {
                self.document.previous_sibling(node).ok().flatten()
            };
        }
        None
    }
}

impl Element for UncachedElement<'_> {
    fn tag_name(&self) -> String {
        // `ae-dom` stores HTML local names ASCII-lowercase and foreign names verbatim
        // (WHATWG DOM createElement), which is exactly Selectors 4's matching basis.
        self.document
            .element_local_name(self.slot)
            .map_or_else(|_| String::new(), str::to_owned)
    }

    fn namespace(&self) -> String {
        self.document
            .element_namespace_uri(self.slot)
            .ok()
            .flatten()
            .unwrap_or_default()
            .to_owned()
    }

    fn id(&self) -> Option<String> {
        self.attr("id")
    }

    fn has_class(&self, class: &str) -> bool {
        self.class_attr()
            .is_some_and(|classes| classes.split_ascii_whitespace().any(|token| token == class))
    }

    fn class_attr(&self) -> Option<String> {
        self.attr("class")
    }

    fn attribute(&self, name: &str) -> Option<String> {
        self.attr(name)
    }

    fn attribute_namespace(&self, name: &str) -> String {
        // The trait reports one namespace per name, so an attribute that exists in no
        // namespace wins over a same-local-name namespaced twin.
        self.document
            .attribute_pairs_ns(self.slot)
            .ok()
            .into_iter()
            .flatten()
            .find(|attribute| attribute.name == name || attribute.local_name == name)
            .and_then(|attribute| attribute.namespace)
            .unwrap_or_default()
    }

    fn parent_element(&self) -> Option<Self> {
        let parent = self.document.parent(self.slot).ok().flatten()?;
        is_element(self.document, parent).then(|| Self::new(self.document, parent))
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        self.sibling_element(false)
    }

    fn next_sibling_element(&self) -> Option<Self> {
        self.sibling_element(true)
    }

    fn first_child_element(&self) -> Option<Self> {
        self.child_element()
    }

    fn is_empty_element(&self) -> bool {
        // `:empty` looks at every child node, so a text or comment child defeats it.
        self.document
            .first_child(self.slot)
            .ok()
            .flatten()
            .is_none()
    }

    fn is_root(&self) -> bool {
        self.document
            .parent(self.slot)
            .ok()
            .flatten()
            .is_some_and(|parent| {
                self.document
                    .node_type(parent)
                    .is_ok_and(|node_type| node_type == NODE_TYPE_DOCUMENT)
            })
    }

    fn state(&self) -> ElementState {
        // Spec: WHATWG HTML §4.5.1.1 — `:any-link` matches `a`, `area`, and `link` with an
        // `href` attribute.
        let link = matches!(
            self.document.element_local_name(self.slot).ok(),
            Some("a" | "area" | "link")
        ) && self.attr("href").is_some();
        let focus = self.document.focused_element() == Some(self.slot);
        ElementState {
            link,
            placeholder_shown: self.document.placeholder_shown(self.slot).unwrap_or(false),
            focus,
            ..ElementState::default()
        }
    }

    fn lang(&self) -> Option<String> {
        // WHATWG HTML §4.6.7 uses `lang`; XML uses `xml:lang`. The matcher walks ancestors.
        self.attr("lang").or_else(|| self.attr("xml:lang"))
    }

    fn directionality(&self) -> String {
        // WHATWG HTML §3.2.6.4: `dir` is inherited. `dir=auto` is resolved from the
        // element's first strong character, which needs the bidi milestone; until then it
        // falls through to the inherited direction rather than guessing from byte order.
        let mut current = Some(*self);
        while let Some(element) = current {
            match element.attr("dir") {
                Some(dir) if dir.eq_ignore_ascii_case("rtl") => return "rtl".to_owned(),
                Some(dir) if dir.eq_ignore_ascii_case("ltr") => return "ltr".to_owned(),
                _ => current = element.parent_element(),
            }
        }
        "ltr".to_owned()
    }

    fn style_attribute(&self) -> Option<String> {
        // CSS Cascade 5 §6.1 criterion 3: inline declarations are element-attached cascade
        // participants. The resolver must see them on ancestors too, because their custom
        // properties inherit.
        self.attr("style")
    }
}
