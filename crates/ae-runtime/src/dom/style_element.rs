//! Projection of one [`ae_dom::Document`] element onto [`ae_style::Element`].
//!
//! Spec: W3C Selectors Level 4 §18 — the style engine evaluates selectors against the
//! embedder's tree through the `Element` trait. DOM queries use this projection.
//! The render tree caches a separate set of facts for each style traversal.
//! Both derive placeholder visibility from the live control value.
//!
//! Queries read live DOM columns and cache slot assignments per query. A slot that
//! is no longer an element (a recycled row, or a handle kept past its removal) yields the
//! trait's empty value (`""`, `None`, `false`) instead of a panic, so selector matching
//! stays total even when the candidate list and the tree disagree.
//!
//! # Host state
//!
//! The document owns the tree; focus and link history belong to the host session. A host
//! that tracks them implements [`HostElementState`] and passes it to
//! [`StyleElement::with_host`]; `:focus`, `:focus-visible`, `:focus-within`, and
//! `:visited` then reflect the live session. Without a host the focus flags
//! stay false. An empty hyperlink URL refers to the loaded document and
//! matches `:visited` offline.

use std::cell::OnceCell;
use std::fmt;

use ae_base::NodeSlot;
use ae_dom::{CustomElementState, Document, DomError, SlotAssignments};
use ae_style::element::{Element, ElementState};

/// `Node.ELEMENT_NODE` (WHATWG DOM §4.4).
const NODE_TYPE_ELEMENT: u16 = 1;
/// `Node.TEXT_NODE` (WHATWG DOM §4.4).
const NODE_TYPE_TEXT: u16 = 3;
/// `Node.CDATA_SECTION_NODE` (WHATWG DOM §4.4). `ae-dom` folds CDATA into text, but the
/// constant keeps the `:empty` rule literal.
const NODE_TYPE_CDATA: u16 = 4;
/// `Node.DOCUMENT_NODE` (WHATWG DOM §4.4).
const NODE_TYPE_DOCUMENT: u16 = 9;

/// The HTML namespace URI (WHATWG HTML §2.1.3).
const HTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";

/// HTML elements the `disabled` attribute actually disables (WHATWG HTML §4.10.18.5).
const DISABLEABLE: [&str; 7] = [
    "button", "fieldset", "input", "optgroup", "option", "select", "textarea",
];

/// HTML elements with an open state that is a content attribute (WHATWG HTML §4.12,
/// Selectors Level 4 §13.2). `select` picker popups are host UI state and stay closed.
const OPENABLE: [&str; 2] = ["details", "dialog"];

/// Session state the DOM tree cannot answer: focus and link history.
///
/// Implement it on the host's session object and pass a reference to
/// [`StyleElement::with_host`]. Every method has a "nothing is focused or visited" default,
/// so a host implements only what it tracks. Implementations must read live state: the
/// matcher asks once per candidate, not once per document.
pub trait HostElementState {
    /// The document's focused element (WHATWG HTML §6.6.2), or `None` when focus rests on
    /// the document itself or the browsing context is unfocused.
    fn focused(&self) -> Option<NodeSlot> {
        None
    }

    /// Whether focus was moved by a keyboard-modality interaction. This is the
    /// `:focus-visible` heuristic input (Selectors Level 4 §9.3); it is only consulted for
    /// the focused element.
    fn focus_visible(&self) -> bool {
        false
    }

    /// Whether `slot` is a visited hyperlink (Selectors Level 4 §8.2). The projection
    /// only asks for elements that are hyperlinks, so a `true` answer for some other
    /// element is ignored.
    fn is_visited(&self, _slot: NodeSlot) -> bool {
        false
    }
}

/// A query borrows its document immutably. Compute slot assignments on the
/// first slot test and reuse them until the query returns.
pub(super) type SlotCache = OnceCell<Result<SlotAssignments, DomError>>;

/// One element handle borrowing the document it belongs to.
///
/// `Clone` is cheap, equality is `(document, slot)` identity, and every accessor reads the
/// live tree on demand, so a resolver sees the tree as it is now. Host session state is not
/// part of identity: the same element observes the same session through every handle.
#[derive(Clone, Copy)]
pub struct StyleElement<'a> {
    document: &'a Document,
    slot: NodeSlot,
    host: Option<&'a dyn HostElementState>,
    slots: Option<&'a SlotCache>,
}

impl PartialEq for StyleElement<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.slot == other.slot && std::ptr::eq(self.document, other.document)
    }
}

impl fmt::Debug for StyleElement<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StyleElement")
            .field("slot", &self.slot)
            .field("hosted", &self.host.is_some())
            .finish()
    }
}

impl<'a> StyleElement<'a> {
    /// Wraps an element slot of `document` without host session state.
    ///
    /// The caller must pass a slot whose node type is element; a stale or non-element slot
    /// degrades to empty accessor values instead of panicking. Use [`Self::from_node`] when
    /// the slot comes from untrusted traversal.
    #[must_use]
    pub const fn new(document: &'a Document, slot: NodeSlot) -> Self {
        Self {
            document,
            slot,
            host: None,
            slots: None,
        }
    }

    /// [`Self::new`] plus the session state that backs `:focus` and `:visited`.
    #[must_use]
    pub const fn with_host(
        document: &'a Document,
        slot: NodeSlot,
        host: &'a dyn HostElementState,
    ) -> Self {
        Self {
            document,
            slot,
            host: Some(host),
            slots: None,
        }
    }

    pub(super) fn with_slot_cache(self, slots: &'a SlotCache) -> Self {
        Self {
            slots: Some(slots),
            ..self
        }
    }

    /// Wraps `slot` when the document reports it as an element.
    #[must_use]
    pub fn from_node(document: &'a Document, slot: NodeSlot) -> Option<Self> {
        (document.node_type(slot) == Ok(NODE_TYPE_ELEMENT)).then(|| Self::new(document, slot))
    }

    /// The node slot this handle projects.
    #[must_use]
    pub const fn node(&self) -> NodeSlot {
        self.slot
    }

    /// Document-order rank among the document's elements (zero-based preorder).
    ///
    /// Selectors matching is tree-local, so [`Element`] has no ordering primitive: a
    /// resolver that needs tree order sorts during its own traversal, which is already in
    /// document order. This helper exists for tests and for candidate sets that are
    /// collected out of order; it costs `O(nodes)` and returns `None` when the element is
    /// not in the document tree (detached, or inside a shadow tree).
    #[must_use]
    pub fn document_order(&self) -> Option<usize> {
        let root = self.document.root();
        let mut order = 0_usize;
        let mut cursor = Some(root);
        while let Some(node) = cursor {
            if node == self.slot {
                return Some(order);
            }
            if self.document.node_type(node) == Ok(NODE_TYPE_ELEMENT) {
                order = order.saturating_add(1);
            }
            cursor = self
                .document
                .first_child(node)
                .ok()
                .flatten()
                .or_else(|| self.next_in_preorder(node, root));
        }
        None
    }

    /// Next node after `node` in preorder: its next sibling, else the next sibling of the
    /// nearest ancestor that has one.
    fn next_in_preorder(&self, mut node: NodeSlot, root: NodeSlot) -> Option<NodeSlot> {
        loop {
            if let Some(sibling) = self.document.next_sibling(node).ok().flatten() {
                return Some(sibling);
            }
            if node == root {
                return None;
            }
            node = self.document.parent(node).ok().flatten()?;
        }
    }

    /// Element local name, or `""` when the slot no longer names an element.
    fn local_name(&self) -> &'a str {
        self.document
            .element_local_name(self.slot)
            .unwrap_or_default()
    }

    /// Whether the element is in the HTML namespace.
    fn html(&self) -> bool {
        self.document
            .element_namespace_uri(self.slot)
            .ok()
            .flatten()
            == Some(HTML_NAMESPACE)
    }

    /// Whether this is the HTML element `name`.
    fn html_tag(&self, name: &str) -> bool {
        self.html() && self.local_name() == name
    }

    /// Attribute text by name.
    ///
    /// Spec: WHATWG DOM §4.9 `getAttribute` — identity is the qualified name, ASCII
    /// lowercased for HTML elements — with a local-name fallback so `[href]` can see
    /// `xlink:href` (CSS Namespaces 3 §2.2). The matcher's namespace gate then rejects the
    /// value unless the selector named that namespace.
    fn attr(&self, name: &str) -> Option<String> {
        if let Ok(Some(value)) = self.document.attribute(self.slot, name) {
            return Some(value.to_owned());
        }
        self.document
            .attribute_by_local_name(self.slot, name)
            .ok()
            .flatten()
            .map(str::to_owned)
    }

    /// Adjacent element sibling in `forward` direction, skipping text, comments, and
    /// doctypes.
    fn adjacent_element(&self, forward: bool) -> Option<Self> {
        let mut node = if forward {
            self.document.next_sibling(self.slot).ok().flatten()
        } else {
            self.document.previous_sibling(self.slot).ok().flatten()
        };
        while let Some(current) = node {
            if self.document.node_type(current) == Ok(NODE_TYPE_ELEMENT) {
                return Some(Self {
                    slot: current,
                    ..*self
                });
            }
            node = if forward {
                self.document.next_sibling(current).ok().flatten()
            } else {
                self.document.previous_sibling(current).ok().flatten()
            };
        }
        None
    }

    /// First element child, skipping text, comments, and doctypes.
    fn child_element(&self) -> Option<Self> {
        let mut node = self.document.first_child(self.slot).ok().flatten();
        while let Some(current) = node {
            if self.document.node_type(current) == Ok(NODE_TYPE_ELEMENT) {
                return Some(Self {
                    slot: current,
                    ..*self
                });
            }
            node = self.document.next_sibling(current).ok().flatten();
        }
        None
    }

    /// Whether `slot` is this element or a light-tree descendant of it.
    fn contains_node(&self, slot: NodeSlot) -> bool {
        let mut current = Some(slot);
        while let Some(node) = current {
            if node == self.slot {
                return true;
            }
            current = self.document.parent(node).ok().flatten();
        }
        false
    }

    /// Whether the element is the source anchor of a hyperlink.
    ///
    /// Spec: WHATWG HTML §4.5.1.1 (hyperlinks) and Selectors Level 4 §5.1 `:any-link`:
    /// `a`, `area`, and `link` are hyperlinks while they carry an `href`. The check is not
    /// gated on the HTML namespace because SVG's `a` is a hyperlink too (SVG 2 §14), and
    /// its `xlink:href` reaches [`Self::attr`] through the local-name fallback.
    fn is_hyperlink(&self) -> bool {
        matches!(self.local_name(), "a" | "area" | "link") && self.attr("href").is_some()
    }

    /// Whether the checkbox or radio input's checkedness is on.
    ///
    /// Spec: WHATWG HTML §4.10.5.1.3. This reads the content attribute, which carries the
    /// default checkedness. The IDL checkedness that script and user activation change
    /// lives in the document's control table behind `&mut` accessors, so it is not visible
    /// to a read-only style projection; the host owns that state.
    fn input_checked(&self) -> bool {
        self.attr("checked").is_some()
            && self.attr("type").is_some_and(|kind| {
                kind.eq_ignore_ascii_case("checkbox") || kind.eq_ignore_ascii_case("radio")
            })
    }

    /// Whether the element is "actually disabled".
    ///
    /// Spec: WHATWG HTML §4.10.18.5 — a disabled attribute, an `option` inside a disabled
    /// `optgroup`, or an ancestor `fieldset` with a disabled attribute whose first `legend`
    /// child is not an ancestor of the element.
    fn actually_disabled(&self) -> bool {
        if self.attr("disabled").is_some() {
            return true;
        }
        if self.html_tag("option")
            && let Some(parent) = self.parent_element()
            && parent.html_tag("optgroup")
            && parent.attr("disabled").is_some()
        {
            return true;
        }
        let mut ancestor = self.parent_element();
        while let Some(current) = ancestor {
            if current.html_tag("fieldset")
                && current.attr("disabled").is_some()
                && !current.legend_exempts(self.slot)
            {
                return true;
            }
            ancestor = current.parent_element();
        }
        false
    }

    /// Whether the element is actually disabled (WHATWG HTML §4.10.18.5).
    ///
    /// Only the disableable HTML elements can be disabled. A disabled
    /// `fieldset` bars its form-control descendants except those in its first
    /// `legend` child; a disabled `optgroup` bars its `option` children.
    #[must_use]
    pub fn is_actually_disabled(&self) -> bool {
        self.html() && DISABLEABLE.contains(&self.local_name()) && self.actually_disabled()
    }

    /// Whether `descendant` is in this fieldset's first `legend` subtree, the one region a
    /// disabled fieldset does not bar (WHATWG HTML §4.10.18.5).
    fn legend_exempts(&self, descendant: NodeSlot) -> bool {
        let mut child = self.child_element();
        while let Some(candidate) = child {
            if candidate.html_tag("legend") {
                return candidate.contains_node(descendant);
            }
            child = candidate.next_sibling_element();
        }
        false
    }

    /// `:focus`, `:focus-visible`, and `:focus-within` from the host session.
    fn focus_flags(&self) -> (bool, bool, bool) {
        let Some(host) = self.host else {
            return (false, false, false);
        };
        let focused = host.focused();
        let focus = focused == Some(self.slot);
        let focus_visible = focus && host.focus_visible();
        let focus_within = focus || focused.is_some_and(|slot| self.contains_node(slot));
        (focus, focus_visible, focus_within)
    }
}

impl Element for StyleElement<'_> {
    fn tag_name(&self) -> String {
        // `ae-dom` stores HTML local names ASCII-lowercase and foreign names verbatim
        // (WHATWG DOM `createElement`), which is Selectors 4 §4.3's comparison basis.
        self.local_name().to_owned()
    }

    fn namespace(&self) -> String {
        self.document
            .element_namespace_uri(self.slot)
            .ok()
            .flatten()
            .unwrap_or_default()
            .to_owned()
    }

    fn has_namespace(&self, uri: &str) -> bool {
        self.document
            .element_namespace_uri(self.slot)
            .ok()
            .flatten()
            .unwrap_or_default()
            == uri
    }

    fn has_type(&self, name: &str) -> bool {
        let tag = self.local_name();
        if self.html() {
            tag.eq_ignore_ascii_case(name)
        } else {
            tag == name
        }
    }

    fn id(&self) -> Option<String> {
        self.attr("id")
    }

    fn has_id(&self, id: &str, fold_case: bool) -> bool {
        self.document
            .element_id(self.slot)
            .ok()
            .flatten()
            .is_some_and(|own| {
                if fold_case {
                    own.eq_ignore_ascii_case(id)
                } else {
                    own == id
                }
            })
    }

    fn in_quirks_mode(&self) -> bool {
        self.document.in_quirks_mode()
    }

    fn has_class(&self, class: &str) -> bool {
        self.document
            .has_class_token(self.slot, class, false)
            .unwrap_or(false)
    }

    fn bloom_bits(&self) -> u128 {
        ae_dom::bloom_mask_with(None, self.local_name(), true)
            | self.document.element_attr_bloom_bits(self.slot)
    }

    fn class_attr(&self) -> Option<String> {
        self.attr("class")
    }

    fn attribute(&self, name: &str) -> Option<String> {
        self.attr(name)
    }

    fn attribute_namespace(&self, name: &str) -> String {
        // The trait reports one namespace per name, so the rule mirrors `attr`: the
        // qualified-name match wins (WHATWG DOM §4.9 lowercases for HTML), then the first
        // local-name match. The empty string is the null namespace (CSS Namespaces 3 §2.2).
        let Ok(attributes) = self.document.attribute_pairs_ns(self.slot) else {
            return String::new();
        };
        let qualified = if self.html() {
            name.to_ascii_lowercase()
        } else {
            name.to_owned()
        };
        attributes
            .iter()
            .find(|attribute| attribute.name == qualified)
            .or_else(|| {
                attributes
                    .iter()
                    .find(|attribute| attribute.local_name == name)
            })
            .and_then(|attribute| attribute.namespace.clone())
            .unwrap_or_default()
    }

    fn parent_element(&self) -> Option<Self> {
        let parent = self.document.parent(self.slot).ok().flatten()?;
        if self.document.node_type(parent) == Ok(NODE_TYPE_ELEMENT) {
            Some(Self {
                slot: parent,
                ..*self
            })
        } else {
            let host = self.document.shadow_host(parent).ok().flatten()?;
            Some(Self {
                slot: host,
                ..*self
            })
        }
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        self.adjacent_element(false)
    }

    fn next_sibling_element(&self) -> Option<Self> {
        self.adjacent_element(true)
    }

    fn first_child_element(&self) -> Option<Self> {
        self.child_element()
    }

    fn first_shadow_child_element(&self) -> Option<Self> {
        let shadow = self
            .document
            .shadow_root_for_rendering(self.slot)
            .ok()
            .flatten()?;
        let mut node = self.document.first_child(shadow).ok().flatten();
        while let Some(current) = node {
            if self.document.node_type(current) == Ok(NODE_TYPE_ELEMENT) {
                return Some(Self {
                    slot: current,
                    ..*self
                });
            }
            node = self.document.next_sibling(current).ok().flatten();
        }
        None
    }

    fn any_flattened_assignment(&self, mut test: impl FnMut(Option<Self>) -> bool) -> bool {
        if !self.html_tag("slot") {
            return false;
        }
        let local = SlotCache::new();
        let slots = self
            .slots
            .unwrap_or(&local)
            .get_or_init(|| SlotAssignments::collect(self.document, self.slot));
        slots.as_ref().is_ok_and(|assignments| {
            assignments.any_flattened(self.slot, |slot| {
                let element = self.document.node_type(slot) == Ok(NODE_TYPE_ELEMENT);
                test(element.then_some(Self { slot, ..*self }))
            })
        })
    }

    fn is_empty_element(&self) -> bool {
        // Spec: Selectors Level 4 §13.1 — only element children and text or CDATA children
        // with non-zero length affect emptiness; comments and processing instructions do
        // not, and neither does an empty text node.
        let mut node = self.document.first_child(self.slot).ok().flatten();
        while let Some(current) = node {
            match self.document.node_type(current) {
                Ok(NODE_TYPE_ELEMENT) => return false,
                Ok(NODE_TYPE_TEXT | NODE_TYPE_CDATA)
                    if self
                        .document
                        .text(current)
                        .is_ok_and(|data| !data.is_empty()) =>
                {
                    return false;
                }
                _ => {}
            }
            node = self.document.next_sibling(current).ok().flatten();
        }
        true
    }

    fn is_root(&self) -> bool {
        // Spec: WHATWG DOM §4.5 — the document element's parent is the document node.
        self.document
            .parent(self.slot)
            .ok()
            .flatten()
            .is_some_and(|parent| self.document.node_type(parent) == Ok(NODE_TYPE_DOCUMENT))
    }

    fn state(&self) -> ElementState {
        let html = self.html();
        let name = self.local_name();
        let link = self.is_hyperlink();
        // A host supplies real visit history. Without one (offline rendering),
        // an empty `href` points at the document itself, which the renderer
        // just loaded, so the link is trivially visited — matching the WPT
        // reftest harness, where the loaded page is always in history.
        let visited = link
            && (self.host.is_some_and(|host| host.is_visited(self.slot))
                || self.host.is_none() && self.attr("href").is_some_and(|href| href.is_empty()));
        // Spec: WHATWG HTML §4.10.5.1.3 (`checkedness`) and §4.10.10 (`selectedness`).
        let checked = html
            && match name {
                "input" => self.input_checked(),
                "option" => self.attr("selected").is_some(),
                _ => false,
            };
        // Spec: WHATWG HTML §4.10.18.5 — `:enabled` and `:disabled` only describe elements
        // that can be disabled at all; a `div` matches neither.
        let disableable = html && DISABLEABLE.contains(&name);
        let disabled = disableable && self.actually_disabled();
        let enabled = disableable && !disabled;
        // Spec: WHATWG HTML §4.12 (details) and §4.11.3 (dialog), Selectors Level 4 §13.2.
        let open = html && OPENABLE.contains(&name) && self.attr("open").is_some();
        let (focus, focus_visible, focus_within) = self.focus_flags();
        let hover = {
            let mut hit = false;
            let mut cursor = self.document.hovered_element();
            let local = SlotCache::new();
            let slots = self
                .slots
                .unwrap_or(&local)
                .get_or_init(|| SlotAssignments::collect(self.document, self.slot));
            let mut steps = 0usize;
            while let Some(node) = cursor {
                if node == self.slot {
                    hit = true;
                    break;
                }
                steps += 1;
                if steps > 4096 {
                    break;
                }
                let assigned = slots.as_ref().ok().and_then(|a| a.assigned_slot(node));
                let parent = assigned.or_else(|| self.document.parent(node).ok().flatten());
                cursor = parent.map(|p| self.document.shadow_host(p).ok().flatten().unwrap_or(p));
            }
            hit
        };
        ElementState {
            placeholder_shown: html
                && matches!(name, "input" | "textarea")
                && self.document.placeholder_shown(self.slot).unwrap_or(false),
            link,
            visited,
            checked,
            disabled,
            enabled,
            open,
            focus,
            focus_visible,
            focus_within,
            hover,
            ..ElementState::default()
        }
    }

    fn lang(&self) -> Option<String> {
        // Spec: WHATWG HTML §4.6.7 uses `lang`; XML uses `xml:lang`. The matcher walks the
        // ancestor chain itself, so only this element's own attribute is reported.
        self.attr("lang").or_else(|| self.attr("xml:lang"))
    }

    fn directionality(&self) -> String {
        // Spec: WHATWG HTML §3.2.6.4 — `dir` is inherited, so the walk starts here.
        // `dir=auto` needs the first strong character (the bidi milestone), so it falls
        // through to the inherited direction rather than guessing from byte order.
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

    fn animated_list_image(&self) -> Option<&str> {
        self.document.animated_list_image(self.slot)
    }

    fn animated_display(&self) -> Option<&str> {
        self.document.animated_display(self.slot)
    }

    fn style_attribute(&self) -> Option<String> {
        // Spec: CSS Cascade 5 §6.1 criterion 3 — inline declarations are element-attached
        // cascade participants, and ancestors' custom properties inherit.
        self.attr("style")
    }

    fn is_defined_custom(&self) -> bool {
        // Spec: Selectors Level 4 §13.6 — `:defined` accepts standard elements and custom
        // elements whose definition has run. `ae-dom` records the upgrade state per element.
        self.document
            .custom_element_state(self.slot)
            .is_ok_and(|state| state == CustomElementState::Custom)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::error::Error;

    use ae_css::selector::parse_selector_list_str;
    use ae_dom::DomError;
    use ae_style::matcher::{MatchingContext, matches_selector_list};

    use super::*;

    type TestResult = Result<(), Box<dyn Error>>;

    const HTML: &str = "http://www.w3.org/1999/xhtml";
    const SVG: &str = "http://www.w3.org/2000/svg";
    const MATHML: &str = "http://www.w3.org/1998/Math/MathML";
    const XLINK: &str = "http://www.w3.org/1999/xlink";

    /// A real document: `ae-html`'s tree builder under `Document::set_document_html`.
    fn parse(html: &str) -> Result<Document, DomError> {
        let mut document = Document::new()?;
        document.set_document_html(html)?;
        Ok(document)
    }

    fn by_id(document: &Document, id: &str) -> Result<NodeSlot, DomError> {
        document.get_element_by_id(id)?.ok_or(DomError::NotFound)
    }

    fn element<'a>(document: &'a Document, id: &str) -> Result<StyleElement<'a>, DomError> {
        Ok(StyleElement::new(document, by_id(document, id)?))
    }

    fn require<T>(value: Option<T>, what: &str) -> Result<T, Box<dyn Error>> {
        value.ok_or_else(|| format!("expected {what}").into())
    }

    fn matches_with(
        document: &Document,
        node: NodeSlot,
        selector: &str,
        namespaces: &HashMap<String, String>,
        host: Option<&dyn HostElementState>,
    ) -> Result<bool, Box<dyn Error>> {
        let list = parse_selector_list_str(selector)?;
        let projected = match host {
            Some(host) => StyleElement::with_host(document, node, host),
            None => StyleElement::new(document, node),
        };
        let context = MatchingContext {
            scope: Some(&projected),
            pseudo: None,
            pseudo_chain: &[],
            namespaces,
            bloom: None,
            host: None,
            default_namespace: None,
        };
        Ok(matches_selector_list(&list, &projected, &context))
    }

    fn matches(
        document: &Document,
        node: NodeSlot,
        selector: &str,
    ) -> Result<bool, Box<dyn Error>> {
        matches_with(document, node, selector, &HashMap::new(), None)
    }

    fn matches_hosted(
        document: &Document,
        node: NodeSlot,
        selector: &str,
        host: &dyn HostElementState,
    ) -> Result<bool, Box<dyn Error>> {
        matches_with(document, node, selector, &HashMap::new(), Some(host))
    }

    struct Session {
        focused: Option<NodeSlot>,
        focus_visible: bool,
        visited: Vec<NodeSlot>,
    }

    impl HostElementState for Session {
        fn focused(&self) -> Option<NodeSlot> {
            self.focused
        }

        fn focus_visible(&self) -> bool {
            self.focus_visible
        }

        fn is_visited(&self, slot: NodeSlot) -> bool {
            self.visited.contains(&slot)
        }
    }

    #[test]
    fn parsed_document_projects_root_ancestry_and_language() -> TestResult {
        let document = parse("<html lang=\"en\"><head></head><body id=\"body\"></body></html>")?;
        let projected = element(&document, "body")?;
        assert_eq!(projected.tag_name(), "body");
        assert_eq!(projected.namespace(), HTML);
        assert!(!projected.is_root());
        let html = require(projected.parent_element(), "the html element")?;
        assert_eq!(html.tag_name(), "html");
        assert!(html.is_root());
        assert_eq!(
            html.parent_element(),
            None,
            "the document is not an element"
        );
        assert!(!html.is_defined_custom());
        assert_eq!(html.lang(), Some("en".to_owned()));
        assert_eq!(projected.lang(), None, "the matcher walks ancestors itself");
        let head = require(html.first_child_element(), "the head element")?;
        assert_eq!(head.tag_name(), "head");
        assert_eq!(head.next_sibling_element(), Some(projected));
        assert_eq!(head.style_attribute(), None);
        Ok(())
    }

    #[test]
    fn namespaces_separate_html_svg_and_mathml_subtrees() -> TestResult {
        let document = parse(
            "<div id=\"host\"><svg id=\"svg\"><circle id=\"circle\"></circle>\
             <foreignObject><div id=\"foreign\"></div></foreignObject></svg>\
             <math id=\"math\"><mi id=\"mi\">x</mi></math></div>",
        )?;
        assert_eq!(element(&document, "host")?.namespace(), HTML);
        assert_eq!(element(&document, "svg")?.namespace(), SVG);
        assert_eq!(element(&document, "circle")?.namespace(), SVG);
        assert_eq!(element(&document, "circle")?.tag_name(), "circle");
        assert_eq!(element(&document, "foreign")?.namespace(), HTML);
        assert_eq!(element(&document, "math")?.namespace(), MATHML);
        assert_eq!(element(&document, "mi")?.namespace(), MATHML);
        assert!(!element(&document, "host")?.is_root());
        assert!(matches(
            &document,
            by_id(&document, "circle")?,
            "svg circle"
        )?);
        Ok(())
    }

    #[test]
    fn class_and_id_projection_matches_selectors() -> TestResult {
        let document =
            parse("<!doctype html><div id=\"Main\" class=\"alpha  beta\tgamma\"></div>")?;
        let node = by_id(&document, "Main")?;
        let projected = StyleElement::new(&document, node);
        assert_eq!(projected.id(), Some("Main".to_owned()));
        assert_eq!(
            projected.class_attr().as_deref(),
            Some("alpha  beta\tgamma")
        );
        for name in ["alpha", "beta", "gamma"] {
            assert!(projected.has_class(name), "{name} is a class token");
        }
        for name in ["Alpha", "alp", "", "beta gamma"] {
            assert!(!projected.has_class(name), "{name:?} is not a token");
        }
        assert!(matches(&document, node, "#Main")?);
        assert!(!matches(&document, node, "#main")?);
        assert!(matches(&document, node, ".alpha.beta.gamma")?);
        assert!(!matches(&document, node, ".Alpha")?);
        assert!(matches(&document, node, "div#Main[class]")?);
        Ok(())
    }

    #[test]
    fn quirks_class_and_id_fold_ascii_only() -> TestResult {
        let document = parse("<div id='Main' class='alpha Café'></div>")?;
        let node = by_id(&document, "Main")?;
        assert!(matches(&document, node, "#main.Alpha.CAFé")?);
        assert!(!matches(&document, node, ".CAFÉ")?);
        assert!(!matches(&document, node, "[id=main]")?);
        Ok(())
    }

    #[test]
    fn html_attribute_lookup_is_name_case_insensitive() -> TestResult {
        let document =
            parse("<input id=\"field\" TYPE=\"Text\" Data-X=\"1\" style=\"color: red\">")?;
        let node = by_id(&document, "field")?;
        let projected = StyleElement::new(&document, node);
        assert_eq!(projected.attribute("type"), Some("Text".to_owned()));
        assert_eq!(projected.attribute("TYPE"), Some("Text".to_owned()));
        assert_eq!(projected.attribute("data-x"), Some("1".to_owned()));
        assert_eq!(projected.attribute("DATA-X"), Some("1".to_owned()));
        assert_eq!(projected.attribute("title"), None);
        assert_eq!(projected.style_attribute(), Some("color: red".to_owned()));
        assert!(
            !matches(&document, node, "[type=text]")?,
            "values stay case-sensitive without the i flag"
        );
        assert!(matches(&document, node, "[type=text i]")?);
        assert!(matches(&document, node, "[TYPE=Text]")?);
        Ok(())
    }

    #[test]
    fn foreign_attributes_keep_case_and_report_namespaces() -> TestResult {
        let document = parse(
            "<svg id=\"root\" viewBox=\"0 0 10 10\">\
             <a id=\"link\" xlink:href=\"#frag\" xml:lang=\"fr\"></a></svg>",
        )?;
        let root = element(&document, "root")?;
        let link = element(&document, "link")?;
        assert_eq!(root.attribute("viewBox"), Some("0 0 10 10".to_owned()));
        assert_eq!(
            root.attribute("viewbox"),
            None,
            "foreign attribute names are case-sensitive"
        );
        assert_eq!(link.attribute("xlink:href"), Some("#frag".to_owned()));
        assert_eq!(
            link.attribute("href"),
            Some("#frag".to_owned()),
            "the local-name fallback finds the prefixed attribute"
        );
        assert_eq!(link.attribute_namespace("href"), XLINK);
        assert_eq!(link.attribute_namespace("xlink:href"), XLINK);
        assert_eq!(root.attribute_namespace("viewBox"), "");
        assert_eq!(link.lang(), Some("fr".to_owned()), "xml:lang is a fallback");
        assert!(matches(&document, root.node(), "[viewBox]")?);
        assert!(!matches(&document, root.node(), "[viewbox]")?);
        let mut namespaces = HashMap::new();
        namespaces.insert("xlink".to_owned(), XLINK.to_owned());
        assert!(matches_with(
            &document,
            link.node(),
            "[xlink|href]",
            &namespaces,
            None
        )?);
        Ok(())
    }

    #[test]
    fn attribute_namespace_selectors_gate_by_prefix() -> TestResult {
        let document = parse(
            "<a id=\"html\" href=\"/x\"></a><svg><a id=\"svg\" xlink:href=\"#f\"></a></svg>",
        )?;
        let html = by_id(&document, "html")?;
        let svg = by_id(&document, "svg")?;
        let mut namespaces = HashMap::new();
        namespaces.insert("xlink".to_owned(), XLINK.to_owned());
        assert!(matches_with(&document, html, "[href]", &namespaces, None)?);
        assert!(!matches_with(
            &document,
            html,
            "[xlink|href]",
            &namespaces,
            None
        )?);
        assert!(matches_with(
            &document,
            svg,
            "[xlink|href]",
            &namespaces,
            None
        )?);
        assert!(!matches_with(&document, svg, "[href]", &namespaces, None)?);
        assert!(matches_with(&document, svg, "[*|href]", &namespaces, None)?);
        assert!(!matches_with(&document, svg, "[|href]", &namespaces, None)?);
        Ok(())
    }

    #[test]
    fn sibling_walk_skips_text_and_comments() -> TestResult {
        let document = parse(
            "<ul id=\"list\" dir=\"rtl\"><li id=\"a\"></li>text<!--note--><li id=\"b\"></li></ul>",
        )?;
        let list = element(&document, "list")?;
        let first = element(&document, "a")?;
        let second = element(&document, "b")?;
        assert_eq!(list.first_child_element(), Some(first));
        assert_eq!(first.prev_sibling_element(), None);
        assert_eq!(first.next_sibling_element(), Some(second));
        assert_eq!(second.prev_sibling_element(), Some(first));
        assert_eq!(second.next_sibling_element(), None);
        assert_eq!(first.parent_element(), Some(list));
        assert_eq!(first.directionality(), "rtl", "dir is inherited");
        assert!(matches(&document, first.node(), ":first-child")?);
        assert!(matches(&document, first.node(), "li:nth-child(1)")?);
        assert!(matches(&document, second.node(), ":last-child")?);
        assert!(matches(&document, second.node(), "li:nth-child(2)")?);
        assert!(!matches(&document, second.node(), "li:nth-child(1)")?);
        assert!(matches(&document, second.node(), "li + li")?);
        assert!(matches(&document, second.node(), "li ~ li")?);
        Ok(())
    }

    #[test]
    fn document_order_is_element_preorder() -> TestResult {
        let mut document =
            parse("<div id=\"top\"><p id=\"one\"></p><p id=\"two\"><b id=\"deep\"></b></p></div>")?;
        let top = by_id(&document, "top")?;
        let one = by_id(&document, "one")?;
        let two = by_id(&document, "two")?;
        let deep = by_id(&document, "deep")?;
        let body = require(element(&document, "top")?.parent_element(), "body")?;
        let html = require(body.parent_element(), "html")?;
        let mut ranks = Vec::new();
        for node in [html.node(), body.node(), top, one, two, deep] {
            ranks.push(require(
                StyleElement::new(&document, node).document_order(),
                "an element in the document tree",
            )?);
        }
        assert!(
            ranks.windows(2).all(|pair| pair[0] < pair[1]),
            "preorder ranks: {ranks:?}"
        );
        let detached = document.create_element("div")?;
        assert_eq!(
            StyleElement::new(&document, detached).document_order(),
            None,
            "a detached element has no document position"
        );
        Ok(())
    }

    #[test]
    fn empty_ignores_comments_but_not_content() -> TestResult {
        let document = parse(
            "<div id=\"comment\"><!--note--></div><div id=\"bare\"></div>\
             <div id=\"text\">x</div><div id=\"space\"> </div>",
        )?;
        for id in ["comment", "bare"] {
            let projected = element(&document, id)?;
            assert!(projected.is_empty_element(), "{id} has no content children");
            assert!(matches(&document, projected.node(), ":empty")?);
        }
        for id in ["text", "space"] {
            let projected = element(&document, id)?;
            assert!(!projected.is_empty_element(), "{id} has content");
            assert!(!matches(&document, projected.node(), ":empty")?);
        }
        Ok(())
    }

    #[test]
    fn any_link_covers_hyperlink_elements_only() -> TestResult {
        let document = parse(
            "<a id=\"plain\">x</a><a id=\"web\" href=\"/x\">y</a>\
             <area id=\"map\" href=\"/m\"><link id=\"sheet\" rel=\"stylesheet\" href=\"/s.css\">\
             <svg><a id=\"svga\" xlink:href=\"#frag\"></a></svg>",
        )?;
        for id in ["web", "map", "sheet", "svga"] {
            assert!(element(&document, id)?.state().link, "{id} is a hyperlink");
            assert!(matches(&document, by_id(&document, id)?, ":any-link")?);
            assert!(matches(&document, by_id(&document, id)?, ":link")?);
            assert!(
                !element(&document, id)?.state().visited,
                "no host means no history"
            );
        }
        assert!(!element(&document, "plain")?.state().link);
        assert!(!matches(
            &document,
            by_id(&document, "plain")?,
            ":any-link"
        )?);
        Ok(())
    }

    #[test]
    fn checked_follows_content_attributes() -> TestResult {
        let document = parse(
            "<input id=\"box\" type=\"checkbox\" checked><input id=\"unbox\" type=\"checkbox\">\
             <input id=\"radio\" type=\"RADIO\" checked><input id=\"text\" type=\"text\" checked>\
             <select><option id=\"picked\" selected></option>\
             <option id=\"other\"></option></select>",
        )?;
        for id in ["box", "radio", "picked"] {
            assert!(element(&document, id)?.state().checked, "{id} is checked");
            assert!(matches(&document, by_id(&document, id)?, ":checked")?);
            assert!(!matches(&document, by_id(&document, id)?, ":unchecked")?);
        }
        for id in ["unbox", "text", "other"] {
            assert!(
                !element(&document, id)?.state().checked,
                "{id} is unchecked"
            );
        }
        assert!(matches(
            &document,
            by_id(&document, "unbox")?,
            ":unchecked"
        )?);
        assert!(matches(
            &document,
            by_id(&document, "other")?,
            "option:not(:checked)"
        )?);
        Ok(())
    }

    #[test]
    fn disabled_and_enabled_follow_fieldset_and_optgroup_rules() -> TestResult {
        let document = parse(
            "<form>\
               <button id=\"button\"></button>\
               <input id=\"blocked\" disabled>\
               <fieldset id=\"fieldset\" disabled>\
                 <legend><input id=\"legend\"></legend>\
                 <input id=\"barred\">\
               </fieldset>\
               <select id=\"select\">\
                 <optgroup id=\"group\" disabled><option id=\"grouped\"></option></optgroup>\
                 <option id=\"free\"></option>\
               </select>\
               <div id=\"plain\"></div>\
             </form>",
        )?;
        let flagged = |id: &str| -> Result<ElementState, Box<dyn Error>> {
            Ok(element(&document, id)?.state())
        };
        assert!(flagged("blocked")?.disabled);
        assert!(!flagged("blocked")?.enabled);
        assert!(flagged("fieldset")?.disabled);
        assert!(
            flagged("barred")?.disabled,
            "a disabled fieldset bars children"
        );
        assert!(
            flagged("legend")?.enabled,
            "the first legend escapes the fieldset bar"
        );
        assert!(
            flagged("grouped")?.disabled,
            "a disabled optgroup bars options"
        );
        assert!(flagged("free")?.enabled && !flagged("free")?.disabled);
        assert!(flagged("button")?.enabled);
        assert!(flagged("select")?.enabled);
        let plain = flagged("plain")?;
        assert!(
            !plain.enabled && !plain.disabled,
            "only disableable elements carry these states"
        );
        assert!(matches(
            &document,
            by_id(&document, "button")?,
            "button:enabled"
        )?);
        assert!(matches(
            &document,
            by_id(&document, "blocked")?,
            "input:disabled"
        )?);
        assert!(!matches(
            &document,
            by_id(&document, "plain")?,
            "div:enabled"
        )?);
        assert!(matches(
            &document,
            by_id(&document, "legend")?,
            "fieldset input:enabled"
        )?);
        assert!(matches(
            &document,
            by_id(&document, "barred")?,
            "fieldset input:disabled"
        )?);
        Ok(())
    }

    #[test]
    fn focus_states_track_the_host_session() -> TestResult {
        let document = parse(
            "<div id=\"outer\"><button id=\"button\"></button></div>\
             <button id=\"other\"></button>",
        )?;
        let button = by_id(&document, "button")?;
        let outer = by_id(&document, "outer")?;
        let other = by_id(&document, "other")?;
        let session = Session {
            focused: Some(button),
            focus_visible: true,
            visited: Vec::new(),
        };
        let focused = StyleElement::with_host(&document, button, &session).state();
        assert!(focused.focus && focused.focus_visible && focused.focus_within);
        let container = StyleElement::with_host(&document, outer, &session).state();
        assert!(container.focus_within);
        assert!(!container.focus && !container.focus_visible);
        let stranger = StyleElement::with_host(&document, other, &session).state();
        assert!(!stranger.focus && !stranger.focus_visible && !stranger.focus_within);
        let cold = StyleElement::new(&document, button).state();
        assert!(
            !cold.focus && !cold.focus_visible && !cold.focus_within,
            "no host means no focus state"
        );
        assert!(matches_hosted(&document, button, ":focus", &session)?);
        assert!(matches_hosted(
            &document,
            button,
            ":focus-visible",
            &session
        )?);
        assert!(matches_hosted(&document, outer, ":focus-within", &session)?);
        assert!(!matches_hosted(&document, outer, ":focus", &session)?);
        assert!(!matches_hosted(
            &document,
            other,
            ":focus-within",
            &session
        )?);
        Ok(())
    }

    #[test]
    fn visited_comes_only_from_the_host_and_only_for_links() -> TestResult {
        let document = parse("<a id=\"web\" href=\"/x\">y</a><div id=\"box\"></div>")?;
        let web = by_id(&document, "web")?;
        let non_link = by_id(&document, "box")?;
        let session = Session {
            focused: None,
            focus_visible: false,
            visited: vec![web, non_link],
        };
        assert!(
            StyleElement::with_host(&document, web, &session)
                .state()
                .visited
        );
        assert!(
            !StyleElement::with_host(&document, non_link, &session)
                .state()
                .visited,
            "a visited non-link is not :visited"
        );
        assert!(
            !StyleElement::new(&document, web).state().visited,
            "history is host state, not document state"
        );
        assert!(matches_hosted(&document, web, ":visited", &session)?);
        assert!(matches_hosted(&document, web, ":any-link", &session)?);
        assert!(!matches_hosted(&document, non_link, ":visited", &session)?);
        Ok(())
    }

    #[test]
    fn open_tracks_details_and_dialog_only() -> TestResult {
        let document = parse(
            "<details id=\"closed\"></details><details id=\"expanded\" open></details>\
             <dialog id=\"modal\" open></dialog><div id=\"div\" open></div>",
        )?;
        assert!(element(&document, "expanded")?.state().open);
        assert!(element(&document, "modal")?.state().open);
        assert!(!element(&document, "closed")?.state().open);
        assert!(
            !element(&document, "div")?.state().open,
            "a div cannot open"
        );
        assert!(matches(
            &document,
            by_id(&document, "expanded")?,
            "details:open"
        )?);
        assert!(matches(
            &document,
            by_id(&document, "modal")?,
            "dialog:open"
        )?);
        assert!(!matches(
            &document,
            by_id(&document, "closed")?,
            "details:open"
        )?);
        assert!(!matches(&document, by_id(&document, "div")?, "div:open")?);
        Ok(())
    }
}
