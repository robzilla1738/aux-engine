//! Selectors 4 queries over the runtime's [`ae_dom::Document`].
//!
//! Spec: WHATWG DOM §4.2.6 (`querySelector`, `querySelectorAll`, scope-match a selectors
//! string), §4.6 (`Element.matches`, `Element.closest`), and W3C Selectors Level 4
//! (§18 evaluating a selector against a tree, §8.4 `:scope`).
//!
//! The DOM crate owns the tree; the style crate owns selector parsing and matching. This
//! module is the adapter between them: [`DomElement`] projects one [`NodeSlot`] onto
//! [`ae_style::element::Element`], and the query functions hand the style matcher the
//! candidate list in document order. No selector logic lives here beyond the
//! `getElementsBy*` name filters, which DOM defines as string comparisons rather than
//! selector matching.

use std::collections::HashMap;

use ae_base::NodeSlot;
use ae_css::selector::{SelectorList, parse_selector_list_str};
use ae_dom::{Document, DomError, Namespace};
use ae_style::element::{Element, ElementState};
use ae_style::matcher::{MatchingContext, matches_selector_list};

const NODE_TYPE_ELEMENT: u16 = 1;
const NODE_TYPE_DOCUMENT: u16 = 9;

/// Why a selector query failed.
#[derive(Debug)]
pub(crate) enum SelectorError {
    /// The selector string is not a valid selector list (`SyntaxError`).
    Syntax,
    /// The tree could not be traversed.
    Dom(DomError),
}

impl From<DomError> for SelectorError {
    fn from(error: DomError) -> Self {
        Self::Dom(error)
    }
}

/// One element handle borrowing the document it belongs to.
///
/// Spec: W3C Selectors Level 4 §18. `Clone` is cheap, equality is (document, slot) identity,
/// and every accessor reads the tree on demand, so a query sees the live tree.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DomElement<'a> {
    document: &'a Document,
    slot: NodeSlot,
}

impl PartialEq for DomElement<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.slot == other.slot && std::ptr::eq(self.document, other.document)
    }
}

impl<'a> DomElement<'a> {
    /// Wraps `slot`; the caller guarantees it is a live element.
    const fn new(document: &'a Document, slot: NodeSlot) -> Self {
        Self { document, slot }
    }

    /// Attribute text, or `None` when absent or the slot is not an element.
    fn attr(&self, name: &str) -> Option<String> {
        self.document
            .attribute(self.slot, name)
            .ok()
            .flatten()
            .map(str::to_owned)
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

impl Element for DomElement<'_> {
    fn tag_name(&self) -> String {
        // Element local names are stored ASCII-lowercase for HTML and verbatim otherwise
        // (`Document::create_element_ns`), which is exactly Selectors 4 §4.3's comparison
        // basis for the `Element` trait.
        self.document
            .element_local_name(self.slot)
            .map(str::to_owned)
            .unwrap_or_default()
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
        // WHATWG DOM §4.5: the document element is the element whose parent is the document.
        self.document
            .parent(self.slot)
            .ok()
            .flatten()
            .is_some_and(|parent| self.document.node_type(parent) == Ok(NODE_TYPE_DOCUMENT))
    }

    fn state(&self) -> ElementState {
        // No interactive state is tracked on `ae-dom` yet, so state pseudo-classes are false.
        ElementState::default()
    }

    fn lang(&self) -> Option<String> {
        self.attr("lang")
    }

    fn directionality(&self) -> String {
        match self.attr("dir").as_deref() {
            Some(dir) if dir.eq_ignore_ascii_case("rtl") => "rtl".to_owned(),
            _ => "ltr".to_owned(),
        }
    }
}

fn is_element(document: &Document, node: NodeSlot) -> bool {
    document.node_type(node) == Ok(NODE_TYPE_ELEMENT)
}

/// Lexical scope of one query.
///
/// WHATWG DOM §4.2.6: `Document` queries cover the whole tree and treat `:scope` as the
/// document element (W3C Selectors Level 4 §8.4); `Element` queries only consider
/// descendants but bind `:scope` to the scope element.
struct Scope<'a> {
    root: NodeSlot,
    element: Option<DomElement<'a>>,
}

impl<'a> Scope<'a> {
    fn new(document: &'a Document, node: NodeSlot) -> Result<Self, DomError> {
        let element = if document.node_type(node)? == NODE_TYPE_ELEMENT {
            Some(DomElement::new(document, node))
        } else {
            None
        };
        Ok(Self {
            root: node,
            element,
        })
    }

    fn context<'b>(
        &'b self,
        namespaces: &'b HashMap<String, String>,
    ) -> MatchingContext<'b, DomElement<'a>> {
        MatchingContext {
            scope: self.element.as_ref(),
            pseudo: None,
            namespaces,
            bloom: None,
            host: None,
            default_namespace: None,
        }
    }
}

/// Descendant elements of `scope` in tree order. The scope node itself is excluded.
fn descendant_elements(document: &Document, scope: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
    let mut elements = Vec::new();
    let mut stack = vec![scope];
    while let Some(node) = stack.pop() {
        if node != scope && is_element(document, node) {
            elements.push(node);
        }
        let mut children = Vec::new();
        let mut child = document.first_child(node)?;
        while let Some(current) = child {
            children.push(current);
            child = document.next_sibling(current)?;
        }
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    Ok(elements)
}

/// Parses a selector list; any parse failure is `SyntaxError`.
fn parse(selector: &str) -> Result<SelectorList, SelectorError> {
    parse_selector_list_str(selector).map_err(|_| SelectorError::Syntax)
}

/// `querySelector` (WHATWG DOM §4.2.6): first matching descendant in tree order.
///
/// # Errors
/// Returns [`SelectorError::Syntax`] for an invalid selector list and
/// [`SelectorError::Dom`] when the tree cannot be read.
pub(crate) fn query_selector(
    document: &Document,
    scope: NodeSlot,
    selector: &str,
) -> Result<Option<NodeSlot>, SelectorError> {
    let list = parse(selector)?;
    let scope = Scope::new(document, scope)?;
    let namespaces = HashMap::new();
    let context = scope.context(&namespaces);
    for node in descendant_elements(document, scope.root)? {
        if matches_selector_list(&list, &DomElement::new(document, node), &context) {
            return Ok(Some(node));
        }
    }
    Ok(None)
}

/// `querySelectorAll` (WHATWG DOM §4.2.6): every matching descendant in tree order.
///
/// # Errors
/// Returns [`SelectorError::Syntax`] for an invalid selector list and
/// [`SelectorError::Dom`] when the tree cannot be read.
pub(crate) fn query_selector_all(
    document: &Document,
    scope: NodeSlot,
    selector: &str,
) -> Result<Vec<NodeSlot>, SelectorError> {
    let list = parse(selector)?;
    let scope = Scope::new(document, scope)?;
    let namespaces = HashMap::new();
    let context = scope.context(&namespaces);
    let mut matches = Vec::new();
    for node in descendant_elements(document, scope.root)? {
        if matches_selector_list(&list, &DomElement::new(document, node), &context) {
            matches.push(node);
        }
    }
    Ok(matches)
}

/// `Element.matches` (WHATWG DOM §4.6): the element itself against the selector list,
/// with `:scope` bound to the element.
///
/// # Errors
/// Returns [`SelectorError::Syntax`] for an invalid selector list and
/// [`SelectorError::Dom`] when the tree cannot be read.
pub(crate) fn matches_selector(
    document: &Document,
    element: NodeSlot,
    selector: &str,
) -> Result<bool, SelectorError> {
    let list = parse(selector)?;
    let namespaces = HashMap::new();
    let element = DomElement::new(document, element);
    let context = MatchingContext {
        scope: Some(&element),
        pseudo: None,
        namespaces: &namespaces,
        bloom: None,
        host: None,
        default_namespace: None,
    };
    Ok(matches_selector_list(&list, &element, &context))
}

/// `Element.closest` (WHATWG DOM §4.6): the first element in the inclusive ancestor chain
/// that matches, with `:scope` bound to the original element.
///
/// # Errors
/// Returns [`SelectorError::Syntax`] for an invalid selector list and
/// [`SelectorError::Dom`] when the tree cannot be read.
pub(crate) fn closest(
    document: &Document,
    element: NodeSlot,
    selector: &str,
) -> Result<Option<NodeSlot>, SelectorError> {
    let list = parse(selector)?;
    let namespaces = HashMap::new();
    let start = DomElement::new(document, element);
    let context = MatchingContext {
        scope: Some(&start),
        pseudo: None,
        namespaces: &namespaces,
        bloom: None,
        host: None,
        default_namespace: None,
    };
    let mut current = Some(start);
    while let Some(candidate) = current {
        if matches_selector_list(&list, &candidate, &context) {
            return Ok(Some(candidate.slot));
        }
        current = candidate.parent_element();
    }
    Ok(None)
}

/// `getElementsByTagName` (WHATWG DOM §4.2.6).
///
/// `"*"` returns every descendant element. In an HTML document, HTML element names compare
/// ASCII case-insensitively; elements in other namespaces compare case-sensitively
/// (Selectors 4 §4.3 applies the same rule to type selectors).
///
/// # Errors
/// Returns [`SelectorError::Dom`] when the tree cannot be read.
pub(crate) fn get_elements_by_tag_name(
    document: &Document,
    scope: NodeSlot,
    name: &str,
) -> Result<Vec<NodeSlot>, SelectorError> {
    let all = name == "*";
    let mut matches = Vec::new();
    for node in descendant_elements(document, scope)? {
        let keep = all || {
            let local = document.element_local_name(node)?;
            if document.element_namespace_uri(node)? == Some(Namespace::Html.as_uri()) {
                local.eq_ignore_ascii_case(name)
            } else {
                local == name
            }
        };
        if keep {
            matches.push(node);
        }
    }
    Ok(matches)
}

/// `getElementsByClassName` (WHATWG DOM §4.2.6): descendants whose `class` attribute
/// contains every ASCII-whitespace-separated token in `names`.
///
/// # Errors
/// Returns [`SelectorError::Dom`] when the tree cannot be read.
pub(crate) fn get_elements_by_class_name(
    document: &Document,
    scope: NodeSlot,
    names: &str,
) -> Result<Vec<NodeSlot>, SelectorError> {
    let tokens: Vec<&str> = names.split_ascii_whitespace().collect();
    if tokens.is_empty() {
        return Ok(Vec::new());
    }
    let mut matches = Vec::new();
    for node in descendant_elements(document, scope)? {
        let class = document.attribute(node, "class")?;
        let Some(class) = class else {
            continue;
        };
        let classes: Vec<&str> = class.split_ascii_whitespace().collect();
        if tokens.iter().all(|token| classes.contains(token)) {
            matches.push(node);
        }
    }
    Ok(matches)
}

/// `getElementById` restricted to descendants of `scope`.
///
/// WHATWG DOM §4.5 puts `getElementById` on `NonElementParentNode` (Document and
/// `DocumentFragment`); the element-scoped form is this engine's extension and keeps the
/// same first-in-tree-order rule.
///
/// # Errors
/// Returns [`SelectorError::Dom`] when the tree cannot be read.
/// Spec: WHATWG DOM §4.2.5, `NonElementParentNode.getElementById`. The empty
/// string is never an ID, because an element's ID is its `id` attribute's value
/// only "if its value is not the empty string", so a scoped lookup skips it.
pub(crate) fn get_element_by_id_in(
    document: &Document,
    scope: NodeSlot,
    id: &str,
) -> Result<Option<NodeSlot>, SelectorError> {
    if id.is_empty() {
        return Ok(None);
    }
    for node in descendant_elements(document, scope)? {
        if document.attribute(node, "id")? == Some(id) {
            return Ok(Some(node));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One small `ae-dom` tree shared by the adapter tests.
    ///
    /// Spec: W3C Selectors Level 4 §4-§13 selector forms evaluated against a real
    /// [`ae_dom::Document`] through [`DomElement`].
    struct Sample {
        document: Document,
        html: NodeSlot,
        body: NodeSlot,
        div: NodeSlot,
        section: NodeSlot,
        span: NodeSlot,
        em: NodeSlot,
    }

    fn sample() -> Result<Sample, DomError> {
        let mut document = Document::new()?;
        let root = document.root();
        let html = document.create_element("html")?;
        document.append_child(root, html)?;
        let body = document.create_element("body")?;
        document.append_child(html, body)?;
        let div = document.create_element("div")?;
        document.set_attribute(div, "id", "main")?;
        document.set_attribute(div, "class", "card wide")?;
        document.set_attribute(div, "data-x", "1")?;
        document.append_child(body, div)?;
        let section = document.create_element("section")?;
        document.set_attribute(section, "class", "card")?;
        document.append_child(div, section)?;
        let span = document.create_element("span")?;
        document.set_attribute(span, "class", "item")?;
        document.append_child(section, span)?;
        let em = document.create_element("em")?;
        document.append_child(div, em)?;
        Ok(Sample {
            document,
            html,
            body,
            div,
            section,
            span,
            em,
        })
    }

    fn matches(sample: &Sample, element: NodeSlot, selector: &str) -> bool {
        matches_selector(&sample.document, element, selector).unwrap_or(false)
    }

    #[test]
    fn adapter_matches_tag_class_id_and_attribute_selectors() -> Result<(), DomError> {
        let sample = sample()?;
        assert!(matches(&sample, sample.div, "div"));
        assert!(
            matches(&sample, sample.div, "DIV"),
            "HTML names ignore case"
        );
        assert!(matches(&sample, sample.div, ".card"));
        assert!(matches(&sample, sample.div, ".card.wide"));
        assert!(!matches(&sample, sample.div, ".missing"));
        assert!(matches(&sample, sample.div, "#main"));
        assert!(matches(&sample, sample.div, "div#main.card[data-x]"));
        assert!(matches(&sample, sample.div, "[data-x='1']"));
        assert!(!matches(&sample, sample.div, "[data-x='2']"));
        assert!(!matches(&sample, sample.span, "[data-x]"));
        Ok(())
    }

    #[test]
    fn adapter_walks_descendants_children_and_siblings() -> Result<(), DomError> {
        let sample = sample()?;
        assert!(matches(&sample, sample.span, "body span"));
        assert!(matches(&sample, sample.span, "div > section > span"));
        assert!(!matches(&sample, sample.span, "div > span"));
        assert!(matches(&sample, sample.em, "section + em"));
        assert!(matches(&sample, sample.section, "div > :first-child"));
        assert!(matches(&sample, sample.em, "div > :last-child"));
        Ok(())
    }

    #[test]
    fn adapter_evaluates_scope_and_negation() -> Result<(), DomError> {
        let sample = sample()?;
        // `:scope` is the element passed to `Element.matches`, as in browsers.
        assert!(matches(&sample, sample.section, "section:scope"));
        assert!(matches(&sample, sample.span, ":scope"));
        assert!(!matches(&sample, sample.span, "div:scope"));
        assert!(!matches(&sample, sample.span, ":not(span)"));
        assert!(matches(&sample, sample.span, ":not(.card)"));
        assert!(matches(&sample, sample.div, "div:has(span)"));
        Ok(())
    }

    #[test]
    fn adapter_sees_pseudo_classes_and_root() -> Result<(), DomError> {
        let sample = sample()?;
        assert!(matches(&sample, sample.html, ":root"));
        assert!(!matches(&sample, sample.body, ":root"));
        assert!(matches(&sample, sample.span, ":nth-child(1)"));
        assert!(!matches(&sample, sample.em, ":nth-child(1)"));
        assert!(matches(&sample, sample.em, ":nth-child(2)"));
        assert!(matches(&sample, sample.em, ":empty"));
        assert!(!matches(&sample, sample.section, ":empty"));
        Ok(())
    }

    #[test]
    fn queries_respect_scope_and_return_tree_order() -> Result<(), SelectorError> {
        let sample = sample().map_err(SelectorError::Dom)?;
        let root = sample.document.root();

        let all = query_selector_all(&sample.document, root, "div span, div em")?;
        assert_eq!(all, vec![sample.span, sample.em]);

        // An Element query never returns the scope element itself…
        let scoped = query_selector_all(&sample.document, sample.div, "div")?;
        assert!(scoped.is_empty(), "the scope element is not a candidate");
        // …but `:scope` still names it for combinators.
        let children = query_selector_all(&sample.document, sample.div, ":scope > *")?;
        assert_eq!(children, vec![sample.section, sample.em]);
        assert_eq!(
            query_selector(&sample.document, sample.div, ":scope")?,
            None
        );
        assert_eq!(
            query_selector(&sample.document, sample.body, "span")?,
            Some(sample.span)
        );
        Ok(())
    }

    #[test]
    fn closest_walks_inclusive_ancestors_and_matches_uses_scope() -> Result<(), SelectorError> {
        let sample = sample().map_err(SelectorError::Dom)?;
        assert_eq!(
            closest(&sample.document, sample.span, ".card")?,
            Some(sample.section)
        );
        assert_eq!(
            closest(&sample.document, sample.span, "html")?,
            Some(sample.html)
        );
        assert_eq!(
            closest(&sample.document, sample.span, ":scope")?,
            Some(sample.span),
            "closest includes the element itself"
        );
        assert_eq!(closest(&sample.document, sample.span, ".absent")?, None);
        assert!(matches_selector(&sample.document, sample.span, ":scope")?);
        Ok(())
    }

    #[test]
    fn tag_and_class_filters_follow_dom_rules() -> Result<(), SelectorError> {
        let sample = sample().map_err(SelectorError::Dom)?;
        let root = sample.document.root();
        assert_eq!(
            get_elements_by_tag_name(&sample.document, root, "*")?.len(),
            6,
            "html, body, div, section, span, em"
        );
        assert_eq!(
            get_elements_by_tag_name(&sample.document, root, "DIV")?,
            vec![sample.div]
        );
        assert_eq!(
            get_elements_by_tag_name(&sample.document, root, "div")?,
            vec![sample.div]
        );
        assert_eq!(
            get_elements_by_class_name(&sample.document, root, "card")?,
            vec![sample.div, sample.section]
        );
        assert_eq!(
            get_elements_by_class_name(&sample.document, root, "card   wide")?,
            vec![sample.div]
        );
        assert!(
            get_elements_by_class_name(&sample.document, root, "  ")?.is_empty(),
            "empty token lists match nothing"
        );
        assert_eq!(
            get_element_by_id_in(&sample.document, sample.body, "main")?,
            Some(sample.div)
        );
        assert_eq!(
            get_element_by_id_in(&sample.document, sample.section, "main")?,
            None,
            "the id lookup is scoped to descendants"
        );
        Ok(())
    }

    #[test]
    fn invalid_selectors_are_syntax_errors() -> Result<(), SelectorError> {
        let sample = sample().map_err(SelectorError::Dom)?;
        let root = sample.document.root();
        assert!(matches!(
            query_selector(&sample.document, root, "div["),
            Err(SelectorError::Syntax)
        ));
        assert!(matches!(
            query_selector_all(&sample.document, root, ""),
            Err(SelectorError::Syntax)
        ));
        assert!(matches!(
            matches_selector(&sample.document, sample.div, "> div"),
            Err(SelectorError::Syntax)
        ));
        assert!(matches!(
            closest(&sample.document, sample.div, "div:unknown-pseudo"),
            Err(SelectorError::Syntax)
        ));
        Ok(())
    }
}
