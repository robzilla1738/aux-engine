//! Right-to-left selector matching, `:has()` evaluation, and rightmost-key rule indexing.
//!
//! Spec: W3C Selectors Level 4 §18 (evaluating a selector against an element tree),
//! §4.5 (relational pseudo-class), and §14 (combinators).

// Pseudo-class evaluation is a large flat spec dispatch (Selectors 4 §4-§13); grouping it
// into helper modules would duplicate the spec structure rather than clarify it.
#![allow(clippy::too_many_lines, clippy::match_same_arms)]

use std::collections::HashMap;

use ae_css::selector::{
    AttributeCaseSensitivity, AttributeOperator, AttributeSelector, Combinator, ComplexSelector,
    CompoundSelector, Directionality, NamespaceConstraint, NthSelector, PseudoClass, PseudoElement,
    RelativeSelector, SelectorKey, SelectorList, SimpleSelector,
};

use crate::bloom::StyleBloom;
use crate::element::Element;

/// Immutable context for one matching pass.
#[derive(Debug)]
pub struct MatchingContext<'a, E: Element> {
    /// Element considered `:scope` (scoped style resolution / `:has` anchor).
    pub scope: Option<&'a E>,
    /// Pseudo-element currently being resolved; element matching rejects pseudo-element
    /// selectors unless this matches exactly.
    pub pseudo: Option<&'a PseudoElement>,
    /// Namespace prefix mappings from `@namespace` rules.
    pub namespaces: &'a HashMap<String, String>,
    /// Optional ancestor Bloom filter for descendant-combinator pruning.
    pub bloom: Option<&'a StyleBloom>,
    /// Shadow host for `:host` matching inside a shadow tree.
    pub host: Option<&'a E>,
    /// Default namespace from `@namespace` rules without a prefix. When present, bare type
    /// and universal selectors match only this namespace (CSS Namespaces §2.1).
    pub default_namespace: Option<&'a str>,
}

impl<E: Element> Clone for MatchingContext<'_, E> {
    fn clone(&self) -> Self {
        Self {
            scope: self.scope,
            pseudo: self.pseudo,
            namespaces: self.namespaces,
            bloom: self.bloom,
            host: self.host,
            default_namespace: self.default_namespace,
        }
    }
}

impl<'a, E: Element> MatchingContext<'a, E> {
    /// Creates an unscoped context with no namespaces.
    #[must_use]
    pub fn unscoped(namespaces: &'a HashMap<String, String>) -> Self {
        Self {
            scope: None,
            pseudo: None,
            namespaces,
            bloom: None,
            host: None,
            default_namespace: None,
        }
    }
}

/// Evaluates whether any selector in the list matches the element.
///
/// Spec: W3C Selectors Level 4 §4.1 — a selector list matches if any member matches.
#[must_use]
pub fn matches_selector_list<E: Element>(
    list: &SelectorList,
    element: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    list.selectors
        .iter()
        .any(|selector| matches_complex(selector, element, ctx))
}

/// Evaluates a complex selector right-to-left against `element`.
///
/// Spec: W3C Selectors Level 4 §18.
#[must_use]
pub fn matches_complex<E: Element>(
    selector: &ComplexSelector,
    element: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    if selector.compounds.is_empty() {
        return false;
    }
    matches_at(selector, selector.compounds.len() - 1, element, ctx)
}

fn matches_at<E: Element>(
    selector: &ComplexSelector,
    idx: usize,
    element: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    if !matches_compound(&selector.compounds[idx], element, ctx) {
        return false;
    }
    if idx == 0 {
        return true;
    }
    let combinator = selector.combinators[idx - 1];
    match combinator {
        Combinator::Child => element
            .parent_element()
            .is_some_and(|parent| matches_at(selector, idx - 1, &parent, ctx)),
        Combinator::Descendant => {
            // Bloom pruning: the rightmost compound of the remaining prefix must match some
            // ancestor. If its strongest key is definitely absent from the ancestor chain,
            // the entire descendant scan can be skipped. False positives cost time only.
            if let Some(bloom) = ctx.bloom
                && idx >= 2
                && let Some(key) = prefix_key(selector, idx - 1)
                && !bloom.may_contain(&key)
            {
                return false;
            }
            let mut ancestor = element.parent_element();
            while let Some(current) = ancestor {
                if matches_at(selector, idx - 1, &current, ctx) {
                    return true;
                }
                ancestor = current.parent_element();
            }
            false
        }
        Combinator::NextSibling => element
            .prev_sibling_element()
            .is_some_and(|sibling| matches_at(selector, idx - 1, &sibling, ctx)),
        Combinator::SubsequentSibling => {
            let mut sibling = element.prev_sibling_element();
            while let Some(current) = sibling {
                if matches_at(selector, idx - 1, &current, ctx) {
                    return true;
                }
                sibling = current.prev_sibling_element();
            }
            false
        }
        // The column combinator requires table layout structure which belongs to the layout
        // engine; until N05+ wires column data in, it matches nothing rather than guessing.
        Combinator::Column => false,
    }
}

/// Extracts the strongest ancestor-trackable key from the rightmost compound of the
/// remaining selector prefix `compounds[..=idx]`.
fn prefix_key(selector: &ComplexSelector, idx: usize) -> Option<String> {
    let compound = selector.compounds.get(idx)?;
    let mut class_key = None;
    let mut type_key = None;
    for simple in &compound.simples {
        match simple {
            SimpleSelector::Id(id) => return Some(format!("#{}", id.as_str())),
            SimpleSelector::Class(class) => class_key = Some(format!(".{}", class.as_str())),
            // Type keys are ASCII-lowercased because HTML type matching is case-insensitive;
            // the element side of the bloom/index keys is lowercase by construction.
            SimpleSelector::Type { name, .. } => type_key = Some(name.to_ascii_lowercase()),
            _ => {}
        }
    }
    class_key.or(type_key)
}

/// Spec: CSS Namespaces Level 1 §2.1 — a type/universal selector without a namespace
/// component matches the default namespace when one is declared, and matches elements in any
/// namespace when none is declared. `|E` matches only no-namespace elements, `*|E` any
/// namespace, and `prefix|E` only the namespace bound to the prefix. Selectors using an
/// undeclared prefix never match (the rule should already have been invalidated at
/// stylesheet build time; this is defense in depth).
fn namespace_matches<E: Element>(
    constraint: Option<&NamespaceConstraint>,
    element: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    match constraint {
        None => match ctx.default_namespace {
            Some(default) => element.namespace() == default,
            None => true,
        },
        Some(NamespaceConstraint::Any) => true,
        Some(NamespaceConstraint::None) => element.namespace().is_empty(),
        Some(NamespaceConstraint::Prefix(prefix)) => ctx
            .namespaces
            .get(prefix)
            .is_some_and(|url| *url == element.namespace()),
    }
}

fn matches_compound<E: Element>(
    compound: &CompoundSelector,
    element: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    compound
        .simples
        .iter()
        .all(|simple| matches_simple(simple, element, ctx))
}

fn matches_simple<E: Element>(
    simple: &SimpleSelector,
    element: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    match simple {
        SimpleSelector::Universal(ns) => namespace_matches(ns.as_ref(), element, ctx),
        SimpleSelector::Type { namespace, name } => {
            if !namespace_matches(namespace.as_ref(), element, ctx) {
                return false;
            }
            // Selectors 4 §4.3: in HTML documents, type selectors matching HTML elements
            // compare ASCII case-insensitively; foreign-content (SVG/MathML) and XML document
            // elements compare case-sensitively.
            let tag = element.tag_name();
            if element.namespace() == "http://www.w3.org/1999/xhtml" {
                tag.eq_ignore_ascii_case(name)
            } else {
                tag == *name
            }
        }
        SimpleSelector::Class(class) => element.has_class(class),
        SimpleSelector::Id(id) => element.id().is_some_and(|el_id| el_id == *id),
        SimpleSelector::Attribute(attr) => matches_attribute(attr, element, ctx),
        SimpleSelector::PseudoClass(pseudo) => matches_pseudo_class(pseudo, element, ctx),
        SimpleSelector::PseudoElement(pe) => {
            // A pseudo-element selector only "matches" when we are computing style for that
            // exact pseudo-element. Legacy single-colon parsing already normalized into
            // PseudoElement variants in the parser.
            ctx.pseudo == Some(pe)
        }
        // CSS Nesting 1 §2.3: at the top level `&` is equivalent to `:scope` — the scoping
        // element when one is bound, otherwise the document root element.
        SimpleSelector::Nesting => match ctx.scope {
            Some(scope) => *scope == *element,
            None => element.is_root(),
        },
    }
}

fn matches_attribute<E: Element>(
    attr: &AttributeSelector,
    element: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    // CSS Namespaces 3 §2.2: an attribute selector without a namespace component matches
    // attributes in no namespace only (unlike type selectors, no default namespace applies);
    // `|attr` is explicitly no-namespace, `*|attr` any namespace, and `prefix|attr` only the
    // namespace bound to the prefix. This engine's element attributes are namespace-less
    // unless the embedder reports otherwise.
    let attr_ns = element.attribute_namespace(&attr.name);
    let namespace_ok = match attr.namespace.as_ref() {
        None | Some(NamespaceConstraint::None) => attr_ns.is_empty(),
        Some(NamespaceConstraint::Any) => true,
        Some(NamespaceConstraint::Prefix(prefix)) => ctx
            .namespaces
            .get(prefix)
            .is_some_and(|url| *url == attr_ns),
    };
    if !namespace_ok {
        return false;
    }
    let Some(actual) = element.attribute(&attr.name) else {
        return false;
    };
    let Some(expected) = attr.value.as_ref() else {
        return attr.operator == AttributeOperator::Exists;
    };
    let insensitive = attr.case_sensitivity == Some(AttributeCaseSensitivity::AsciiCaseInsensitive);
    let (actual_cmp, expected_cmp) = if insensitive {
        (actual.to_ascii_lowercase(), expected.to_ascii_lowercase())
    } else {
        (actual.clone(), expected.clone())
    };
    match attr.operator {
        AttributeOperator::Exists => true,
        AttributeOperator::Exact => actual_cmp == expected_cmp,
        AttributeOperator::Includes => {
            !expected_cmp.is_empty()
                && actual_cmp
                    .split_ascii_whitespace()
                    .any(|token| token == expected_cmp)
        }
        AttributeOperator::DashMatch => {
            actual_cmp == expected_cmp
                || actual_cmp
                    .strip_prefix(expected_cmp.as_str())
                    .is_some_and(|rest| rest.starts_with('-'))
        }
        AttributeOperator::Prefix => {
            !expected_cmp.is_empty() && actual_cmp.starts_with(expected_cmp.as_str())
        }
        AttributeOperator::Suffix => {
            !expected_cmp.is_empty() && actual_cmp.ends_with(expected_cmp.as_str())
        }
        AttributeOperator::Substring => {
            !expected_cmp.is_empty() && actual_cmp.contains(expected_cmp.as_str())
        }
    }
}

/// Counts preceding (or following) sibling elements of `element`, optionally filtered by
/// same-type or an `of S` selector list.
fn sibling_index<E: Element>(
    element: &E,
    forward_from_start: bool,
    of_type: bool,
    of: Option<&SelectorList>,
    ctx: &MatchingContext<'_, E>,
) -> usize {
    let mut count = 0_usize;
    if forward_from_start {
        let mut sibling = element.prev_sibling_element();
        while let Some(current) = sibling {
            if sibling_counts(element, &current, of_type, of, ctx) {
                count += 1;
            }
            sibling = current.prev_sibling_element();
        }
        count + 1
    } else {
        let mut sibling = element.next_sibling_element();
        while let Some(current) = sibling {
            if sibling_counts(element, &current, of_type, of, ctx) {
                count += 1;
            }
            sibling = current.next_sibling_element();
        }
        count + 1
    }
}

fn sibling_counts<E: Element>(
    element: &E,
    candidate: &E,
    of_type: bool,
    of: Option<&SelectorList>,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    if of_type && candidate.tag_name() != element.tag_name() {
        return false;
    }
    if let Some(list) = of
        && !matches_selector_list(list, candidate, ctx)
    {
        return false;
    }
    true
}

fn count_of_type_siblings<E: Element>(element: &E) -> (usize, usize) {
    let mut before = 0_usize;
    let mut after = 0_usize;
    let tag = element.tag_name();
    let mut sib = element.prev_sibling_element();
    while let Some(current) = sib {
        if current.tag_name() == tag {
            before += 1;
        }
        sib = current.prev_sibling_element();
    }
    let mut sib = element.next_sibling_element();
    while let Some(current) = sib {
        if current.tag_name() == tag {
            after += 1;
        }
        sib = current.next_sibling_element();
    }
    (before, after)
}

fn matches_nth<E: Element>(
    nth: &NthSelector,
    element: &E,
    from_end: bool,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    // Selectors 4 §13.3.1: the `of S` clause first filters the sibling list — the subject
    // element itself must also match `S`, otherwise the pseudo-class cannot match at all.
    if let Some(of) = &nth.of
        && !matches_selector_list(of, element, ctx)
    {
        return false;
    }
    // An+B indexing applies within the filtered sibling list, counting the subject itself.
    let index = sibling_index(element, !from_end, false, nth.of.as_ref(), ctx);
    nth.an_plus_b.matches(index)
}

/// Whether the element is of a type that can be open (`details`, `dialog`, `select` picker
/// popups) per HTML §4.11 and the Selectors 4 open-state pseudo-class definition.
fn element_can_open<E: Element>(element: &E) -> bool {
    matches!(element.tag_name().as_str(), "details" | "dialog" | "select")
}

fn matches_pseudo_class<E: Element>(
    pseudo: &PseudoClass,
    element: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    let state = element.state();
    match pseudo {
        PseudoClass::Root => element.is_root(),
        PseudoClass::Empty => element.is_empty_element(),
        PseudoClass::FirstChild => element.prev_sibling_element().is_none(),
        PseudoClass::LastChild => element.next_sibling_element().is_none(),
        PseudoClass::OnlyChild => {
            element.prev_sibling_element().is_none() && element.next_sibling_element().is_none()
        }
        PseudoClass::FirstOfType => count_of_type_siblings(element).0 == 0,
        PseudoClass::LastOfType => count_of_type_siblings(element).1 == 0,
        PseudoClass::OnlyOfType => count_of_type_siblings(element) == (0, 0),
        PseudoClass::NthChild(nth) => matches_nth(nth, element, false, ctx),
        PseudoClass::NthLastChild(nth) => matches_nth(nth, element, true, ctx),
        PseudoClass::NthOfType(an) => an.matches(count_of_type_siblings(element).0 + 1),
        PseudoClass::NthLastOfType(an) => an.matches(count_of_type_siblings(element).1 + 1),
        PseudoClass::NthCol(_) | PseudoClass::NthLastCol(_) => false,
        PseudoClass::Is(list) | PseudoClass::Where(list) => {
            matches_selector_list(list, element, ctx)
        }
        PseudoClass::Not(list) => !matches_selector_list(list, element, ctx),
        PseudoClass::Has(relatives) => relatives
            .iter()
            .any(|relative| matches_relative(relative, element, ctx)),
        // Selectors 4 §10.4: `:defined` matches standard elements always, and custom
        // elements only once registered/upgraded. No custom-element registry exists in this
        // engine milestone, so hyphenated (custom-element-form) tags are honestly undefined.
        PseudoClass::Defined => !element.tag_name().contains('-') || element.is_defined_custom(),
        PseudoClass::Dir(dir) => {
            let actual = element.directionality();
            match dir {
                Directionality::Ltr => actual == "ltr",
                Directionality::Rtl => actual == "rtl",
            }
        }
        PseudoClass::Lang(ranges) => {
            let Some(lang) = element.lang().or_else(|| {
                let mut ancestor = element.parent_element();
                let mut found = None;
                while let Some(a) = ancestor {
                    if let Some(l) = a.lang() {
                        found = Some(l);
                        break;
                    }
                    ancestor = a.parent_element();
                }
                found
            }) else {
                return false;
            };
            ranges.iter().any(|range| lang_matches(range, &lang))
        }
        PseudoClass::AnyLink | PseudoClass::Link => state.link,
        PseudoClass::Visited => state.visited,
        // `:local-link` requires comparing the hyperlink target URL against the document
        // URL including fragment position; URL resolution belongs to the navigation/DOM
        // milestone, so matching nothing is the honest conservative behavior rather than
        // overstating every link as local.
        PseudoClass::LocalLink => false,
        PseudoClass::Target => state.target,
        PseudoClass::TargetWithin => {
            if state.target {
                return true;
            }
            let mut child = element.first_child_element();
            while let Some(current) = child {
                if matches_pseudo_class(&PseudoClass::TargetWithin, &current, ctx) {
                    return true;
                }
                child = current.next_sibling_element();
            }
            false
        }
        PseudoClass::Scope => match ctx.scope {
            Some(scope) => *scope == *element,
            None => element.is_root(),
        },
        PseudoClass::Hover => state.hover,
        PseudoClass::Active => state.active,
        PseudoClass::Focus => state.focus,
        PseudoClass::FocusVisible => state.focus_visible,
        PseudoClass::FocusWithin => {
            if state.focus || state.focus_within {
                return true;
            }
            let mut child = element.first_child_element();
            while let Some(current) = child {
                if matches_pseudo_class(&PseudoClass::FocusWithin, &current, ctx) {
                    return true;
                }
                child = current.next_sibling_element();
            }
            false
        }
        PseudoClass::Playing => state.playing,
        PseudoClass::Paused => state.paused,
        PseudoClass::Seeking
        | PseudoClass::Buffering
        | PseudoClass::Stalled
        | PseudoClass::Muted
        | PseudoClass::VolumeLocked => false,
        // Selectors 4 §4.5/HTML §4.11: `:open` matches details/dialog/select elements (and
        // picker-popup inputs) that are actually open — never unopenable elements.
        PseudoClass::Open => state.open && element_can_open(element),
        // CSSWG resolved (2024-11, csswg-drafts#11039) to remove `:closed` from Selectors 4;
        // it remains parseable for input recovery but is an unsupported feature that matches
        // nothing, exactly like other unimplemented pseudo-classes.
        PseudoClass::Closed => false,
        PseudoClass::PopoverOpen => state.popover_open,
        PseudoClass::Modal => state.modal,
        PseudoClass::Fullscreen => state.fullscreen,
        PseudoClass::PictureInPicture => false,
        PseudoClass::Enabled => state.enabled,
        PseudoClass::Disabled => state.disabled,
        PseudoClass::ReadOnly => state.read_only,
        PseudoClass::ReadWrite => state.read_write,
        PseudoClass::PlaceholderShown => state.placeholder_shown,
        PseudoClass::Autofill => state.autofill,
        PseudoClass::Default => state.default,
        PseudoClass::Checked => state.checked,
        PseudoClass::Unchecked => !state.checked && (state.enabled || state.disabled),
        PseudoClass::Indeterminate => state.indeterminate,
        PseudoClass::Valid => state.valid,
        PseudoClass::Invalid => state.invalid,
        PseudoClass::InRange => state.in_range,
        PseudoClass::OutOfRange => state.out_of_range,
        PseudoClass::Required => state.required,
        PseudoClass::Optional => state.optional,
        PseudoClass::UserValid => state.user_valid,
        PseudoClass::UserInvalid => state.user_invalid,
        PseudoClass::Blank => state.blank,
        PseudoClass::Current | PseudoClass::Past | PseudoClass::Future => false,
        PseudoClass::Host => {
            ctx.host.is_some_and(|host| *host == *element) || element.is_shadow_host()
        }
        PseudoClass::HostSelector(list) => {
            (ctx.host.is_some_and(|host| *host == *element) || element.is_shadow_host())
                && matches_selector_list(list, element, ctx)
        }
        PseudoClass::HostContext(_) => false,
        PseudoClass::CustomState(_) => false,
    }
}

/// Basic language-range matching (`*` or prefix match on hyphenated subtags).
///
/// Spec: W3C Selectors Level 4 §7.2 and RFC 4647 basic filtering.
fn lang_matches(range: &str, lang: &str) -> bool {
    if range == "*" {
        return !lang.is_empty();
    }
    let range = range.to_ascii_lowercase();
    let lang = lang.to_ascii_lowercase();
    lang == range
        || lang
            .strip_prefix(range.as_str())
            .is_some_and(|rest| rest.starts_with('-'))
}

/// Evaluates one `:has()` relative selector against descendants/siblings of the anchor.
///
/// Spec: W3C Selectors Level 4 §4.5 — a relative selector is *absolutized* by prepending
/// `:scope` with the leading combinator (implicitly descendant), then evaluated with the
/// anchor as the scope element. Absolutization is what makes `div:has(.a .b)` false when the
/// anchor itself is the only `.a`: the `.a` compound must match a *descendant* of the anchor,
/// never the anchor, because the implicit leading combinator connects it to `:scope`.
fn matches_relative<E: Element>(
    relative: &RelativeSelector,
    anchor: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    // Build the absolutized selector: `:scope <combinator> <relative-selector>`.
    let absolutized = absolutize_relative(relative);
    let Some(absolutized) = absolutized else {
        return false;
    };
    // Do NOT pass `ctx.bloom` into `:has()` matching: `ctx.bloom` only contains ancestors of
    // `anchor`, NOT descendants or siblings of `anchor`, so pruning against it causes false
    // negatives on selectors like `div:has(.a .b)` or `div:has(+ .a .b)`.
    let scoped_ctx = MatchingContext {
        scope: Some(anchor),
        pseudo: ctx.pseudo,
        namespaces: ctx.namespaces,
        bloom: None,
        host: ctx.host,
        default_namespace: ctx.default_namespace,
    };
    let has_inner_combinators = !relative.selector.combinators.is_empty();
    let has_inner_sibling = relative
        .selector
        .combinators
        .iter()
        .any(|c| matches!(c, Combinator::NextSibling | Combinator::SubsequentSibling));
    match relative.combinator {
        // For descendant and child leading combinators the subject of the absolutized
        // selector can be any descendant of the anchor: `:scope > .a .b` still allows `.b`
        // arbitrarily deep, so the full subtree must be searched either way.
        Combinator::Descendant | Combinator::Child => {
            matches_in_subtree(&absolutized, anchor, &scoped_ctx)
        }
        Combinator::NextSibling => {
            if has_inner_sibling {
                // e.g. `div:has(+ .a + .b)` or `div:has(+ .a ~ .b .c)`: subject can be any
                // subsequent sibling of `anchor` or a descendant of one.
                let mut sibling = anchor.next_sibling_element();
                while let Some(current) = sibling {
                    if matches_complex(&absolutized, &current, &scoped_ctx)
                        || matches_in_subtree(&absolutized, &current, &scoped_ctx)
                    {
                        return true;
                    }
                    sibling = current.next_sibling_element();
                }
                false
            } else {
                anchor.next_sibling_element().is_some_and(|next| {
                    matches_complex(&absolutized, &next, &scoped_ctx)
                        || (has_inner_combinators
                            && matches_in_subtree(&absolutized, &next, &scoped_ctx))
                })
            }
        }
        Combinator::SubsequentSibling => {
            let mut sibling = anchor.next_sibling_element();
            while let Some(current) = sibling {
                if matches_complex(&absolutized, &current, &scoped_ctx)
                    || (has_inner_combinators
                        && matches_in_subtree(&absolutized, &current, &scoped_ctx))
                {
                    return true;
                }
                sibling = current.next_sibling_element();
            }
            false
        }
        Combinator::Column => false,
    }
}

/// Prepends a `:scope` compound to a relative selector, producing the absolutized complex
/// selector per Selectors 4 §4.5. Returns `None` if representation invariants are violated.
fn absolutize_relative(relative: &RelativeSelector) -> Option<ComplexSelector> {
    let scope_compound = CompoundSelector {
        simples: vec![SimpleSelector::PseudoClass(PseudoClass::Scope)],
    };
    let mut compounds = Vec::with_capacity(relative.selector.compounds.len() + 1);
    compounds.push(scope_compound);
    compounds.extend(relative.selector.compounds.iter().cloned());
    let mut combinators = Vec::with_capacity(relative.selector.combinators.len() + 1);
    combinators.push(relative.combinator);
    combinators.extend(relative.selector.combinators.iter().copied());
    ComplexSelector::new(compounds, combinators)
}

/// Depth-first search for any descendant of `root` matching the absolutized selector.
fn matches_in_subtree<E: Element>(
    selector: &ComplexSelector,
    root: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    let mut child = root.first_child_element();
    while let Some(current) = child {
        if matches_complex(selector, &current, ctx) || matches_in_subtree(selector, &current, ctx) {
            return true;
        }
        child = current.next_sibling_element();
    }
    false
}

/// Whether every feature used anywhere in the selector list is actually implemented by this
/// engine's matcher — the honesty check behind `@supports selector()`.
///
/// Spec: CSS Conditional Rules Level 5 §2.2 — `selector()` is true when the UA supports the
/// selector. Parsing a pseudo-class is not support: features that depend on unimplemented
/// subsystems (media element states, table column structure, custom element states, local
/// link URL comparison) evaluate false here rather than overstating support.
#[must_use]
pub fn selector_list_is_supported(list: &SelectorList) -> bool {
    list.selectors.iter().all(complex_is_supported)
}

fn complex_is_supported(selector: &ComplexSelector) -> bool {
    // The column combinator requires table layout structure (layout milestone).
    if selector.combinators.contains(&Combinator::Column) {
        return false;
    }
    selector.compounds.iter().all(|compound| {
        compound.simples.iter().all(|simple| match simple {
            SimpleSelector::PseudoClass(pseudo) => pseudo_class_is_supported(pseudo),
            // Pseudo-elements parse but are not yet resolved as styleable boxes; support
            // claims are limited to what the matching context can evaluate.
            SimpleSelector::PseudoElement(pe) => matches!(
                pe,
                PseudoElement::Before
                    | PseudoElement::After
                    | PseudoElement::FirstLine
                    | PseudoElement::FirstLetter
                    | PseudoElement::Selection
                    | PseudoElement::Marker
                    | PseudoElement::Placeholder
            ),
            _ => true,
        })
    })
}

fn pseudo_class_is_supported(pseudo: &PseudoClass) -> bool {
    match pseudo {
        PseudoClass::Is(list) | PseudoClass::Where(list) | PseudoClass::Not(list) => {
            selector_list_is_supported(list)
        }
        PseudoClass::Has(relatives) => relatives
            .iter()
            .all(|relative| complex_is_supported(&relative.selector)),
        PseudoClass::NthChild(nth) | PseudoClass::NthLastChild(nth) => {
            nth.of.as_ref().is_none_or(selector_list_is_supported)
        }
        // Unimplemented subsystems: media element states, table columns, time-dimensional
        // pseudo-classes, custom element states, shadow host context, and local-link URL
        // comparison all honestly report unsupported.
        PseudoClass::Closed
        | PseudoClass::Seeking
        | PseudoClass::Buffering
        | PseudoClass::Stalled
        | PseudoClass::Muted
        | PseudoClass::VolumeLocked
        | PseudoClass::PictureInPicture
        | PseudoClass::NthCol(_)
        | PseudoClass::NthLastCol(_)
        | PseudoClass::Current
        | PseudoClass::Past
        | PseudoClass::Future
        | PseudoClass::CustomState(_)
        | PseudoClass::HostContext(_)
        | PseudoClass::LocalLink => false,
        _ => true,
    }
}

/// Rule index bucketing compiled style rules by their rightmost key.
///
/// Spec: Stylo-style hashing described in Servo's style system; correctness is independent
/// of bucketing because universal-bucket rules are always candidate-checked.
#[derive(Debug, Default)]
pub struct RuleIndex {
    by_id: HashMap<String, Vec<usize>>,
    by_class: HashMap<String, Vec<usize>>,
    by_type: HashMap<String, Vec<usize>>,
    by_attribute: HashMap<String, Vec<usize>>,
    by_pseudo: HashMap<String, Vec<usize>>,
    universal: Vec<usize>,
    len: usize,
}

impl RuleIndex {
    /// Creates an empty index.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts rule `index` under the rightmost key of each complex selector.
    /// Rules whose selector list has multiple keys are inserted once per distinct key bucket,
    /// or into the universal bucket when no selective key exists.
    pub fn insert(&mut self, selectors: &SelectorList, index: usize) {
        let mut inserted = false;
        let mut seen_keys: Vec<String> = Vec::new();
        for selector in &selectors.selectors {
            let key = selector.rightmost_key();
            let (bucket_name, map_key) = match &key {
                SelectorKey::Id(v) => ("id", v.clone()),
                SelectorKey::Class(v) => ("class", v.clone()),
                SelectorKey::Type(v) => ("type", v.clone()),
                SelectorKey::Attribute(v) => ("attr", v.clone()),
                SelectorKey::PseudoClass(v) => ("pseudo", v.clone()),
                SelectorKey::Universal => ("universal", String::new()),
            };
            let dedupe_key = format!("{bucket_name}:{map_key}");
            if seen_keys.contains(&dedupe_key) {
                continue;
            }
            seen_keys.push(dedupe_key);
            inserted = true;
            match key {
                SelectorKey::Id(v) => self.by_id.entry(v).or_default().push(index),
                SelectorKey::Class(v) => self.by_class.entry(v).or_default().push(index),
                SelectorKey::Type(v) => self
                    .by_type
                    .entry(v.to_ascii_lowercase())
                    .or_default()
                    .push(index),
                SelectorKey::Attribute(v) => self.by_attribute.entry(v).or_default().push(index),
                SelectorKey::PseudoClass(v) => self.by_pseudo.entry(v).or_default().push(index),
                SelectorKey::Universal => self.universal.push(index),
            }
        }
        if !inserted {
            self.universal.push(index);
        }
        self.len += 1;
    }

    /// Number of indexed rules.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether the index is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Collects candidate rule indices for `element` (deduplicated, unsorted).
    ///
    /// Every bucket the element could possibly match is queried; missing entries in selective
    /// buckets imply non-candidates are skipped. Universal rules are always candidates.
    #[must_use]
    pub fn candidates<E: Element>(&self, element: &E) -> Vec<usize> {
        let mut out: Vec<usize> = Vec::new();
        let mut seen: Vec<usize> = Vec::new();
        let mut push_all = |indices: &Vec<usize>| {
            for idx in indices {
                if !seen.contains(idx) {
                    seen.push(*idx);
                    out.push(*idx);
                }
            }
        };
        push_all(&self.universal);
        if let Some(id) = element.id()
            && let Some(indices) = self.by_id.get(&id)
        {
            push_all(indices);
        }
        if let Some(classes) = element.class_attr() {
            for class in classes.split_ascii_whitespace() {
                if let Some(indices) = self.by_class.get(class) {
                    push_all(indices);
                }
            }
        }
        if let Some(indices) = self
            .by_type
            .get(element.tag_name().to_ascii_lowercase().as_str())
        {
            push_all(indices);
        }
        // Attribute and pseudo buckets cannot be probed without knowing which attributes the
        // selector needs; conservatively include all rules in those buckets. They remain far
        // smaller than the universal set in real sheets.
        for indices in self.by_attribute.values() {
            push_all(indices);
        }
        for indices in self.by_pseudo.values() {
            push_all(indices);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::element::{TestElement, TestTree};
    use ae_css::selector::parse_selector_list_str;
    use std::collections::HashMap;
    use std::rc::Rc;

    fn setup() -> (Rc<TestTree>, HashMap<String, String>) {
        (Rc::new(TestTree::new()), HashMap::new())
    }

    fn ctx(namespaces: &HashMap<String, String>) -> MatchingContext<'_, TestElement> {
        MatchingContext::unscoped(namespaces)
    }

    fn matches(sel: &str, el: &TestElement, namespaces: &HashMap<String, String>) -> bool {
        let list = parse_selector_list_str(sel);
        let Ok(list) = list else { return false };
        matches_selector_list(&list, el, &ctx(namespaces))
    }

    #[test]
    fn has_implicit_descendant_never_matches_anchor_itself() {
        // Probe regression: `div:has(.a .b)` on <div class=a><span class=b> must be FALSE
        // because .a inside the relative selector must be a descendant of the anchor,
        // not the anchor itself (Selectors 4 §4.5 absolutization).
        let (tree, ns) = setup();
        let div_idx = tree.add("div", None);
        let span_idx = tree.add("span", Some(div_idx));
        let div = tree.element(div_idx);
        div.add_class("a");
        tree.element(span_idx).add_class("b");
        assert!(!matches("div:has(.a .b)", &div, &ns));

        // But with an intermediate .a descendant it is true.
        let mid_idx = tree.add("section", Some(div_idx));
        tree.element(mid_idx).add_class("a");
        // reorder: span inside section
        let tree2 = Rc::new(TestTree::new());
        let d2 = tree2.add("div", None);
        let sec = tree2.add("section", Some(d2));
        let sp = tree2.add("span", Some(sec));
        tree2.element(sec).add_class("a");
        tree2.element(sp).add_class("b");
        assert!(matches("div:has(.a .b)", &tree2.element(d2), &ns));
    }

    #[test]
    fn has_child_relative_selector_searches_descendant_chain() {
        // Probe regression: `div:has(> .a .b)` — child .a of the anchor, with .b anywhere
        // inside that child — must be true.
        let (tree, ns) = setup();
        let div_idx = tree.add("div", None);
        let sec_idx = tree.add("section", Some(div_idx));
        let span_idx = tree.add("span", Some(sec_idx));
        tree.element(sec_idx).add_class("a");
        tree.element(span_idx).add_class("b");
        let div = tree.element(div_idx);
        assert!(matches("div:has(> .a .b)", &div, &ns));

        // .a as a grandchild (not child) must NOT match the child combinator form.
        let tree2 = Rc::new(TestTree::new());
        let d2 = tree2.add("div", None);
        let wrap = tree2.add("article", Some(d2));
        let sec2 = tree2.add("section", Some(wrap));
        let sp2 = tree2.add("span", Some(sec2));
        tree2.element(sec2).add_class("a");
        tree2.element(sp2).add_class("b");
        assert!(!matches("div:has(> .a .b)", &tree2.element(d2), &ns));
        // but the plain descendant form matches.
        assert!(matches("div:has(.a .b)", &tree2.element(d2), &ns));
    }

    #[test]
    fn has_sibling_relative_selectors() {
        let (tree, ns) = setup();
        let parent = tree.add("div", None);
        let a = tree.add("span", Some(parent));
        let b = tree.add("em", Some(parent));
        tree.element(b).add_class("x");
        let el_a = tree.element(a);
        assert!(matches("span:has(+ .x)", &el_a, &ns));
        assert!(matches("span:has(~ .x)", &el_a, &ns));
        assert!(!matches("em:has(+ .x)", &tree.element(b), &ns));
    }

    #[test]
    fn nth_child_of_s_requires_subject_to_match() {
        // Probe regression: :nth-child(2 of .x) on an element without class x must be false
        // even when two siblings have class x.
        let (tree, ns) = setup();
        let parent = tree.add("div", None);
        let s1 = tree.add("span", Some(parent));
        let target = tree.add("em", Some(parent));
        tree.element(s1).add_class("x");
        let el = tree.element(target);
        // target is the second child but doesn't match .x: must be false.
        assert!(!matches("em:nth-child(2 of .x)", &el, &ns));
        // target with class x: counts among filtered siblings — s1 is 1st, target 2nd → true.
        el.add_class("x");
        assert!(matches("em:nth-child(2 of .x)", &el, &ns));
        // plain nth-child still counts all siblings.
        assert!(matches("em:nth-child(2)", &el, &ns));
    }

    #[test]
    fn html_type_selectors_match_ascii_case_insensitively() {
        // Probe regression: DIV must match HTML div elements.
        let (tree, ns) = setup();
        let idx = tree.add("div", None);
        let el = tree.element(idx);
        assert!(matches("DIV", &el, &ns));
        assert!(matches("Div", &el, &ns));
        assert!(matches("div", &el, &ns));
    }

    #[test]
    fn default_namespace_constrains_bare_type_selectors() {
        let (tree, _ns) = setup();
        let idx = tree.add("div", None);
        let el = tree.element(idx);
        let mut namespaces = HashMap::new();
        // With no default namespace: bare type matches any namespace.
        assert!(matches("div", &el, &namespaces));
        // With default HTML namespace declared: still matches (element is HTML).
        let list = parse_selector_list_str("div");
        let Ok(list) = list else { return };
        let context = MatchingContext {
            scope: None,
            pseudo: None,
            namespaces: &namespaces,
            bloom: None,
            host: None,
            default_namespace: Some("http://www.w3.org/1999/xhtml"),
        };
        assert!(matches_selector_list(&list, &el, &context));
        // With a default SVG namespace: bare `div` no longer matches HTML elements.
        let context = MatchingContext {
            scope: None,
            pseudo: None,
            namespaces: &namespaces,
            bloom: None,
            host: None,
            default_namespace: Some("http://www.w3.org/2000/svg"),
        };
        assert!(!matches_selector_list(&list, &el, &context));
        namespaces.insert(
            "xhtml".to_owned(),
            "http://www.w3.org/1999/xhtml".to_owned(),
        );
    }

    #[test]
    fn open_matches_openable_elements_closed_is_removed_nonstandard() {
        let (tree, ns) = setup();
        let idx = tree.add("details", None);
        let el = tree.element(idx);
        // details starts closed: :open false. `:closed` was removed from Selectors 4 by
        // CSSWG resolution (2024-11, csswg-drafts#11039) and never matches anything.
        assert!(!matches("details:open", &el, &ns));
        assert!(!matches("details:closed", &el, &ns));
        el.set_state(|state| state.open = true);
        assert!(matches("details:open", &el, &ns));
        assert!(!matches("details:closed", &el, &ns));
        // Non-openable elements never match :open even if their state bit is set.
        let div_idx = tree.add("div", None);
        let div = tree.element(div_idx);
        div.set_state(|state| state.open = true);
        assert!(!matches("div:open", &div, &ns));
    }

    #[test]
    fn supports_selector_audit_reflects_real_support() {
        let supported = parse_selector_list_str("div:has(> .a):nth-child(2n of .x)");
        if let Ok(list) = supported {
            assert!(selector_list_is_supported(&list));
        }
        let unsupported = parse_selector_list_str("video:seeking");
        if let Ok(list) = unsupported {
            assert!(!selector_list_is_supported(&list));
        }
        let column = parse_selector_list_str("td || th");
        if let Ok(list) = column {
            assert!(!selector_list_is_supported(&list));
        }
    }

    #[test]
    fn bloom_pruning_never_changes_results() {
        let (tree, ns) = setup();
        let outer = tree.add("div", None);
        let mid = tree.add("section", Some(outer));
        let leaf = tree.add("span", Some(mid));
        tree.element(outer).add_class("outer");
        let leaf_el = tree.element(leaf);
        let list = parse_selector_list_str(".outer span");
        let Ok(list) = list else { return };
        let mut bloom = crate::bloom::StyleBloom::new();
        bloom.push("div");
        bloom.push(".outer");
        bloom.push("section");
        let context = MatchingContext {
            scope: None,
            pseudo: None,
            namespaces: &ns,
            bloom: Some(&bloom),
            host: None,
            default_namespace: None,
        };
        assert!(matches_selector_list(&list, &leaf_el, &context));
        // A correctly-populated bloom never changes results — it only prunes work. The
        // non-matching selector must agree with and without the filter.
        let miss = parse_selector_list_str(".absent-class span");
        if let Ok(miss) = miss {
            assert!(!matches_selector_list(&miss, &leaf_el, &context));
        }
        let no_bloom = MatchingContext {
            scope: None,
            pseudo: None,
            namespaces: &ns,
            bloom: None,
            host: None,
            default_namespace: None,
        };
        if let Ok(miss) = parse_selector_list_str(".absent-class span") {
            assert!(!matches_selector_list(&miss, &leaf_el, &no_bloom));
        }
        assert!(matches_selector_list(&list, &leaf_el, &no_bloom));
    }

    #[test]
    fn has_adjacent_sibling_with_descendant_subject() {
        // Spec: Selectors 4 §4.5 — `:has(+ .x .y)` anchors `.y` below the sibling root `.x`,
        // which must itself be the anchor's adjacent next sibling.
        let (tree, ns) = setup();
        let root = tree.add("main", None);
        let anchor = tree.add("div", Some(root));
        tree.element(anchor).add_class("a");
        let x = tree.add("section", Some(root));
        tree.element(x).add_class("x");
        let y = tree.add("span", Some(x));
        tree.element(y).add_class("y");
        let tail = tree.add("aside", Some(root));
        // A `.y` inside the anchor itself must never satisfy the sibling-relative selector.
        let inner = tree.add("em", Some(anchor));
        tree.element(inner).add_class("y");

        let el = tree.element(anchor);
        assert!(matches("div:has(+ .x .y)", &el, &ns));
        assert!(matches("div:has(+ .x > .y)", &el, &ns));
        assert!(matches("div:has(~ .x .y)", &el, &ns));
        assert!(!matches("div:has(+ .x .missing)", &el, &ns));
        assert!(!matches("div:has(+ .y .y)", &el, &ns));
        assert!(!matches("aside:has(~ .x .y)", &tree.element(tail), &ns));
    }

    #[test]
    fn has_sibling_chains_cross_into_sibling_subtrees() {
        // main > div.a, section.x > span.y, aside.z > em.w
        let (tree, ns) = setup();
        let root = tree.add("main", None);
        let anchor = tree.add("div", Some(root));
        let x = tree.add("section", Some(root));
        let y = tree.add("span", Some(x));
        let z = tree.add("aside", Some(root));
        let w = tree.add("em", Some(z));
        tree.element(x).add_class("x");
        tree.element(y).add_class("y");
        tree.element(z).add_class("z");
        tree.element(w).add_class("w");

        let el = tree.element(anchor);
        assert!(matches("div:has(+ .x > .y)", &el, &ns));
        assert!(matches("div:has(~ .x .y)", &el, &ns));
        assert!(matches("div:has(~ .z > .w)", &el, &ns));
        assert!(!matches("div:has(+ .z > .w)", &el, &ns));
        assert!(!matches("div:has(~ .missing .y)", &el, &ns));
    }

    #[test]
    fn has_leading_sibling_chains_do_not_escape_the_shared_parent() {
        // Spec: Selectors 4 §14 — sibling combinators only relate elements with the same parent.
        let (tree, ns) = setup();
        let root = tree.add("main", None);
        let left = tree.add("div", Some(root));
        let a = tree.add("p", Some(left));
        let right = tree.add("div", Some(root));
        let x = tree.add("p", Some(right));
        tree.element(x).add_class("x");
        assert!(!matches("p:has(+ .x)", &tree.element(a), &ns));
        assert!(!matches("p:has(~ .x)", &tree.element(a), &ns));
    }

    #[test]
    fn has_inside_functional_pseudo_classes_matches() {
        let (tree, ns) = setup();
        let root = tree.add("main", None);
        let parent = tree.add("div", Some(root));
        let child = tree.add("span", Some(parent));
        tree.element(parent).add_class("a");
        tree.element(child).add_class("b");
        let el = tree.element(parent);
        assert!(matches("div:is(:has(> .b))", &el, &ns));
        assert!(matches("div:where(:has(> .b))", &el, &ns));
        assert!(!matches("div:not(:has(> .b))", &el, &ns));
        assert!(matches("div:not(:has(> .missing))", &el, &ns));
        assert!(matches("div:nth-child(1 of :has(> .b))", &el, &ns));
        assert!(!matches("div:nth-child(2 of :has(> .b))", &el, &ns));
    }
}
