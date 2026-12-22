//! Projection of one [`ae_dom::Document`] node onto [`ae_style::Element`].
//!
//! Spec: W3C Selectors Level 4 §18 — the style engine evaluates selectors against the
//! embedder's tree through the `Element` trait. This module is that adapter for `ae-dom`.
//! It mirrors the selector-query adapter the runtime already uses and adds the two pieces
//! the cascade needs from a render tree: the inline `style` attribute and attribute
//! namespaces.
//!
//! # Why the reads are snapshotted
//!
//! Even when a scoped build reuses its computed parent style, the resolver
//! projects ancestors repeatedly. The ancestor Bloom filter alone re-reads
//! `tag_name`, `id`, and `class_attr` for every ancestor of every call, and rule matching
//! re-reads whatever the selectors name. Each of those reads is a `ae-dom` lookup that
//! lowercases the queried attribute name, scans the element's attribute span, and — when
//! the name is absent — clones every attribute of the element for the local-name fallback.
//!
//! A build borrows the document immutably, so one snapshot per [`NodeSlot`] answers every
//! later read for that element with the same value. [`FactCache`] holds those snapshots,
//! taken on first use, so an element projected `s` times (once per resolve body in its
//! subtree) is read from the DOM once and answers `s` times. It changes no observable
//! projection behaviour, only when the DOM is read.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use ae_base::NodeSlot;
use ae_dom::{Document, SlotAssignments};
use ae_style::element::{Element, ElementState};

use crate::walk::is_element;

/// `Node.DOCUMENT_NODE` (WHATWG DOM §4.4).
const NODE_TYPE_DOCUMENT: u16 = 9;

/// HTML namespace URI (WHATWG HTML §2.1.3).
const HTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";

/// HTML elements the `disabled` attribute actually disables (WHATWG HTML §4.10.18.5).
const DISABLEABLE: [&str; 7] = [
    "button", "fieldset", "input", "optgroup", "option", "select", "textarea",
];

/// HTML elements with an open state that is a content attribute (WHATWG HTML §4.12,
/// Selectors Level 4 §13.2). `select` picker popups are host UI state and stay closed.
const OPENABLE: [&str; 2] = ["details", "dialog"];

/// One element handle borrowing the document and the build's fact cache.
///
/// `Clone` is cheap (three reference-count bumps at most), equality is `(document, slot)`
/// identity, and every accessor reads the facts held by the handle: the resolver calls
/// each accessor several times per element, and going back through the cache's slot table
/// for every one of them would cost more than the reference-count bump. Construct one only
/// for a slot [`is_element`] accepted: the trait's accessors cannot report a stale handle,
/// so the invariant lives in the constructor.
#[derive(Clone, Debug)]
pub(crate) struct DomElement<'a> {
    document: &'a Document,
    cache: &'a FactCache,
    pub(crate) slot: NodeSlot,
    facts: Rc<NodeFacts>,
    /// Selector arguments on an assigned node see only its own DOM tree.
    tree_local: bool,
}

impl PartialEq for DomElement<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.slot == other.slot && std::ptr::eq(self.document, other.document)
    }
}

impl<'a> DomElement<'a> {
    /// Wraps an element slot of `document`, reading its facts through `cache`.
    ///
    /// The caller must pass a slot that [`is_element`] accepted for this document.
    pub(crate) fn new(document: &'a Document, cache: &'a FactCache, slot: NodeSlot) -> Self {
        Self {
            document,
            cache,
            slot,
            facts: cache.facts(document, slot),
            tree_local: false,
        }
    }

    fn element(&self, slot: Option<NodeSlot>) -> Option<Self> {
        slot.map(|slot| Self {
            tree_local: self.tree_local,
            ..Self::new(self.document, self.cache, slot)
        })
    }

    /// Attribute text by qualified name, falling back to a local-name match.
    ///
    /// Spec: WHATWG DOM §4.9 `getAttribute` matches the qualified name. CSS attribute
    /// selectors name the local part (CSS Namespaces 3 §2.2), so `[href]` must see
    /// `xlink:href`; the namespace gate in the matcher then rejects it unless the selector
    /// asked for that namespace.
    fn attr(&self, name: &str) -> Option<String> {
        self.facts.attribute(name).map(str::to_owned)
    }
}

impl DomElement<'_> {
    /// Whether this is an HTML element with local name `name`.
    fn html_tag(&self, name: &str) -> bool {
        self.facts.is_html && self.facts.tag.eq_ignore_ascii_case(name)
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

    /// Whether the element is "actually disabled" (WHATWG HTML §4.10.18.5):
    /// its own control state, an `option` inside a disabled `optgroup`, or an
    /// ancestor `fieldset` outside its first `legend` exemption.
    fn actually_disabled(&self) -> bool {
        if self.document.disabledness(self.slot).unwrap_or(false) {
            return true;
        }
        if self.html_tag("option")
            && let Some(parent) = self.parent_element()
            && parent.html_tag("optgroup")
            && parent.attribute("disabled").is_some()
        {
            return true;
        }
        let mut ancestor = self.parent_element();
        while let Some(current) = ancestor {
            if current.html_tag("fieldset")
                && current.attribute("disabled").is_some()
                && !current.legend_exempts(self.slot)
            {
                return true;
            }
            ancestor = current.parent_element();
        }
        false
    }

    fn read_state(&self) -> ElementState {
        // Spec: WHATWG HTML §4.5.1.1 — `:any-link` matches `a`, `area`, and `link` with an
        // `href` attribute. Placeholder state is captured once per build from the live control.
        // Offline exception: an empty `href` points at the document itself, which the
        // renderer just loaded, so the link is trivially visited — matching the WPT
        // reftest harness, where the loaded page is always in history.
        let visited = !self.cache.suppress_visited
            && self.facts.link
            && self.attr("href").is_some_and(|href| href.is_empty());
        let focus = self.document.focused_element() == Some(self.slot);
        let hover = self.cache.is_hovered(self.document, self.slot);
        // Spec: WHATWG HTML §4.10.5.1.3 (`checkedness`) and §4.10.10 (`selectedness`).
        let checked = self.facts.is_html
            && match &*self.facts.tag {
                "input" => self.document.checkedness(self.slot).unwrap_or(false),
                "option" => self.attribute("selected").is_some(),
                _ => false,
            };
        let disableable = self.facts.is_html && DISABLEABLE.contains(&&*self.facts.tag);
        let disabled = disableable && self.actually_disabled();
        let open = self.facts.is_html
            && OPENABLE.contains(&&*self.facts.tag)
            && self.attribute("open").is_some();
        ElementState {
            link: self.facts.link,
            placeholder_shown: self.facts.placeholder_shown,
            visited,
            focus,
            // Spec: Selectors 4 §8.2. The document records the modality of the
            // focus that produced this state; a script or pointer focus is not
            // focus-visible, a keyboard focus is.
            focus_visible: focus && self.document.focus_visible(),
            hover,
            checked,
            disabled,
            enabled: disableable && !disabled,
            open,
            ..ElementState::default()
        }
    }

    /// Whether `descendant` is in this fieldset's first `legend` subtree.
    fn legend_exempts(&self, descendant: NodeSlot) -> bool {
        let mut child = self.first_child_element();
        while let Some(candidate) = child {
            if candidate.html_tag("legend") {
                return candidate.contains_node(descendant);
            }
            child = candidate.next_sibling_element();
        }
        false
    }
}

impl Element for DomElement<'_> {
    fn tag_name(&self) -> String {
        // `ae-dom` stores HTML local names ASCII-lowercase and foreign names verbatim
        // (WHATWG DOM createElement), which is exactly Selectors 4's matching basis.
        str::to_owned(&self.facts.tag)
    }

    fn namespace(&self) -> String {
        str::to_owned(&self.facts.namespace)
    }

    // The matcher compares names many times per element, so these answer from the
    // facts without copying them.

    fn has_namespace(&self, uri: &str) -> bool {
        *self.facts.namespace == *uri
    }

    fn has_type(&self, name: &str) -> bool {
        if self.facts.is_html {
            self.facts.tag.eq_ignore_ascii_case(name)
        } else {
            *self.facts.tag == *name
        }
    }

    fn has_id(&self, id: &str, fold_case: bool) -> bool {
        self.facts.id.as_deref().is_some_and(|own| {
            if fold_case {
                own.eq_ignore_ascii_case(id)
            } else {
                own == id
            }
        })
    }

    fn ancestor_bloom_bits(&self) -> u128 {
        // A handle local to one tree stops at its shadow root. The memo is shared,
        // so it always describes the whole chain, which only costs that handle a
        // few extra candidates.
        let mut next = Self {
            tree_local: false,
            ..self.clone()
        }
        .parent_element();
        let mut bits = 0;
        let mut pending = Vec::new();
        while let Some(ancestor) = next {
            if let Some(known) = ancestor.facts.subtree_bloom.get() {
                bits = known;
                break;
            }
            next = ancestor.parent_element();
            pending.push(ancestor);
        }
        for ancestor in pending.iter().rev() {
            bits |= ancestor.bloom_bits();
            ancestor.facts.subtree_bloom.set(Some(bits));
        }
        bits
    }

    fn id(&self) -> Option<String> {
        self.facts.id.as_deref().map(str::to_owned)
    }

    fn in_quirks_mode(&self) -> bool {
        self.document.in_quirks_mode()
    }

    fn has_class(&self, class: &str) -> bool {
        self.facts
            .class
            .as_deref()
            .is_some_and(|classes| classes.split_ascii_whitespace().any(|token| token == class))
    }

    fn class_attr(&self) -> Option<String> {
        self.facts.class.as_deref().map(str::to_owned)
    }

    fn attribute(&self, name: &str) -> Option<String> {
        self.attr(name)
    }

    fn attribute_namespace(&self, name: &str) -> String {
        // The trait reports one namespace per name, so an attribute that exists in no
        // namespace wins over a same-local-name namespaced twin.
        self.facts.attribute_namespace(name).to_owned()
    }

    fn parent_element(&self) -> Option<Self> {
        let parent = self.facts.parent?;
        if is_element(self.document, parent) {
            self.element(Some(parent))
        } else if self.tree_local {
            None
        } else {
            self.element(self.document.shadow_host(parent).ok().flatten())
        }
    }

    fn query_container_parent(&self) -> Option<Self> {
        self.element(self.cache.assignments.assigned_slot(self.slot))
            .or_else(|| self.parent_element())
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        self.element(sibling_element(self.document, self.slot, false))
    }

    fn next_sibling_element(&self) -> Option<Self> {
        self.element(sibling_element(self.document, self.slot, true))
    }

    fn first_child_element(&self) -> Option<Self> {
        self.element(first_element_child(self.document, self.slot))
    }

    fn first_shadow_child_element(&self) -> Option<Self> {
        let root = self.document.shadow_root_for_rendering(self.slot).ok()??;
        self.element(first_element_child(self.document, root))
    }

    fn any_flattened_assignment(&self, mut test: impl FnMut(Option<Self>) -> bool) -> bool {
        self.cache.assignments.any_flattened(self.slot, |slot| {
            let assigned = is_element(self.document, slot).then(|| Self {
                tree_local: true,
                ..Self::new(self.document, self.cache, slot)
            });
            test(assigned)
        })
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
        self.facts.parent.is_some_and(|parent| {
            self.document
                .node_type(parent)
                .is_ok_and(|kind| kind == NODE_TYPE_DOCUMENT)
        })
    }

    fn state(&self) -> ElementState {
        *self.facts.state.get_or_init(|| self.read_state())
    }

    fn lang(&self) -> Option<String> {
        // WHATWG HTML §4.6.7 uses `lang`; XML uses `xml:lang`. The matcher walks ancestors.
        self.facts.lang.as_deref().map(str::to_owned)
    }

    fn directionality(&self) -> String {
        // WHATWG HTML §3.2.6.4: `dir` is inherited. `dir=auto` is resolved from the
        // element's first strong character, which needs the bidi milestone; until then it
        // falls through to the inherited direction rather than guessing from byte order.
        self.cache.direction(self.document, self.slot).to_string()
    }

    fn animated_list_image(&self) -> Option<&str> {
        self.document.animated_list_image(self.slot)
    }

    fn animated_display(&self) -> Option<&str> {
        self.document.animated_display(self.slot)
    }

    fn style_attribute(&self) -> Option<String> {
        // CSS Cascade 5 §6.1 criterion 3: inline declarations are element-attached cascade
        // participants. The resolver must see them on ancestors too, because their custom
        // properties inherit.
        self.facts.style.as_deref().map(str::to_owned)
    }

    fn query_container_box(&self) -> Option<ae_style::ContainerBox> {
        self.cache.container_boxes.get(&self.slot).cloned()
    }
}

/// Per-build memo of the [`NodeFacts`] projection of each element.
///
/// Slots are dense (`ae-base` `NodeSlot` indexes pinned Struct-of-Arrays tables), so the
/// cache is a vector read, not a hash lookup. The document cannot change while the build
/// holds `&Document`, which is what makes one snapshot per slot sound.
#[derive(Debug, Default)]
pub(crate) struct FactCache {
    pub(crate) assignments: SlotAssignments,
    pub(crate) suppress_visited: bool,
    pub(crate) container_boxes: std::collections::HashMap<NodeSlot, ae_style::ContainerBox>,
    slots: RefCell<Vec<Option<Rc<NodeFacts>>>>,
    directions: RefCell<Vec<Option<Rc<str>>>>,
}

impl FactCache {
    /// Creates an empty cache for one build.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn with_options(
        assignments: SlotAssignments,
        suppress_visited: bool,
        container_boxes: std::collections::HashMap<NodeSlot, ae_style::ContainerBox>,
    ) -> Self {
        Self {
            assignments,
            suppress_visited,
            container_boxes,
            ..Self::default()
        }
    }

    fn is_hovered(&self, document: &Document, target: NodeSlot) -> bool {
        let mut cursor = document.hovered_element();
        let mut steps = 0usize;
        while let Some(node) = cursor {
            if node == target {
                return true;
            }
            steps += 1;
            if steps > 4096 {
                break;
            }
            let parent = self
                .assignments
                .assigned_slot(node)
                .or_else(|| document.parent(node).ok().flatten());
            cursor = parent.map(|p| document.shadow_host(p).ok().flatten().unwrap_or(p));
        }
        false
    }

    /// Facts for `slot`, loading them on first use.
    ///
    /// Loading reads only the document: it never recurses into the cache, so a slot is
    /// loaded at most once and the second check below cannot observe a different snapshot.
    fn facts(&self, document: &Document, slot: NodeSlot) -> Rc<NodeFacts> {
        let index = slot.index();
        if let Some(Some(facts)) = self.slots.borrow().get(index) {
            return Rc::clone(facts);
        }
        let loaded = Rc::new(NodeFacts::load(document, slot));
        let mut slots = self.slots.borrow_mut();
        if index >= slots.len() {
            slots.resize_with(index + 1, || None);
        }
        if let Some(existing) = &slots[index] {
            return Rc::clone(existing);
        }
        slots[index] = Some(Rc::clone(&loaded));
        loaded
    }

    /// Inherited directionality of `slot`, memoised for the walk that computed it.
    ///
    /// WHATWG HTML §3.2.6.4: the nearest `dir` that is `ltr` or `rtl` on the element or an
    /// ancestor decides; otherwise the direction is `ltr`. Filling every slot on the walked
    /// chain keeps later queries at one vector read.
    fn direction(&self, document: &Document, slot: NodeSlot) -> Rc<str> {
        let mut chain: Vec<NodeSlot> = Vec::new();
        let mut resolved: Option<Rc<str>> = None;
        let mut current = Some(slot);
        while let Some(node) = current {
            if let Some(Some(direction)) = self.directions.borrow().get(node.index()) {
                resolved = Some(Rc::clone(direction));
                break;
            }
            chain.push(node);
            let facts = self.facts(document, node);
            match facts.dir.as_deref() {
                Some(dir) if dir.eq_ignore_ascii_case("rtl") => {
                    resolved = Some(Rc::from("rtl"));
                    break;
                }
                Some(dir) if dir.eq_ignore_ascii_case("ltr") => {
                    resolved = Some(Rc::from("ltr"));
                    break;
                }
                _ => {
                    current = facts.parent.map(|parent| {
                        document
                            .shadow_host(parent)
                            .ok()
                            .flatten()
                            .unwrap_or(parent)
                    });
                }
            }
        }
        let resolved = resolved.unwrap_or_else(|| Rc::from("ltr"));
        let mut directions = self.directions.borrow_mut();
        for node in chain {
            let index = node.index();
            if index >= directions.len() {
                directions.resize_with(index + 1, || None);
            }
            directions[index] = Some(Rc::clone(&resolved));
        }
        resolved
    }
}

/// One attribute as the DOM exposes it: qualified name, local name, namespace, value.
#[derive(Debug)]
struct AttributeFact {
    name: Box<str>,
    local: Box<str>,
    namespace: Option<Box<str>>,
    value: Box<str>,
}

/// Everything the style engine can learn about one element, read once per build.
///
/// The snapshot is taken when the resolver first asks for the element and reused for every
/// body that projects it afterwards — at depth `d` an ancestor is projected once per body
/// below it, which is what makes one snapshot cheaper than repeated `ae-dom` reads.
#[derive(Debug)]
struct NodeFacts {
    tag: Box<str>,
    namespace: Box<str>,
    is_html: bool,
    id: Option<Box<str>>,
    class: Option<Box<str>>,
    style: Option<Box<str>>,
    lang: Option<Box<str>>,
    dir: Option<Box<str>>,
    link: bool,
    placeholder_shown: bool,
    /// The only structural relation every resolve body reads; siblings and children are
    /// read from the document on demand because only combinators and `:empty`/`:root`
    /// ask for them.
    parent: Option<NodeSlot>,
    attributes: Box<[AttributeFact]>,
    /// State pseudo-class flags, collected when a selector first asks.
    state: OnceCell<ElementState>,
    /// Ancestor-filter bits of this element and every ancestor, once known.
    subtree_bloom: Cell<Option<u128>>,
}

impl NodeFacts {
    fn load(document: &Document, slot: NodeSlot) -> Self {
        let tag = document
            .element_local_name(slot)
            .map_or_else(|_| Box::from(""), Box::from);
        let namespace = document
            .element_namespace_uri(slot)
            .ok()
            .flatten()
            .unwrap_or_default();
        let is_html = namespace == HTML_NAMESPACE;
        let parent = document.parent(slot).ok().flatten();
        let mut facts = Self {
            tag,
            namespace: Box::from(namespace),
            is_html,
            // Filled from the attribute snapshot below.
            id: None,
            class: None,
            style: None,
            lang: None,
            dir: None,
            link: false,
            placeholder_shown: false,
            parent,
            attributes: attribute_snapshot(document, slot),
            state: OnceCell::new(),
            subtree_bloom: Cell::new(None),
        };
        facts.id = facts.attribute("id").map(Box::from);
        facts.class = facts.attribute("class").map(Box::from);
        facts.style = facts.attribute("style").map(Box::from);
        facts.lang = facts
            .attribute("lang")
            .or_else(|| facts.attribute("xml:lang"))
            .map(Box::from);
        facts.dir = facts.attribute("dir").map(Box::from);
        facts.placeholder_shown = matches!(&*facts.tag, "input" | "textarea")
            && document.placeholder_shown(slot).unwrap_or(false);
        facts.link = matches!(&*facts.tag, "a" | "area" | "link")
            && facts
                .attributes
                .iter()
                .any(|attribute| &*attribute.local == "href");
        facts
    }

    /// Attribute text by qualified name, then local name.
    ///
    /// Spec: WHATWG DOM §4.9 `getAttribute` matches the qualified name, lowercasing the
    /// query for HTML elements in HTML documents. CSS attribute selectors name the local
    /// part (CSS Namespaces 3 §2.2), so a miss falls back to the first local-name match —
    /// which is how `[href]` sees `xlink:href`. A query that `ae-dom` would reject as an
    /// invalid name can never equal a stored name (stored names were validated on write),
    /// so skipping the validation step here observes the same answers.
    fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|attribute| self.qualified_name_matches(&attribute.name, name))
            .or_else(|| {
                self.attributes
                    .iter()
                    .find(|attribute| &*attribute.local == name)
            })
            .map(|attribute| &*attribute.value)
    }

    fn qualified_name_matches(&self, stored: &str, query: &str) -> bool {
        if self.is_html {
            stored.len() == query.len()
                && stored
                    .bytes()
                    .zip(query.bytes())
                    .all(|(stored, query)| stored == query.to_ascii_lowercase())
        } else {
            stored == query
        }
    }

    /// Namespace URI of the first attribute named `name`, qualified name first.
    ///
    /// The name comparison is the literal one the trait documents for `attribute_namespace`
    /// (qualified name, then local name); unlike `getAttribute` it is not lowercased, which
    /// is how the pre-snapshot projection answered it.
    fn attribute_namespace(&self, name: &str) -> &str {
        self.attributes
            .iter()
            .find(|attribute| &*attribute.name == name || &*attribute.local == name)
            .and_then(|attribute| attribute.namespace.as_deref())
            .unwrap_or_default()
    }
}

fn attribute_snapshot(document: &Document, slot: NodeSlot) -> Box<[AttributeFact]> {
    document
        .attribute_pairs_ns(slot)
        .map(|pairs| {
            pairs
                .into_iter()
                .map(|attribute| AttributeFact {
                    name: attribute.name.into_boxed_str(),
                    local: attribute.local_name.into_boxed_str(),
                    namespace: attribute.namespace.map(String::into_boxed_str),
                    value: attribute.value.into_boxed_str(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// First element child of `slot`, skipping text, comments, and doctypes.
fn first_element_child(document: &Document, slot: NodeSlot) -> Option<NodeSlot> {
    let mut child = document.first_child(slot).ok().flatten();
    while let Some(node) = child {
        if is_element(document, node) {
            return Some(node);
        }
        child = document.next_sibling(node).ok().flatten();
    }
    None
}

/// Adjacent element sibling of `slot` in `forward` direction.
fn sibling_element(document: &Document, slot: NodeSlot, forward: bool) -> Option<NodeSlot> {
    let mut sibling = if forward {
        document.next_sibling(slot).ok().flatten()
    } else {
        document.previous_sibling(slot).ok().flatten()
    };
    while let Some(node) = sibling {
        if is_element(document, node) {
            return Some(node);
        }
        sibling = if forward {
            document.next_sibling(node).ok().flatten()
        } else {
            document.previous_sibling(node).ok().flatten()
        };
    }
    None
}
