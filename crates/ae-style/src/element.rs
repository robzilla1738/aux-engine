//! DOM-agnostic element abstraction used by the selector matcher and resolver.
//!
//! Spec: W3C Selectors Level 4 §18. The style engine never depends on a concrete DOM crate;
//! any embedder implements [`Element`] for its node handles. String accessors return owned
//! values so interior-mutability DOM implementations are not forced into borrow-unsafe designs;
//! hot paths are expected to atomize/intern in a later optimization pass.

// ElementState mirrors the independent boolean pseudo-classes of Selectors 4 §9-§12 one
// flag per state; bit-packing would obscure the spec mapping for zero benefit at this size.
#![allow(clippy::struct_excessive_bools)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use crate::bloom::StyleBloom;
use crate::container::ContainerBox;

/// HTML namespace URI (WHATWG Infra §8).
pub(crate) const HTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";

/// Maximum element-tree recursion depth for style resolution. Hostile or corrupt trees
/// deeper than this budget resolve with default styles rather than overflowing the stack.
pub const MAX_TREE_DEPTH: u32 = 512;

/// Dynamic element state consumed by state pseudo-classes.
///
/// Spec: W3C Selectors Level 4 §9–§12.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ElementState {
    /// `:hover`.
    pub hover: bool,
    /// `:active`.
    pub active: bool,
    /// `:focus`.
    pub focus: bool,
    /// `:focus-visible`.
    pub focus_visible: bool,
    /// `:focus-within`.
    pub focus_within: bool,
    /// `:enabled`.
    pub enabled: bool,
    /// `:disabled`.
    pub disabled: bool,
    /// `:checked`.
    pub checked: bool,
    /// `:indeterminate`.
    pub indeterminate: bool,
    /// `:read-only`.
    pub read_only: bool,
    /// `:read-write`.
    pub read_write: bool,
    /// `:required`.
    pub required: bool,
    /// `:optional`.
    pub optional: bool,
    /// `:valid`.
    pub valid: bool,
    /// `:invalid`.
    pub invalid: bool,
    /// `:link`/`:any-link` (element is a hyperlink).
    pub link: bool,
    /// `:visited`.
    pub visited: bool,
    /// `:target`.
    pub target: bool,
    /// `:open`.
    pub open: bool,
    /// `:fullscreen`.
    pub fullscreen: bool,
    /// `:modal`.
    pub modal: bool,
    /// `:placeholder-shown`.
    pub placeholder_shown: bool,
    /// `:autofill`.
    pub autofill: bool,
    /// `:default`.
    pub default: bool,
    /// `:playing`.
    pub playing: bool,
    /// `:paused`.
    pub paused: bool,
    /// `:blank` input.
    pub blank: bool,
    /// `:popover-open`.
    pub popover_open: bool,
    /// `:in-range`.
    pub in_range: bool,
    /// `:out-of-range`.
    pub out_of_range: bool,
    /// `:user-valid`.
    pub user_valid: bool,
    /// `:user-invalid`.
    pub user_invalid: bool,
}

/// A DOM element handle. Implementations must be cheaply cloneable and reference stable nodes.
pub trait Element: Clone + PartialEq {
    /// Element local name (ASCII lowercase for HTML elements in HTML documents).
    fn tag_name(&self) -> String;
    /// Namespace URI; empty string means no namespace. HTML elements use the HTML namespace.
    fn namespace(&self) -> String;
    /// Whether [`Element::namespace`] is `uri`.
    fn has_namespace(&self, uri: &str) -> bool {
        self.namespace() == uri
    }
    /// Whether a type selector naming `name` matches this element's local name.
    ///
    /// Spec: Selectors 4 §4.3. In HTML documents, type selectors compare ASCII
    /// case-insensitively with HTML elements. Foreign elements (SVG, `MathML`)
    /// and elements of XML documents compare case-sensitively.
    fn has_type(&self, name: &str) -> bool {
        let tag = self.tag_name();
        if self.has_namespace(HTML_NAMESPACE) {
            tag.eq_ignore_ascii_case(name)
        } else {
            tag == name
        }
    }
    /// `id` attribute value, if any.
    fn id(&self) -> Option<String>;
    /// Whether the id is `id`, ignoring ASCII case when `fold_case`.
    fn has_id(&self, id: &str, fold_case: bool) -> bool {
        self.id().is_some_and(|own| {
            if fold_case {
                own.eq_ignore_ascii_case(id)
            } else {
                own == id
            }
        })
    }
    /// Full quirks mode (WHATWG DOM §4.5). XML and standards documents
    /// compare class tokens verbatim.
    fn in_quirks_mode(&self) -> bool {
        false
    }
    /// Whether the `class` attribute contains `class` as a whitespace-separated token.
    fn has_class(&self, class: &str) -> bool;
    /// Space-separated class attribute value, if present (used for hashing/share keys).
    fn class_attr(&self) -> Option<String>;
    /// Attribute lookup by local name. HTML documents lowercase names before lookup.
    fn attribute(&self, name: &str) -> Option<String>;
    /// Parent element, skipping non-element nodes.
    fn parent_element(&self) -> Option<Self>;

    /// Ancestor-filter bits this element adds for its descendants, keyed the way
    /// the matcher builds pruning masks (`#id`, `.class`, lowercase tag).
    fn bloom_bits(&self) -> u128 {
        // Lowercase tag names so mixed-case SVG ancestors (`linearGradient`) and
        // uppercase HTML tags never cause a false negative.
        let mut bits = StyleBloom::mask_with(None, &self.tag_name(), true);
        if let Some(id) = self.id() {
            bits |= StyleBloom::mask_with(Some(b'#'), &id, false);
        }
        if let Some(classes) = self.class_attr() {
            for class in classes.split_ascii_whitespace() {
                bits |= StyleBloom::mask_with(Some(b'.'), class, false);
            }
        }
        bits
    }

    /// [`Element::bloom_bits`] of every [`Element::parent_element`] ancestor.
    fn ancestor_bloom_bits(&self) -> u128 {
        let mut bits = 0;
        let mut ancestor = self.parent_element();
        while let Some(current) = ancestor {
            bits |= current.bloom_bits();
            ancestor = current.parent_element();
        }
        bits
    }

    /// Spec: CSS Conditional 5 §5.4. Query containers follow the flat tree.
    /// An assigned node looks at its slot before the enclosing host.
    fn query_container_parent(&self) -> Option<Self> {
        self.parent_element()
    }
    /// Previous element sibling.
    fn prev_sibling_element(&self) -> Option<Self>;
    /// Next element sibling.
    fn next_sibling_element(&self) -> Option<Self>;
    /// First child element.
    fn first_child_element(&self) -> Option<Self>;
    /// First child element of this host's shadow root, if any. Used for
    /// relative selectors anchored at the host from inside that tree.
    fn first_shadow_child_element(&self) -> Option<Self> {
        None
    }
    /// Spec: CSS Shadow 1 §3.2.5. Visit flattened assignments until
    /// `test` succeeds. Text nodes (even whitespace) are passed as `None`.
    /// Trees without slots have no assignments.
    fn any_flattened_assignment(&self, _test: impl FnMut(Option<Self>) -> bool) -> bool {
        false
    }
    /// Whether this element has no child nodes at all (including text), for `:empty`.
    fn is_empty_element(&self) -> bool;
    /// Whether this element is the document root element.
    fn is_root(&self) -> bool;
    /// Dynamic state flags.
    fn state(&self) -> ElementState;
    /// Content language for `:lang()`.
    fn lang(&self) -> Option<String> {
        None
    }
    /// Directionality for `:dir()`: `ltr` or `rtl`.
    fn directionality(&self) -> String {
        "ltr".to_owned()
    }
    /// Whether the element is the shadow host for `:host` matching.
    fn is_shadow_host(&self) -> bool {
        false
    }

    /// Spec: CSS Cascade 5 §6.1. Sampled Web Animations marker-image value, if any.
    fn animated_list_image(&self) -> Option<&str> {
        None
    }

    /// Spec: CSS Cascade 5 §6.1. Sampled Web Animations display value, if any.
    fn animated_display(&self) -> Option<&str> {
        None
    }

    /// Raw `style` attribute text, if present. Inline declarations are element-attached
    /// cascade participants (CSS Cascade 5 §6.1 criterion 3), so the resolver must see them
    /// on every element — including ancestors, whose inline custom properties inherit.
    fn style_attribute(&self) -> Option<String> {
        None
    }

    /// Namespace URI of the named attribute, empty string for no-namespace attributes
    /// (the overwhelmingly common case; HTML parser-produced attributes are always
    /// no-namespace except for a fixed set like `xml:lang`).
    fn attribute_namespace(&self, _name: &str) -> String {
        String::new()
    }

    /// Whether this element is a registered (defined) custom element. Without a custom
    /// element registry — which belongs to the DOM milestone — every custom-form element
    /// is undefined, so the default is false.
    fn is_defined_custom(&self) -> bool {
        false
    }

    /// Content box of this element when layout has marked it as a size query container.
    ///
    /// The default is `None`: a size query stays false until layout records the box.
    fn query_container_box(&self) -> Option<ContainerBox> {
        None
    }
}

/// In-memory tree used by tests, the resolver harness, and embedders prototyping DOM backends.
#[derive(Debug)]
pub struct TestTree {
    nodes: RefCell<Vec<TestNode>>,
    quirks_mode: Cell<bool>,
    /// Flattened slottable list per slot element index, in assignment order. A
    /// text node is `None`; a nested slot is an element index and flattens.
    ///
    /// Spec: WHATWG DOM §4.2.2.3–5 (`assignedNodes`), CSS Shadow 1 §3.2.5.
    assignments: RefCell<HashMap<usize, Vec<Option<usize>>>>,
}

#[derive(Debug)]
struct TestNode {
    tag: String,
    namespace: String,
    id: Option<String>,
    classes: Vec<String>,
    attrs: HashMap<String, String>,
    parent: Option<usize>,
    children: Vec<usize>,
    has_text_children: bool,
    state: ElementState,
    lang: Option<String>,
    dir: String,
    query_container: Option<ContainerBox>,
}

impl Default for TestTree {
    fn default() -> Self {
        Self::new()
    }
}

impl TestTree {
    /// Creates an empty test tree.
    #[must_use]
    pub fn new() -> Self {
        Self {
            nodes: RefCell::new(Vec::new()),
            quirks_mode: Cell::new(false),
            assignments: RefCell::new(HashMap::new()),
        }
    }

    /// Assigns slottables to the slot element `slot`, replacing any previous list.
    ///
    /// Each entry is an element index or `None` for a text node, so a caller can
    /// express the whitespace-text case without modelling text in the tree.
    pub fn assign(&self, slot: usize, slottables: &[Option<usize>]) {
        self.assignments
            .borrow_mut()
            .insert(slot, slottables.to_vec());
    }

    /// Toggles document quirks mode on this test tree.
    pub fn set_quirks_mode(&self, quirks: bool) {
        self.quirks_mode.set(quirks);
    }

    /// Adds an HTML element; returns its node index.
    pub fn add(self: &Rc<Self>, tag: &str, parent: Option<usize>) -> usize {
        self.add_with_namespace(tag, "http://www.w3.org/1999/xhtml", parent)
    }

    /// Adds an element in `namespace`; returns its node index.
    pub fn add_with_namespace(
        self: &Rc<Self>,
        tag: &str,
        namespace: &str,
        parent: Option<usize>,
    ) -> usize {
        let mut nodes = self.nodes.borrow_mut();
        let idx = nodes.len();
        nodes.push(TestNode {
            tag: tag.to_ascii_lowercase(),
            namespace: namespace.to_owned(),
            id: None,
            classes: Vec::new(),
            attrs: HashMap::new(),
            parent,
            children: Vec::new(),
            has_text_children: false,
            state: ElementState::default(),
            lang: None,
            dir: "ltr".to_owned(),
            query_container: None,
        });
        if let Some(p) = parent
            && let Some(pnode) = nodes.get_mut(p)
        {
            pnode.children.push(idx);
        }
        idx
    }

    /// Element handle by index.
    #[must_use]
    pub fn element(self: &Rc<Self>, idx: usize) -> TestElement {
        TestElement {
            tree: Rc::clone(self),
            idx,
        }
    }
}

/// Handle to an element inside a [`TestTree`].
#[derive(Debug, Clone)]
pub struct TestElement {
    tree: Rc<TestTree>,
    idx: usize,
}

impl PartialEq for TestElement {
    fn eq(&self, other: &Self) -> bool {
        self.idx == other.idx && Rc::ptr_eq(&self.tree, &other.tree)
    }
}

impl TestElement {
    /// Node index within the tree.
    #[must_use]
    pub const fn index(&self) -> usize {
        self.idx
    }

    /// Sets the id attribute.
    pub fn set_id(&self, id: &str) {
        self.tree.nodes.borrow_mut()[self.idx].id = Some(id.to_owned());
    }

    /// Adds a class token.
    pub fn add_class(&self, class: &str) {
        self.tree.nodes.borrow_mut()[self.idx]
            .classes
            .push(class.to_owned());
    }

    /// Sets an attribute.
    pub fn set_attr(&self, name: &str, value: &str) {
        self.tree.nodes.borrow_mut()[self.idx]
            .attrs
            .insert(name.to_ascii_lowercase(), value.to_owned());
    }

    /// Marks the element as containing text (so `:empty` fails).
    pub fn set_has_text(&self, has_text: bool) {
        self.tree.nodes.borrow_mut()[self.idx].has_text_children = has_text;
    }

    /// Mutates state flags.
    pub fn set_state(&self, f: impl FnOnce(&mut ElementState)) {
        f(&mut self.tree.nodes.borrow_mut()[self.idx].state);
    }

    /// Sets content language.
    pub fn set_lang(&self, lang: &str) {
        self.tree.nodes.borrow_mut()[self.idx].lang = Some(lang.to_owned());
    }

    /// Records the laid-out query-container box used by `@container` size queries.
    pub fn set_query_container(&self, size: Option<ContainerBox>) {
        self.tree.nodes.borrow_mut()[self.idx].query_container = size;
    }
}

impl Element for TestElement {
    fn tag_name(&self) -> String {
        self.tree.nodes.borrow()[self.idx].tag.clone()
    }

    fn namespace(&self) -> String {
        self.tree.nodes.borrow()[self.idx].namespace.clone()
    }

    fn id(&self) -> Option<String> {
        self.tree.nodes.borrow()[self.idx].id.clone()
    }

    fn in_quirks_mode(&self) -> bool {
        self.tree.quirks_mode.get()
    }

    fn has_class(&self, class: &str) -> bool {
        self.tree.nodes.borrow()[self.idx]
            .classes
            .iter()
            .any(|c| c == class)
    }

    fn class_attr(&self) -> Option<String> {
        let nodes = self.tree.nodes.borrow();
        let classes = &nodes[self.idx].classes;
        if classes.is_empty() {
            None
        } else {
            Some(classes.join(" "))
        }
    }

    fn attribute(&self, name: &str) -> Option<String> {
        self.tree.nodes.borrow()[self.idx]
            .attrs
            .get(&name.to_ascii_lowercase())
            .cloned()
    }

    fn parent_element(&self) -> Option<Self> {
        let parent = self.tree.nodes.borrow()[self.idx].parent?;
        Some(Self {
            tree: Rc::clone(&self.tree),
            idx: parent,
        })
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        let nodes = self.tree.nodes.borrow();
        let parent = nodes[self.idx].parent?;
        let siblings = &nodes[parent].children;
        let pos = siblings.iter().position(|c| *c == self.idx)?;
        let prev = pos.checked_sub(1).map(|p| siblings[p])?;
        Some(Self {
            tree: Rc::clone(&self.tree),
            idx: prev,
        })
    }

    fn next_sibling_element(&self) -> Option<Self> {
        let nodes = self.tree.nodes.borrow();
        let parent = nodes[self.idx].parent?;
        let siblings = &nodes[parent].children;
        let pos = siblings.iter().position(|c| *c == self.idx)?;
        let next = siblings.get(pos + 1)?;
        Some(Self {
            tree: Rc::clone(&self.tree),
            idx: *next,
        })
    }

    fn first_child_element(&self) -> Option<Self> {
        let child = *self.tree.nodes.borrow()[self.idx].children.first()?;
        Some(Self {
            tree: Rc::clone(&self.tree),
            idx: child,
        })
    }

    fn any_flattened_assignment(&self, mut test: impl FnMut(Option<Self>) -> bool) -> bool {
        if self.tag_name() != "slot" {
            return false;
        }
        // Spec: CSS Shadow 1 §3.2.5 — only an assignment list counts (fallback
        // content is not an assignment), and a slottable that is itself a slot is
        // replaced by its flattened contents.
        let assignments = self.tree.assignments.borrow();
        let Some(initial) = assignments.get(&self.idx) else {
            return false;
        };
        let mut pending = vec![initial.iter()];
        while let Some(nodes) = pending.last_mut() {
            let Some(node) = nodes.next() else {
                pending.pop();
                continue;
            };
            if let Some(nested) = node.and_then(|index| assignments.get(&index)) {
                pending.push(nested.iter());
            } else if test(node.map(|idx| Self {
                tree: Rc::clone(&self.tree),
                idx,
            })) {
                return true;
            }
        }
        false
    }

    fn is_empty_element(&self) -> bool {
        let nodes = self.tree.nodes.borrow();
        nodes[self.idx].children.is_empty() && !nodes[self.idx].has_text_children
    }

    fn is_root(&self) -> bool {
        self.tree.nodes.borrow()[self.idx].parent.is_none()
    }

    fn state(&self) -> ElementState {
        self.tree.nodes.borrow()[self.idx].state
    }

    fn lang(&self) -> Option<String> {
        self.tree.nodes.borrow()[self.idx].lang.clone()
    }

    fn directionality(&self) -> String {
        self.tree.nodes.borrow()[self.idx].dir.clone()
    }

    fn style_attribute(&self) -> Option<String> {
        self.attribute("style")
    }

    fn query_container_box(&self) -> Option<ContainerBox> {
        self.tree.nodes.borrow()[self.idx].query_container.clone()
    }
}
