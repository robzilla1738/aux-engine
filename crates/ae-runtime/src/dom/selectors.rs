//! Selectors 4 queries over the runtime's [`ae_dom::Document`].
//!
//! Spec: WHATWG DOM §4.2.6 (`querySelector`, `querySelectorAll`, scope-match a selectors
//! string), §4.6 (`Element.matches`, `Element.closest`), and W3C Selectors Level 4
//! (§18 evaluating a selector against a tree, §8.4 `:scope`).
//!
//! The DOM crate owns the tree; the style crate owns selector parsing and matching. This
//! module is the adapter between them: [`StyleElement`] projects one [`NodeSlot`] onto
//! [`ae_style::element::Element`], and the query functions hand the style matcher the
//! candidate list in document order. No selector logic lives here beyond the
//! `getElementsBy*` name filters, which DOM defines as string comparisons rather than
//! selector matching.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use ae_base::NodeSlot;
use ae_css::selector::{SelectorList, SimpleSelector, parse_selector_list_str};
use ae_dom::{Document, DomError, SlotBucket};
use ae_style::element::Element;
use ae_style::matcher::{MatchingContext, matches_selector_list};

use super::style_element::{SlotCache, StyleElement};

const NODE_TYPE_ELEMENT: u16 = 1;
/// Maximum compiled selector ASTs retained in the per-thread cache.
const MAX_SELECTOR_CACHE_ENTRIES: usize = 512;
/// Maximum indexed bucket size sorted directly in tree order before falling
/// back to a tree-order scan (prevents `O(N log N * depth)` when most nodes match).
const MAX_DIRECT_SORT_BUCKET: usize = 64;

#[derive(Default)]
struct SelectorCache {
    entries: HashMap<String, (Rc<SelectorList>, u64)>,
    stamp: u64,
    parse_count: u64,
    hit_count: u64,
}

impl SelectorCache {
    fn get_or_parse(&mut self, selector: &str) -> Result<Rc<SelectorList>, SelectorError> {
        if let Some((compiled, used)) = self.entries.get_mut(selector) {
            self.stamp = self.stamp.wrapping_add(1);
            *used = self.stamp;
            self.hit_count = self.hit_count.saturating_add(1);
            return Ok(Rc::clone(compiled));
        }
        self.parse_count = self.parse_count.saturating_add(1);
        let parsed = Rc::new(parse_selector_list_str(selector).map_err(|_| SelectorError::Syntax)?);
        if self.entries.len() >= MAX_SELECTOR_CACHE_ENTRIES
            && let Some(evict_key) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&evict_key);
        }
        self.stamp = self.stamp.wrapping_add(1);
        self.entries
            .insert(selector.to_owned(), (Rc::clone(&parsed), self.stamp));
        Ok(parsed)
    }
}

thread_local! {
    static SELECTOR_CACHE: RefCell<SelectorCache> = RefCell::new(SelectorCache::default());
}

#[cfg(test)]
fn selector_cache_stats() -> (u64, u64) {
    SELECTOR_CACHE.with(|cache| {
        let c = cache.borrow();
        (c.parse_count, c.hit_count)
    })
}

#[cfg(test)]
fn reset_selector_cache_stats() {
    SELECTOR_CACHE.with(|cache| {
        let mut c = cache.borrow_mut();
        c.entries.clear();
        c.parse_count = 0;
        c.hit_count = 0;
    });
}

enum SimpleFastPath<'a> {
    Id(&'a str),
    Class(&'a str),
    Tag(&'a str),
}

/// Identifies single `#id`, `.class`, or unqualified `tag` selectors eligible
/// for live DOM index fast paths in standards mode.
fn simple_fast_path<'a>(document: &Document, list: &'a SelectorList) -> Option<SimpleFastPath<'a>> {
    if document.in_quirks_mode() || list.selectors.len() != 1 {
        return None;
    }
    let complex = &list.selectors[0];
    if !complex.combinators.is_empty() || complex.compounds.len() != 1 {
        return None;
    }
    let compound = &complex.compounds[0];
    if compound.simples.len() != 1 {
        return None;
    }
    match &compound.simples[0] {
        SimpleSelector::Id(id) if !id.is_empty() => Some(SimpleFastPath::Id(id.as_str())),
        SimpleSelector::Class(class) if !class.is_empty() => {
            Some(SimpleFastPath::Class(class.as_str()))
        }
        SimpleSelector::Type {
            namespace: None,
            name,
        } if !name.is_empty() => Some(SimpleFastPath::Tag(name.as_str())),
        _ => None,
    }
}

/// Returns the smallest live DOM index bucket covering the rightmost compound
/// of a single complex selector in standards mode. Every candidate is still
/// verified by the full selector matcher in tree order, so this is strictly sound
/// for arbitrary combinators, attributes, and pseudo-classes.
fn rightmost_index_bucket<'a>(
    document: &'a Document,
    list: &SelectorList,
) -> Option<&'a SlotBucket> {
    if document.in_quirks_mode() || list.selectors.len() != 1 {
        return None;
    }
    let rightmost = list.selectors[0].compounds.last()?;
    let mut best: Option<&SlotBucket> = None;
    let mut saw_key = false;
    for simple in &rightmost.simples {
        let bucket = match simple {
            SimpleSelector::Id(id) if !id.is_empty() => {
                saw_key = true;
                document.id_candidates(id)
            }
            SimpleSelector::Class(class) if !class.is_empty() => {
                saw_key = true;
                document.class_candidates(class)
            }
            SimpleSelector::Type {
                namespace: None,
                name,
            } if !name.is_empty() => {
                saw_key = true;
                document.tag_candidates(&name.to_ascii_lowercase())
            }
            _ => continue,
        };
        let Some(found) = bucket else {
            // An indexed key with zero connected elements guarantees no match.
            return Some(&EMPTY_BUCKET);
        };
        if best.is_none_or(|cur| found.len() < cur.len()) {
            best = Some(found);
        }
    }
    if saw_key { best } else { None }
}

static EMPTY_BUCKET: std::sync::LazyLock<SlotBucket> =
    std::sync::LazyLock::new(|| SlotBucket::Many(std::collections::HashSet::new()));

fn collect_sorted_bucket(
    document: &Document,
    scope: NodeSlot,
    bucket: &SlotBucket,
    keep: impl Fn(NodeSlot) -> bool,
) -> Vec<NodeSlot> {
    let scope_is_root = scope == document.root();
    let mut matches = Vec::with_capacity(bucket.len().min(MAX_DIRECT_SORT_BUCKET));
    bucket.for_each(|node| {
        if (scope_is_root || document.is_descendant_of(node, scope)) && keep(node) {
            matches.push(node);
        }
    });
    matches.sort_by(|a, b| document.compare_tree_order(*a, *b));
    matches
}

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

fn is_element(document: &Document, node: NodeSlot) -> bool {
    document.node_type(node) == Ok(NODE_TYPE_ELEMENT)
}

fn tree_root_of(document: &Document, mut node: NodeSlot) -> Result<NodeSlot, DomError> {
    for _ in 0..65_536 {
        if let Some(parent) = document.parent(node)? {
            node = parent;
        } else {
            return Ok(node);
        }
    }
    Err(DomError::InvalidNode)
}

/// Lexical scope of one query.
///
/// WHATWG DOM §4.2.6: `Document` queries cover the whole tree and treat `:scope` as the
/// document element (W3C Selectors Level 4 §8.4); `Element` queries only consider
/// descendants but bind `:scope` to the scope element.
struct Scope<'a> {
    root: NodeSlot,
    element: Option<StyleElement<'a>>,
    host: Option<StyleElement<'a>>,
}

impl<'a> Scope<'a> {
    fn new(document: &'a Document, node: NodeSlot, slots: &'a SlotCache) -> Result<Self, DomError> {
        let element = if document.node_type(node)? == NODE_TYPE_ELEMENT {
            Some(StyleElement::new(document, node).with_slot_cache(slots))
        } else {
            None
        };
        let tree_root = tree_root_of(document, node)?;
        let host = document
            .shadow_host(tree_root)?
            .map(|h| StyleElement::new(document, h).with_slot_cache(slots));
        Ok(Self {
            root: node,
            element,
            host,
        })
    }

    fn context<'b>(
        &'b self,
        namespaces: &'b HashMap<String, String>,
    ) -> MatchingContext<'b, StyleElement<'a>> {
        MatchingContext {
            scope: self.element.as_ref(),
            pseudo: None,
            pseudo_chain: &[],
            namespaces,
            bloom: None,
            host: self.host.as_ref(),
            default_namespace: None,
        }
    }
}

/// Advances to the next descendant of `scope` in WHATWG DOM tree order without
/// heap allocation (first child, then next sibling, then climbing parents up to
/// `scope`).
fn next_descendant(
    document: &Document,
    scope: NodeSlot,
    current: NodeSlot,
) -> Result<Option<NodeSlot>, DomError> {
    if let Some(child) = document.first_child(current)? {
        return Ok(Some(child));
    }
    let mut node = current;
    while node != scope {
        if let Some(sibling) = document.next_sibling(node)? {
            return Ok(Some(sibling));
        }
        let Some(parent) = document.parent(node)? else {
            return Ok(None);
        };
        node = parent;
    }
    Ok(None)
}

/// Visits descendant elements of `scope` in tree order (excluding `scope`
/// itself) with zero intermediate allocation, stopping early when `visit`
/// returns `Ok(false)`.
///
/// Spec: WHATWG DOM §4.2.6 (tree-order descendant traversal).
fn visit_descendant_elements<E: From<DomError>>(
    document: &Document,
    scope: NodeSlot,
    mut visit: impl FnMut(NodeSlot) -> Result<bool, E>,
) -> Result<(), E> {
    let mut current = document.first_child(scope)?;
    while let Some(node) = current {
        if is_element(document, node) && !visit(node)? {
            return Ok(());
        }
        current = next_descendant(document, scope, node)?;
    }
    Ok(())
}

/// Parses a selector list using the bounded per-thread compile cache; any parse
/// failure is `SyntaxError`.
fn parse(selector: &str) -> Result<Rc<SelectorList>, SelectorError> {
    SELECTOR_CACHE.with(|cache| cache.borrow_mut().get_or_parse(selector))
}

/// `querySelector` (WHATWG DOM §4.2.6): first matching descendant in tree order.
///
/// # Errors
/// Returns [`SelectorError::Syntax`] for an invalid selector list and
/// [`SelectorError::Dom`] when the tree cannot be read.
pub(crate) fn query_selector(
    document: &Document,
    scope_node: NodeSlot,
    selector: &str,
) -> Result<Option<NodeSlot>, SelectorError> {
    let list = parse(selector)?;
    if scope_node == document.root()
        && let Some(fast) = simple_fast_path(document, &list)
    {
        match fast {
            SimpleFastPath::Id(id) => return Ok(document.get_element_by_id(id)?),
            SimpleFastPath::Class(class) => {
                let Some(bucket) = document.class_candidates(class) else {
                    return Ok(None);
                };
                if let Some(single) = bucket.single() {
                    return Ok(Some(single));
                }
                if bucket.len() <= MAX_DIRECT_SORT_BUCKET {
                    return Ok(
                        collect_sorted_bucket(document, scope_node, bucket, |_| true)
                            .into_iter()
                            .next(),
                    );
                }
            }
            SimpleFastPath::Tag(tag) => {
                let lower = tag.to_ascii_lowercase();
                let Some(bucket) = document.tag_candidates(&lower) else {
                    return Ok(None);
                };
                if bucket.len() <= MAX_DIRECT_SORT_BUCKET {
                    let slots = SlotCache::new();
                    let found = collect_sorted_bucket(document, scope_node, bucket, |node| {
                        StyleElement::new(document, node)
                            .with_slot_cache(&slots)
                            .has_type(tag)
                    })
                    .into_iter()
                    .next();
                    return Ok(found);
                }
            }
        }
    }
    if scope_node == document.root()
        && let Some(bucket) = rightmost_index_bucket(document, &list)
    {
        if bucket.is_empty() {
            return Ok(None);
        }
        if bucket.len() <= MAX_DIRECT_SORT_BUCKET {
            let slots = SlotCache::new();
            let scope = Scope::new(document, scope_node, &slots)?;
            let namespaces = HashMap::new();
            let context = scope.context(&namespaces);
            let mut candidates = Vec::with_capacity(bucket.len());
            bucket.for_each(|node| candidates.push(node));
            if candidates.len() > 1 {
                candidates.sort_by(|a, b| document.compare_tree_order(*a, *b));
            }
            for node in candidates {
                if matches_selector_list(
                    &list,
                    &StyleElement::new(document, node).with_slot_cache(&slots),
                    &context,
                ) {
                    return Ok(Some(node));
                }
            }
            return Ok(None);
        }
    }
    let slots = SlotCache::new();
    let scope = Scope::new(document, scope_node, &slots)?;
    let namespaces = HashMap::new();
    let context = scope.context(&namespaces);
    let mut found = None;
    visit_descendant_elements(
        document,
        scope.root,
        |node| -> Result<bool, SelectorError> {
            if matches_selector_list(
                &list,
                &StyleElement::new(document, node).with_slot_cache(&slots),
                &context,
            ) {
                found = Some(node);
                return Ok(false);
            }
            Ok(true)
        },
    )?;
    Ok(found)
}

/// `querySelectorAll` (WHATWG DOM §4.2.6): every matching descendant in tree order.
///
/// # Errors
/// Returns [`SelectorError::Syntax`] for an invalid selector list and
/// [`SelectorError::Dom`] when the tree cannot be read.
pub(crate) fn query_selector_all(
    document: &Document,
    scope_node: NodeSlot,
    selector: &str,
) -> Result<Vec<NodeSlot>, SelectorError> {
    let list = parse(selector)?;
    if scope_node == document.root()
        && let Some(fast) = simple_fast_path(document, &list)
    {
        match fast {
            SimpleFastPath::Id(id) => {
                let Some(bucket) = document.id_candidates(id) else {
                    return Ok(Vec::new());
                };
                if let Some(single) = bucket.single() {
                    return Ok(vec![single]);
                }
                if bucket.len() <= MAX_DIRECT_SORT_BUCKET {
                    return Ok(collect_sorted_bucket(document, scope_node, bucket, |_| {
                        true
                    }));
                }
            }
            SimpleFastPath::Class(class) => {
                let Some(bucket) = document.class_candidates(class) else {
                    return Ok(Vec::new());
                };
                if let Some(single) = bucket.single() {
                    return Ok(vec![single]);
                }
                if bucket.len() <= MAX_DIRECT_SORT_BUCKET {
                    return Ok(collect_sorted_bucket(document, scope_node, bucket, |_| {
                        true
                    }));
                }
            }
            SimpleFastPath::Tag(tag) => {
                let lower = tag.to_ascii_lowercase();
                let Some(bucket) = document.tag_candidates(&lower) else {
                    return Ok(Vec::new());
                };
                if bucket.len() <= MAX_DIRECT_SORT_BUCKET {
                    let slots = SlotCache::new();
                    return Ok(collect_sorted_bucket(
                        document,
                        scope_node,
                        bucket,
                        |node| {
                            StyleElement::new(document, node)
                                .with_slot_cache(&slots)
                                .has_type(tag)
                        },
                    ));
                }
            }
        }
    }
    if scope_node == document.root()
        && let Some(bucket) = rightmost_index_bucket(document, &list)
    {
        if bucket.is_empty() {
            return Ok(Vec::new());
        }
        if bucket.len() <= MAX_DIRECT_SORT_BUCKET {
            let slots = SlotCache::new();
            let scope = Scope::new(document, scope_node, &slots)?;
            let namespaces = HashMap::new();
            let context = scope.context(&namespaces);
            let mut candidates = Vec::with_capacity(bucket.len());
            bucket.for_each(|node| candidates.push(node));
            if candidates.len() > 1 {
                candidates.sort_by(|a, b| document.compare_tree_order(*a, *b));
            }
            candidates.retain(|node| {
                matches_selector_list(
                    &list,
                    &StyleElement::new(document, *node).with_slot_cache(&slots),
                    &context,
                )
            });
            return Ok(candidates);
        }
    }
    let slots = SlotCache::new();
    let scope = Scope::new(document, scope_node, &slots)?;
    let namespaces = HashMap::new();
    let context = scope.context(&namespaces);
    let mut matches = Vec::new();
    visit_descendant_elements(
        document,
        scope.root,
        |node| -> Result<bool, SelectorError> {
            if matches_selector_list(
                &list,
                &StyleElement::new(document, node).with_slot_cache(&slots),
                &context,
            ) {
                matches.push(node);
            }
            Ok(true)
        },
    )?;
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
    let slots = SlotCache::new();
    let namespaces = HashMap::new();
    let tree_root = tree_root_of(document, element)?;
    let host = document
        .shadow_host(tree_root)?
        .map(|h| StyleElement::new(document, h).with_slot_cache(&slots));
    let element = StyleElement::new(document, element).with_slot_cache(&slots);
    let context = MatchingContext {
        scope: Some(&element),
        pseudo: None,
        pseudo_chain: &[],
        namespaces: &namespaces,
        bloom: None,
        host: host.as_ref(),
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
    let slots = SlotCache::new();
    let namespaces = HashMap::new();
    let tree_root = tree_root_of(document, element)?;
    let host = document
        .shadow_host(tree_root)?
        .map(|h| StyleElement::new(document, h).with_slot_cache(&slots));
    let start = StyleElement::new(document, element).with_slot_cache(&slots);
    let context = MatchingContext {
        scope: Some(&start),
        pseudo: None,
        pseudo_chain: &[],
        namespaces: &namespaces,
        bloom: None,
        host: host.as_ref(),
        default_namespace: None,
    };
    let mut current = Some(start);
    while let Some(candidate) = current {
        if matches_selector_list(&list, &candidate, &context) {
            return Ok(Some(candidate.node()));
        }
        current = candidate.parent_element();
    }
    Ok(None)
}

/// `getElementsByTagName` (WHATWG DOM §4.2.6).
///
/// `"*"` returns every descendant element. Otherwise the query is matched
/// against each candidate's qualified name (prefix included): in an HTML
/// document the query is ASCII-lowercased first, so `"TABLE"` finds
/// `<table>` but an HTML-namespace element literally named `"I"` matches
/// neither `"I"` nor `"i"`; in a non-HTML document the query is used
/// verbatim. A prefixed non-HTML name such as `"te:st"` only ever matches
/// itself.
///
/// # Errors
/// Returns [`SelectorError::Dom`] when the tree cannot be read.
pub(crate) fn get_elements_by_tag_name(
    document: &Document,
    scope: NodeSlot,
    name: &str,
    is_html_document: bool,
) -> Result<Vec<NodeSlot>, SelectorError> {
    let all = name == "*";
    let folded: String;
    let query = if is_html_document && !all {
        folded = name.to_ascii_lowercase();
        folded.as_str()
    } else {
        name
    };
    if !all && document.is_in_document_tree(scope) {
        let local_key = query
            .split_once(':')
            .map_or(query, |(_, local)| local)
            .to_ascii_lowercase();
        let Some(bucket) = document.tag_candidates(&local_key) else {
            return Ok(Vec::new());
        };
        if bucket.len() <= MAX_DIRECT_SORT_BUCKET {
            let sorted = collect_sorted_bucket(document, scope, bucket, |node| {
                match document.element_prefix(node) {
                    Ok(None) => document.element_local_name(node).ok() == Some(query),
                    Ok(Some(_)) => {
                        document.element_qualified_name(node).ok().as_deref() == Some(query)
                    }
                    Err(_) => false,
                }
            });
            return Ok(sorted);
        }
    }
    let mut matches = Vec::new();
    visit_descendant_elements(document, scope, |node| -> Result<bool, SelectorError> {
        let keep = all
            || match document.element_prefix(node)? {
                None => document.element_local_name(node)? == query,
                Some(_) => document.element_qualified_name(node)? == query,
            };
        if keep {
            matches.push(node);
        }
        Ok(true)
    })?;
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
    if document.is_in_document_tree(scope) {
        let mut smallest: Option<&SlotBucket> = None;
        for token in &tokens {
            let Some(bucket) = document.class_candidates(token) else {
                return Ok(Vec::new());
            };
            if smallest.is_none_or(|cur| bucket.len() < cur.len()) {
                smallest = Some(bucket);
            }
        }
        if let Some(bucket) = smallest
            && bucket.len() <= MAX_DIRECT_SORT_BUCKET
        {
            return Ok(collect_sorted_bucket(document, scope, bucket, |node| {
                tokens.iter().all(|token| {
                    document
                        .has_class_token(node, token, false)
                        .unwrap_or(false)
                })
            }));
        }
    }
    let mut matches = Vec::new();
    visit_descendant_elements(document, scope, |node| -> Result<bool, SelectorError> {
        if tokens.iter().all(|token| {
            document
                .has_class_token(node, token, false)
                .unwrap_or(false)
        }) {
            matches.push(node);
        }
        Ok(true)
    })?;
    Ok(matches)
}

/// `Document.getElementsByName` (WHATWG HTML §3.1.1): HTML-namespace
/// descendants whose `name` attribute equals `name`.
///
/// # Errors
/// Returns [`SelectorError::Dom`] when the tree cannot be read.
pub(crate) fn get_elements_by_name(
    document: &Document,
    scope: NodeSlot,
    name: &str,
) -> Result<Vec<NodeSlot>, SelectorError> {
    const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
    let mut matches = Vec::new();
    visit_descendant_elements(document, scope, |node| -> Result<bool, SelectorError> {
        if document.element_namespace_uri(node)? == Some(HTML_NS)
            && document.attribute(node, "name")? == Some(name)
        {
            matches.push(node);
        }
        Ok(true)
    })?;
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
    if scope == document.root() {
        return Ok(document.get_element_by_id(id)?);
    }
    if document.is_in_document_tree(scope) {
        let Some(bucket) = document.id_candidates(id) else {
            return Ok(None);
        };
        if let Some(single) = bucket.single() {
            return Ok(document.is_descendant_of(single, scope).then_some(single));
        }
        return Ok(collect_sorted_bucket(document, scope, bucket, |_| true)
            .into_iter()
            .next());
    }
    let mut found = None;
    visit_descendant_elements(document, scope, |node| -> Result<bool, SelectorError> {
        if document.element_id(node)? == Some(id) {
            found = Some(node);
            return Ok(false);
        }
        Ok(true)
    })?;
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One small `ae-dom` tree shared by the adapter tests.
    ///
    /// Spec: W3C Selectors Level 4 §4-§13 selector forms evaluated against a real
    /// [`ae_dom::Document`] through [`StyleElement`].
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
    fn native_headings_use_html_local_name_and_ignore_aria() -> Result<(), SelectorError> {
        let mut doc = Document::new()?;
        doc.set_document_html("<!doctype html><body><section><h1 aria-level=5></h1></section><h3></h3><h7></h7><hgroup></hgroup><p role=heading aria-level=2></p>")?;
        let root = doc.root();
        let headings = query_selector_all(&doc, root, ":heading")?;
        assert_eq!(headings.len(), 2);
        assert_eq!(
            query_selector_all(&doc, root, ":heading(-1, 0, 1, 3, 99999)")?,
            headings
        );
        assert_eq!(
            query_selector_all(&doc, root, ":heading(2, 5, 7)")?,
            Vec::<NodeSlot>::new()
        );
        for level in 1..=6 {
            let heading = doc.create_element_ns_uri(
                Some("http://www.w3.org/1999/xhtml"),
                &format!("html:h{level}"),
            )?;
            assert!(matches_selector(&doc, heading, ":heading")?);
            assert!(matches_selector(
                &doc,
                heading,
                &format!(":heading({level})")
            )?);
        }
        for ns in [None, Some("http://www.w3.org/2000/svg")] {
            let foreign = doc.create_element_ns_uri(ns, "h2")?;
            assert!(!matches_selector(&doc, foreign, ":heading")?);
        }
        Ok(())
    }

    #[test]
    fn class_prefix_queries_recheck_tokens_after_mutations() -> Result<(), SelectorError> {
        let mut doc = Document::new()?;
        doc.set_document_html("<!doctype html><body><p></p><div class='foo-'></div><div class='foo--a'></div><div class='active foo-bar-baz'></div>")?;
        let root = doc.root();
        let one = query_selector_all(&doc, root, "div.foo-*")?;
        assert_eq!(one.len(), 1);
        let subject = one[0];
        assert!(matches_selector(
            &doc,
            subject,
            ".active.foo-bar-*:is(.foo-*)"
        )?);
        assert!(!matches_selector(&doc, subject, ".foo--*")?);
        assert!(query_selector(&doc, root, "p:has(~ .foo-*)")?.is_some());
        assert!(query_selector(&doc, root, "p:has(+ .foo-*)")?.is_none());
        assert!(query_selector(&doc, root, ".foo-:has(+ .foo--*)")?.is_some());
        doc.set_attribute(subject, "class", "foo---test")?;
        assert!(query_selector(&doc, root, "body:has(> .foo-*)")?.is_none());
        assert_eq!(query_selector_all(&doc, root, ".foo---*")?, one);
        assert!(query_selector(&doc, root, ".foo-*")?.is_none());
        Ok(())
    }

    #[test]
    fn class_prefix_cascade_and_queries_share_the_parsed_quirks_mode() -> Result<(), SelectorError>
    {
        use ae_css::stylesheet::Stylesheet;
        use ae_render_tree::RenderTree;
        let css = Stylesheet::parse(
            ".foo-* {color:green} .FOO-* {color:red} .bAr {background-color:blue} body .bAr .child {color:red}",
        );
        let mut doc = Document::new()?;
        for (doctype, quirks) in [("", true), ("<!doctype html>", false)] {
            doc.set_document_html(&format!(
                "{doctype}<body><div class='FOO-a BAR'><b class=child></b></div>"
            ))?;
            let root = doc.root();
            let nodes = query_selector_all(&doc, root, "div,b")?;
            assert_eq!(nodes.len(), 2);
            let target = nodes[0];
            assert_eq!(matches_selector(&doc, target, ".foo-*")?, quirks);
            assert_eq!(matches_selector(&doc, target, ".FOO-*")?, !quirks);
            assert_eq!(matches_selector(&doc, target, ".bAr")?, quirks);
            assert_eq!(doc.attribute(target, "class")?, Some("FOO-a BAR"));
            let styles = RenderTree::build_with_sheets(&doc, std::slice::from_ref(&css));
            let style = styles.style(target).ok_or(SelectorError::Syntax)?;
            assert_eq!(
                style.current_color().to_u8_rgba(),
                if quirks {
                    [0, 128, 0, 255]
                } else {
                    [255, 0, 0, 255]
                }
            );
            assert_eq!(style.specified.contains("background-color"), quirks);
            assert_eq!(
                styles
                    .style(nodes[1])
                    .is_some_and(|s| s.specified.contains("color")),
                quirks
            );
        }
        Ok(())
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
    fn has_slotted_queries_follow_renaming_and_reprojection() -> Result<(), SelectorError> {
        use ae_dom::{ShadowOptions, ShadowRootMode, SlotAssignmentMode};
        let mut doc = Document::new()?;
        let settings = ShadowOptions {
            mode: ShadowRootMode::Open,
            delegates_focus: false,
            slot_assignment: SlotAssignmentMode::Named,
            clonable: false,
            serializable: false,
        };
        // Detached hosts must work too.
        let host = doc.create_element("div")?;
        let outer = doc.attach_shadow(host, settings)?;
        let inner_host = doc.create_element("section")?;
        doc.append_child(outer, inner_host)?;
        let inner = doc.attach_shadow(inner_host, settings)?;
        let slot = doc.create_element("slot")?;
        doc.append_child(inner, slot)?;
        let projected = doc.create_element("slot")?;
        doc.append_child(inner_host, projected)?;
        assert!(!matches_selector(&doc, slot, ":has-slotted")?);
        let text = doc.create_text("")?;
        doc.append_child(host, text)?;
        assert_eq!(query_selector_all(&doc, inner, ":has-slotted")?, vec![slot]);
        assert!(!matches_selector(&doc, slot, ":has-slotted(*)")?);
        doc.remove_child(host, text)?;
        let item = doc.create_element("span")?;
        doc.set_attribute(item, "slot", "foo")?;
        doc.append_child(host, item)?;
        assert!(!matches_selector(&doc, slot, ":has-slotted")?);
        doc.set_attribute(projected, "name", "foo")?;
        assert_eq!(
            query_selector(&doc, inner, ":has-slotted(span)")?,
            Some(slot)
        );
        doc.remove_attribute(projected, "name")?;
        assert!(!matches_selector(&doc, slot, ":has-slotted")?);
        doc.append_child(projected, item)?;
        assert!(matches_selector(&doc, slot, ":has-slotted(span)")?);
        assert!(!matches_selector(&doc, projected, ":has-slotted")?);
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
            get_elements_by_tag_name(&sample.document, root, "*", true)?.len(),
            6,
            "html, body, div, section, span, em"
        );
        assert_eq!(
            get_elements_by_tag_name(&sample.document, root, "DIV", true)?,
            vec![sample.div]
        );
        assert_eq!(
            get_elements_by_tag_name(&sample.document, root, "div", true)?,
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
    fn get_elements_by_name_matches_html_namespace_only() -> Result<(), SelectorError> {
        let mut sample = sample().map_err(SelectorError::Dom)?;
        sample
            .document
            .set_attribute(sample.span, "name", "field")
            .map_err(SelectorError::Dom)?;
        let svg = sample
            .document
            .create_element_ns(ae_dom::Namespace::Svg, "svg")
            .map_err(SelectorError::Dom)?;
        sample
            .document
            .set_attribute(svg, "name", "field")
            .map_err(SelectorError::Dom)?;
        sample
            .document
            .append_child(sample.body, svg)
            .map_err(SelectorError::Dom)?;
        let root = sample.document.root();
        assert_eq!(
            get_elements_by_name(&sample.document, root, "field")?,
            vec![sample.span]
        );
        assert_eq!(get_elements_by_name(&sample.document, root, "missing")?, []);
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

    #[test]
    fn selector_compile_cache_avoids_reparsing_same_text() -> Result<(), SelectorError> {
        let sample = sample().map_err(SelectorError::Dom)?;
        let root = sample.document.root();
        reset_selector_cache_stats();
        let first = query_selector(
            &sample.document,
            root,
            "div.card > section.card > span.item",
        )?;
        assert_eq!(first, Some(sample.span));
        let (parses_after_first, hits_after_first) = selector_cache_stats();
        assert_eq!(parses_after_first, 1);
        assert_eq!(hits_after_first, 0);

        let second = query_selector(
            &sample.document,
            root,
            "div.card > section.card > span.item",
        )?;
        assert_eq!(second, Some(sample.span));
        let (parses_after_second, hits_after_second) = selector_cache_stats();
        assert_eq!(parses_after_second, 1, "second query must not re-parse");
        assert_eq!(hits_after_second, 1);
        Ok(())
    }

    #[test]
    fn dom_bloom_mask_matches_style_bloom_mask() {
        for (prefix, key, lower) in [
            (None, "DIV", true),
            (None, "linearGradient", true),
            (Some(b'#'), "main-app", false),
            (Some(b'.'), "card-wide", false),
        ] {
            assert_eq!(
                ae_dom::bloom_mask_with(prefix, key, lower),
                ae_style::bloom::StyleBloom::mask_with(prefix, key, lower)
            );
        }
    }

    #[test]
    #[ignore = "DOM-04 scaling benchmark; run with --release --ignored --nocapture"]
    fn bench_selector_scaling() -> Result<(), SelectorError> {
        use std::io::Write as _;
        use std::time::Instant;
        fn measure(iters: u32, mut f: impl FnMut() -> bool) -> f64 {
            for _ in 0..10 {
                assert!(f());
            }
            let mut samples = Vec::with_capacity(5);
            for _ in 0..5 {
                let start = Instant::now();
                let mut hits = 0_u32;
                for _ in 0..iters {
                    if f() {
                        hits += 1;
                    }
                }
                assert_eq!(hits, iters);
                samples.push(start.elapsed().as_secs_f64() * 1_000_000.0 / f64::from(iters));
            }
            samples.sort_by(f64::total_cmp);
            samples[2]
        }

        for n in [1_000_usize, 10_000, 100_000] {
            let mut doc = Document::new()?;
            let root = doc.root();
            let body = doc.create_element("body")?;
            doc.append_child(root, body)?;
            let host = doc.create_element("div")?;
            let mut last = host;
            for i in 0..n {
                let card = doc.create_element("div")?;
                doc.set_attribute(card, "id", &format!("n-{i}"))?;
                doc.set_attribute(
                    card,
                    "class",
                    if i % 50 == 0 { "card rare" } else { "card" },
                )?;
                doc.append_child(host, card)?;
                last = card;
            }
            let target = doc.create_element("span")?;
            doc.set_attribute(target, "id", "target-last")?;
            doc.set_attribute(target, "class", "item special")?;
            doc.append_child(last, target)?;
            doc.append_child(body, host)?;

            let by_id = measure(2_000, || {
                doc.get_element_by_id("target-last").ok().flatten() == Some(target)
            });
            let qs_id = measure(2_000, || {
                query_selector(&doc, root, "#target-last").ok().flatten() == Some(target)
            });
            let qs_special = measure(2_000, || {
                query_selector(&doc, root, ".special").ok().flatten() == Some(target)
            });
            let qs_tag = measure(2_000, || {
                query_selector(&doc, root, "span").ok().flatten() == Some(target)
            });
            let qs_compound = measure(2_000, || {
                query_selector(&doc, root, "div.card > span.item")
                    .ok()
                    .flatten()
                    == Some(target)
            });
            let _ = writeln!(
                std::io::stdout().lock(),
                "DOM04_BENCH n={n} getElementById_us={by_id:.3} qs_id_us={qs_id:.3} qs_rare_class_us={qs_special:.3} qs_tag_span_us={qs_tag:.3} qs_compound_last_us={qs_compound:.3}"
            );
        }
        Ok(())
    }

    #[test]
    fn indexes_track_duplicates_reparenting_shadow_and_attr_updates() -> Result<(), SelectorError> {
        use ae_dom::{ShadowOptions, ShadowRootMode, SlotAssignmentMode};
        let mut doc = Document::new()?;
        let root = doc.root();
        let body = doc.create_element("body")?;
        doc.append_child(root, body)?;
        let first = doc.create_element("div")?;
        let second = doc.create_element("div")?;
        doc.set_attribute(first, "id", "dup")?;
        doc.set_attribute(second, "id", "dup")?;
        doc.set_attribute(first, "class", "alpha beta")?;
        doc.set_attribute(second, "class", "beta")?;
        // Detached elements must not enter the document index.
        assert_eq!(doc.get_element_by_id("dup")?, None);

        // Append second first, then insert first before second -> first wins tree order.
        doc.append_child(body, second)?;
        assert_eq!(doc.get_element_by_id("dup")?, Some(second));
        doc.insert_before(body, first, second)?;
        assert_eq!(doc.get_element_by_id("dup")?, Some(first));
        assert_eq!(query_selector(&doc, root, "#dup")?, Some(first));
        assert_eq!(query_selector_all(&doc, root, "#dup")?, vec![first, second]);
        assert_eq!(
            query_selector_all(&doc, root, ".beta")?,
            vec![first, second]
        );
        assert_eq!(query_selector_all(&doc, root, ".alpha")?, vec![first]);

        // Shadow tree nodes never leak into document indexes.
        let shadow = doc.attach_shadow(
            first,
            ShadowOptions {
                mode: ShadowRootMode::Open,
                delegates_focus: false,
                slot_assignment: SlotAssignmentMode::Named,
                clonable: false,
                serializable: false,
            },
        )?;
        let hidden = doc.create_element("span")?;
        doc.set_attribute(hidden, "id", "shadow-only")?;
        doc.append_child(shadow, hidden)?;
        assert_eq!(doc.get_element_by_id("shadow-only")?, None);

        // Updating and removing id/class updates buckets immediately.
        doc.set_attribute(first, "id", "renamed")?;
        assert_eq!(doc.get_element_by_id("dup")?, Some(second));
        assert_eq!(doc.get_element_by_id("renamed")?, Some(first));
        doc.remove_attribute(first, "class")?;
        assert_eq!(
            query_selector_all(&doc, root, ".alpha")?,
            Vec::<NodeSlot>::new()
        );
        assert_eq!(query_selector_all(&doc, root, ".beta")?, vec![second]);

        // Removing the node clears it from every index.
        doc.remove_child(body, second)?;
        assert_eq!(doc.get_element_by_id("dup")?, None);
        assert_eq!(
            query_selector_all(&doc, root, ".beta")?,
            Vec::<NodeSlot>::new()
        );
        Ok(())
    }
}
