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
use crate::element::{Element, HTML_NAMESPACE};

/// Immutable context for one matching pass.
#[derive(Debug)]
pub struct MatchingContext<'a, E: Element> {
    /// Element considered `:scope` (scoped style resolution / `:has` anchor).
    pub scope: Option<&'a E>,
    /// Pseudo-element currently being resolved; element matching rejects pseudo-element
    /// selectors unless this matches exactly.
    pub pseudo: Option<&'a PseudoElement>,
    /// Full tree-abiding pseudo-element chain being resolved, ending at `pseudo`.
    /// Empty for an element or an unchained pseudo-element.
    pub pseudo_chain: &'a [PseudoElement],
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
            pseudo_chain: self.pseudo_chain,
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
            pseudo_chain: &[],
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
    // Selectors 4 §3.6.4: a selector matches a pseudo-element only when its
    // subject is that pseudo-element. Ancestor compounds stay ordinary element
    // tests, so `div span::first-line` still requires a `div` ancestor.
    if let Some(pseudo) = ctx.pseudo
        && !subject_selects_pseudo(selector, pseudo)
    {
        return false;
    }
    matches_at(selector, selector.compounds.len() - 1, element, ctx)
}

/// Spec: CSS Shadow 1 §3.2.4. The selector prefix targets the slot,
/// the argument targets a flattened assignment, and a trailing tree-abiding
/// pseudo-element targets that assignment's pseudo box.
pub(crate) fn matches_slotted<E: Element>(
    selector: &ComplexSelector,
    slot: &E,
    assigned: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    let Some(subject) = selector.subject() else {
        return false;
    };
    let simples = match (subject.simples.as_slice(), ctx.pseudo) {
        ([prefix @ .., SimpleSelector::PseudoElement(found)], Some(pseudo)) if found == pseudo => {
            prefix
        }
        (simples, None) => simples,
        _ => return false,
    };
    let [
        prefix @ ..,
        SimpleSelector::PseudoElement(PseudoElement::Slotted(argument)),
    ] = simples
    else {
        return false;
    };
    let slot_ctx = MatchingContext {
        pseudo: None,
        ..ctx.clone()
    };
    let light_ctx = MatchingContext {
        host: None,
        scope: None,
        ..slot_ctx.clone()
    };
    prefix
        .iter()
        .all(|simple| matches_simple(simple, slot, &slot_ctx))
        && matches_prefix(selector, selector.compounds.len() - 1, slot, &slot_ctx)
        && matches_compound(argument, assigned, &light_ctx)
}

/// Spec: CSS Shadow 1 §5.4. The selector prefix targets the originating
/// shadow host in the outer tree, the `::part()` argument names an exposed
/// element inside that host's shadow tree, and following pseudo-classes or a
/// tree-abiding pseudo-element apply to that exposed element.
pub(crate) fn matches_part<E: Element>(
    selector: &ComplexSelector,
    host: &E,
    part: &E,
    exposed_names: &[String],
    ctx: &MatchingContext<'_, E>,
) -> bool {
    let Some(subject) = selector.subject() else {
        return false;
    };
    let Some(part_index) = subject.simples.iter().position(|simple| {
        matches!(
            simple,
            SimpleSelector::PseudoElement(PseudoElement::Part(_))
        )
    }) else {
        return false;
    };
    let SimpleSelector::PseudoElement(PseudoElement::Part(wanted)) = &subject.simples[part_index]
    else {
        return false;
    };
    if !wanted
        .iter()
        .all(|name| exposed_names.iter().any(|exposed| exposed == name))
    {
        return false;
    }

    // The pseudo-element chain after `::part()` determines which box is being
    // resolved. A base `::part()` rule must not leak onto `::before`, and a
    // chained `::details-content::before` rule must not contribute to either the
    // originating element or its unchained `::before` box.
    let trailing = &subject.simples[part_index + 1..];
    let trailing_pseudos: Vec<&PseudoElement> = trailing
        .iter()
        .filter_map(|simple| match simple {
            SimpleSelector::PseudoElement(pseudo) => Some(pseudo),
            _ => None,
        })
        .collect();
    if ctx.pseudo_chain.is_empty() {
        match (ctx.pseudo, trailing_pseudos.as_slice()) {
            (None, []) => {}
            (Some(resolving), [selected]) if resolving == *selected => {}
            _ => return false,
        }
    } else {
        let expected: Vec<&PseudoElement> = ctx.pseudo_chain.iter().collect();
        if trailing_pseudos != expected {
            return false;
        }
    }

    // Simple selectors before `::part()` and every ancestor compound belong to
    // the host in the outer tree. The pseudo being resolved does not.
    let host_ctx = MatchingContext {
        pseudo: None,
        ..ctx.clone()
    };
    if !subject.simples[..part_index]
        .iter()
        .all(|simple| matches_simple(simple, host, &host_ctx))
        || !matches_prefix(selector, selector.compounds.len() - 1, host, &host_ctx)
    {
        return false;
    }

    // Selectors after `::part()` describe the exposed element itself. Structural
    // combinators cannot appear there by grammar; pseudo-classes and the one
    // permitted sub-pseudo-element evaluate in the part element's own tree state.
    trailing
        .iter()
        .all(|simple| matches_simple(simple, part, ctx))
}

/// Whether the subject compound contains `pseudo` itself, not inside a functional argument.
fn subject_selects_pseudo(selector: &ComplexSelector, pseudo: &PseudoElement) -> bool {
    selector.subject().is_some_and(|compound| {
        compound
            .simples
            .iter()
            .any(|simple| matches!(simple, SimpleSelector::PseudoElement(found) if found == pseudo))
    })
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
    matches_prefix(selector, idx, element, ctx)
}

fn matches_prefix<E: Element>(
    selector: &ComplexSelector,
    idx: usize,
    element: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    if idx == 0 {
        return true;
    }
    // CSS Scoping §3.1. The host is the root of the selector tree.
    if ctx.host == Some(element) {
        return false;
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
                && !element.in_quirks_mode()
                && idx >= 2
                && !bloom.may_contain_mask(compound_mask(&selector.compounds[idx - 1]))
            {
                return false;
            }
            let mut ancestor = element.parent_element();
            while let Some(current) = ancestor {
                if matches_at(selector, idx - 1, &current, ctx) {
                    return true;
                }
                if ctx.host == Some(&current) {
                    break;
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

/// Spec: Selectors 5 §2.1 and Quirks Mode §3. The class attribute
/// folds ASCII case in quirks mode. The prefix itself stays case sensitive.
fn matches_class_prefix<E: Element>(element: &E, prefix: &str) -> bool {
    let Some(mut attr) = element.class_attr() else {
        return false;
    };
    if element.in_quirks_mode() {
        attr.make_ascii_lowercase();
    }
    attr.split_ascii_whitespace().any(|token| {
        token
            .strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && !rest.starts_with('-'))
    })
}

/// Spec: Selectors 5 §8 and HTML §4.3.6. Only native HTML headings
/// have a level. Namespace prefixes and ARIA annotations do not change it.
fn heading_level<E: Element>(element: &E) -> Option<i64> {
    if !element.has_namespace(HTML_NAMESPACE) {
        return None;
    }
    match element.tag_name().as_bytes() {
        [b'h', level @ b'1'..=b'6'] => Some(i64::from(level - b'0')),
        _ => None,
    }
}

/// Ancestor-filter bits an element needs before it can match `compound`: those of
/// every id, class and type the compound names. A compound with none of them
/// requires nothing.
pub(crate) fn compound_mask(compound: &CompoundSelector) -> u128 {
    compound.simples.iter().fold(0, |mask, simple| {
        mask | match simple {
            SimpleSelector::Id(id) => StyleBloom::mask_with(Some(b'#'), id, false),
            SimpleSelector::Class(class) => StyleBloom::mask_with(Some(b'.'), class, false),
            // Type keys are ASCII-lowercased because HTML type matching is case-insensitive;
            // the element side of the filter is lowercase by construction.
            SimpleSelector::Type { name, .. } => StyleBloom::mask_with(None, name, true),
            _ => 0,
        }
    })
}

/// Bits the ancestor filter of any subject of `selector` must hold.
///
/// A compound left of a child or descendant combinator matches an ancestor of
/// the subject, because the elements a sibling combinator reaches share their
/// ancestors with it. A compound left of a sibling combinator does not.
///
/// Spec: Selectors 4 §14.
pub(crate) fn ancestor_mask(selector: &ComplexSelector) -> u128 {
    selector
        .compounds
        .iter()
        .zip(&selector.combinators)
        .filter(|(_, combinator)| matches!(combinator, Combinator::Child | Combinator::Descendant))
        .fold(0, |mask, (compound, _)| mask | compound_mask(compound))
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
            Some(default) => element.has_namespace(default),
            None => true,
        },
        Some(NamespaceConstraint::Any) => true,
        Some(NamespaceConstraint::None) => element.has_namespace(""),
        Some(NamespaceConstraint::Prefix(prefix)) => ctx
            .namespaces
            .get(prefix)
            .is_some_and(|url| element.has_namespace(url)),
    }
}

fn matches_compound<E: Element>(
    compound: &CompoundSelector,
    element: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    // Selectors 4 §3.2 and CSS Scoping §3.1. A host is featureless
    // inside its own shadow tree. Even a universal selector cannot match
    // it. Logical combinations test each branch in the same context.
    if ctx.host == Some(element) && !targets_featureless_host(compound) {
        return false;
    }
    compound
        .simples
        .iter()
        .all(|simple| matches_simple(simple, element, ctx))
}

fn targets_featureless_host(compound: &CompoundSelector) -> bool {
    let mut explicit = false;
    for simple in &compound.simples {
        match simple {
            SimpleSelector::PseudoClass(
                PseudoClass::Host | PseudoClass::HostSelector(_) | PseudoClass::HostContext(_),
            ) => explicit = true,
            SimpleSelector::PseudoClass(
                PseudoClass::Is(list) | PseudoClass::Where(list) | PseudoClass::Not(list),
            ) if list
                .selectors
                .iter()
                .any(|selector| selector.subject().is_some_and(targets_featureless_host)) =>
            {
                explicit = true;
            }
            SimpleSelector::PseudoClass(PseudoClass::Has(_)) | SimpleSelector::PseudoElement(_) => {
            }
            _ => return false,
        }
    }
    explicit
}

fn matches_simple<E: Element>(
    simple: &SimpleSelector,
    element: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    match simple {
        SimpleSelector::Universal(ns) => namespace_matches(ns.as_ref(), element, ctx),
        SimpleSelector::Type { namespace, name } => {
            element.has_type(name) && namespace_matches(namespace.as_ref(), element, ctx)
        }
        SimpleSelector::Class(class) if element.in_quirks_mode() => {
            element.class_attr().is_some_and(|attr| {
                attr.split_ascii_whitespace()
                    .any(|token| token.eq_ignore_ascii_case(class))
            })
        }
        SimpleSelector::Class(class) => element.has_class(class),
        SimpleSelector::ClassPrefix(prefix) => matches_class_prefix(element, prefix),
        // Spec: Selectors 4 §6.7. Quirks mode folds only ASCII letters.
        SimpleSelector::Id(id) => element.has_id(id, element.in_quirks_mode()),
        SimpleSelector::Attribute(attr) => matches_attribute(attr, element, ctx),
        SimpleSelector::PseudoClass(pseudo) => matches_pseudo_class(pseudo, element, ctx),
        SimpleSelector::PseudoElement(pe) => {
            // The final pseudo-element matches the pseudo being resolved. Earlier
            // tree-abiding pseudos in a valid chain are structural positions, not
            // additional element predicates (`::details-content::before`).
            ctx.pseudo == Some(pe)
                || ctx
                    .pseudo_chain
                    .split_last()
                    .is_some_and(|(_, prefix)| prefix.contains(pe))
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

/// Counts preceding (or following) sibling elements of `element` that match the `of S`
/// filter, counting the subject itself.
///
/// Spec: Selectors 4 §13.3.1 — `An+B` indexes the sibling list after `of S` filters it.
fn sibling_index<E: Element>(
    element: &E,
    forward_from_start: bool,
    of: Option<&SelectorList>,
    ctx: &MatchingContext<'_, E>,
) -> usize {
    let mut count = 0_usize;
    let mut sibling = if forward_from_start {
        element.prev_sibling_element()
    } else {
        element.next_sibling_element()
    };
    while let Some(current) = sibling {
        let counts = of.is_none_or(|list| matches_selector_list(list, &current, ctx));
        if counts {
            count += 1;
        }
        sibling = if forward_from_start {
            current.prev_sibling_element()
        } else {
            current.next_sibling_element()
        };
    }
    count + 1
}

/// Counts preceding and following siblings of the same type.
///
/// Spec: Selectors 4 §13.4 — a type is a namespace plus a local name, so an HTML `a` and an
/// SVG `a` are different types even though their local names match.
fn count_of_type_siblings<E: Element>(element: &E) -> (usize, usize) {
    let mut before = 0_usize;
    let mut after = 0_usize;
    let tag = element.tag_name();
    let namespace = element.namespace();
    let same_type =
        |candidate: &E| candidate.tag_name() == tag && candidate.namespace() == namespace;
    let mut sib = element.prev_sibling_element();
    while let Some(current) = sib {
        if same_type(&current) {
            before += 1;
        }
        sib = current.prev_sibling_element();
    }
    let mut sib = element.next_sibling_element();
    while let Some(current) = sib {
        if same_type(&current) {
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
    let index = sibling_index(element, !from_end, nth.of.as_ref(), ctx);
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
    // Only the arms that read a state pay for collecting it.
    let state = || element.state();
    match pseudo {
        PseudoClass::Root => element.is_root(),
        PseudoClass::Heading(levels) => heading_level(element)
            .is_some_and(|level| levels.as_ref().is_none_or(|levels| levels.contains(&level))),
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
        PseudoClass::Is(list) | PseudoClass::Where(list) => matches_selector_list(
            list,
            element,
            &MatchingContext {
                pseudo: None,
                ..ctx.clone()
            },
        ),
        PseudoClass::Not(list) => !matches_selector_list(
            list,
            element,
            &MatchingContext {
                pseudo: None,
                ..ctx.clone()
            },
        ),
        // Spec: CSS Shadow 1 §3.2.5 — `:has-slotted` matches a `slot` whose
        // flattened slottable list is non-empty; even a single whitespace text node
        // is enough, which is why `:has-slotted` is not `:has-slotted(*)`. The
        // functional form matches when a *slotted element* matches the argument, so
        // text slottables never satisfy it (same reason as `::slotted()`). The
        // slot's own fallback content is not an assignment. `:not()` around either
        // form is plain negation, so an empty slot satisfies `:not(:has-slotted(…))`
        // while a matching slotted element defeats it.
        //
        // The argument selects only elements, in their own tree: the slot's
        // ancestor bloom and scope do not apply.
        PseudoClass::HasSlotted(argument) => {
            if element.tag_name() != "slot" {
                return false;
            }
            let light = MatchingContext {
                pseudo: None,
                scope: None,
                bloom: None,
                host: None,
                ..ctx.clone()
            };
            element.any_flattened_assignment(|node| match argument {
                None => true,
                Some(list) => {
                    node.is_some_and(|assigned| matches_selector_list(list, &assigned, &light))
                }
            })
        }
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
        PseudoClass::AnyLink | PseudoClass::Link => state().link,
        PseudoClass::Visited => state().visited,
        // `:local-link` requires comparing the hyperlink target URL against the document
        // URL including fragment position; URL resolution belongs to the navigation/DOM
        // milestone, so matching nothing is the honest conservative behavior rather than
        // overstating every link as local.
        PseudoClass::LocalLink => false,
        PseudoClass::Target => state().target,
        PseudoClass::TargetWithin => {
            if state().target {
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
        PseudoClass::Hover => state().hover,
        PseudoClass::Active => state().active,
        PseudoClass::Focus => state().focus,
        PseudoClass::FocusVisible => state().focus_visible,
        PseudoClass::FocusWithin => {
            if state().focus || state().focus_within {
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
        PseudoClass::Playing => state().playing,
        PseudoClass::Paused => state().paused,
        PseudoClass::Seeking
        | PseudoClass::Buffering
        | PseudoClass::Stalled
        | PseudoClass::Muted
        | PseudoClass::VolumeLocked => false,
        // Selectors 4 §4.5/HTML §4.11: `:open` matches details/dialog/select elements (and
        // picker-popup inputs) that are actually open — never unopenable elements.
        PseudoClass::Open => state().open && element_can_open(element),
        // CSSWG resolved (2024-11, csswg-drafts#11039) to remove `:closed` from Selectors 4;
        // it remains parseable for input recovery but is an unsupported feature that matches
        // nothing, exactly like other unimplemented pseudo-classes.
        PseudoClass::Closed => false,
        PseudoClass::PopoverOpen => state().popover_open,
        PseudoClass::Modal => state().modal,
        PseudoClass::Fullscreen => state().fullscreen,
        PseudoClass::PictureInPicture
        | PseudoClass::ActiveViewTransition
        | PseudoClass::ActiveViewTransitionType(_)
        | PseudoClass::XrOverlay => false,
        PseudoClass::Enabled => state().enabled,
        PseudoClass::Disabled => state().disabled,
        PseudoClass::ReadOnly => state().read_only,
        PseudoClass::ReadWrite => state().read_write,
        PseudoClass::PlaceholderShown => state().placeholder_shown,
        PseudoClass::Autofill => state().autofill,
        PseudoClass::Default => state().default,
        PseudoClass::Checked => state().checked,
        PseudoClass::Unchecked => !state().checked && (state().enabled || state().disabled),
        PseudoClass::Indeterminate => state().indeterminate,
        PseudoClass::Valid => state().valid,
        PseudoClass::Invalid => state().invalid,
        PseudoClass::InRange => state().in_range,
        PseudoClass::OutOfRange => state().out_of_range,
        PseudoClass::Required => state().required,
        PseudoClass::Optional => state().optional,
        PseudoClass::UserValid => state().user_valid,
        PseudoClass::UserInvalid => state().user_invalid,
        PseudoClass::Blank => state().blank,
        PseudoClass::Current | PseudoClass::Past | PseudoClass::Future => false,
        PseudoClass::Host => {
            ctx.host.is_some_and(|host| *host == *element) || element.is_shadow_host()
        }
        PseudoClass::HostSelector(list) | PseudoClass::HostContext(list) => {
            // CSS Scoping §3.2–3.3. Evaluate the compound against the
            // ordinary host in its own tree, with all its features visible.
            if ctx.host != Some(element) && !element.is_shadow_host() {
                return false;
            }
            let outer = MatchingContext {
                host: None,
                pseudo: None,
                bloom: None,
                ..ctx.clone()
            };
            let mut candidate = Some(element.clone());
            while let Some(current) = candidate {
                if matches_selector_list(list, &current, &outer) {
                    return true;
                }
                if matches!(pseudo, PseudoClass::HostSelector(_)) {
                    break;
                }
                candidate = current.parent_element();
            }
            false
        }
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

/// Evaluates one `:has()` relative selector against the anchor element.
///
/// Spec: W3C Selectors Level 4 §4.5 — a relative selector is *absolutized* by prepending
/// the anchor element with the leading combinator (implicitly descendant), then evaluated
/// against the anchor's subtree (or its following siblings' subtrees). The anchor is a
/// matching parameter, not `:scope`: `:scope` inside a `:has()` argument still denotes the
/// query's scoping root, which is what makes `div:has(:scope)` false for a descendant
/// query and `:scope .c:has(.d)` agree with `.c:has(.d)` in the same scope.
fn matches_relative<E: Element>(
    relative: &RelativeSelector,
    anchor: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    // The `:has()` subtree never contains the anchor's ancestors, so the caller's bloom
    // filter cannot prune here.
    let scoped_ctx = MatchingContext {
        scope: ctx.scope,
        pseudo: None,
        pseudo_chain: &[],
        namespaces: ctx.namespaces,
        bloom: None,
        host: ctx.host,
        default_namespace: ctx.default_namespace,
    };
    match relative.combinator {
        // `:scope <desc> …` and `:scope > …` accept any subject below the anchor.
        Combinator::Descendant | Combinator::Child => {
            matches_relative_subtree(relative, anchor, anchor, &scoped_ctx)
        }
        // `:has(+ .a …)` and `:has(~ .a …)`: the subject is the leading sibling or anything
        // after it, including later siblings reached through inner sibling combinators.
        // `leading_combinator_matches` narrows the first compound to the exact relationship.
        Combinator::NextSibling | Combinator::SubsequentSibling => {
            if ctx.host == Some(anchor) {
                return false;
            }
            let mut sibling = anchor.next_sibling_element();
            while let Some(current) = sibling {
                if matches_relative_at(
                    relative,
                    relative.selector.compounds.len() - 1,
                    &current,
                    anchor,
                    &scoped_ctx,
                ) || matches_relative_subtree(relative, &current, anchor, &scoped_ctx)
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

/// Depth-first search of `root`'s subtree for a subject matching the relative selector.
fn matches_relative_subtree<E: Element>(
    relative: &RelativeSelector,
    root: &E,
    anchor: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    // CSS Scoping §3.1: :host:has(...) starts inside the shadow tree.
    // In :host(:has(...)) the argument instead sees the ordinary light tree.
    let mut child = if ctx.host == Some(root) {
        root.first_shadow_child_element()
    } else {
        root.first_child_element()
    };
    while let Some(current) = child {
        if matches_relative_at(
            relative,
            relative.selector.compounds.len() - 1,
            &current,
            anchor,
            ctx,
        ) || matches_relative_subtree(relative, &current, anchor, ctx)
        {
            return true;
        }
        child = current.next_sibling_element();
    }
    false
}

/// Right-to-left evaluation of a relative selector; `idx == 0` is the compound connected
/// to the anchor by the leading combinator.
fn matches_relative_at<E: Element>(
    relative: &RelativeSelector,
    idx: usize,
    element: &E,
    anchor: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    if !matches_compound(&relative.selector.compounds[idx], element, ctx) {
        return false;
    }
    if idx == 0 {
        return leading_combinator_matches(relative.combinator, anchor, element);
    }
    match relative.selector.combinators[idx - 1] {
        Combinator::Child => element
            .parent_element()
            .is_some_and(|parent| matches_relative_at(relative, idx - 1, &parent, anchor, ctx)),
        Combinator::Descendant => {
            let mut ancestor = element.parent_element();
            while let Some(current) = ancestor {
                if matches_relative_at(relative, idx - 1, &current, anchor, ctx) {
                    return true;
                }
                ancestor = current.parent_element();
            }
            false
        }
        Combinator::NextSibling => element
            .prev_sibling_element()
            .is_some_and(|sibling| matches_relative_at(relative, idx - 1, &sibling, anchor, ctx)),
        Combinator::SubsequentSibling => {
            let mut sibling = element.prev_sibling_element();
            while let Some(current) = sibling {
                if matches_relative_at(relative, idx - 1, &current, anchor, ctx) {
                    return true;
                }
                sibling = current.prev_sibling_element();
            }
            false
        }
        Combinator::Column => false,
    }
}

/// Whether `anchor` stands in the leading relative-selector relationship to `element`.
fn leading_combinator_matches<E: Element>(combinator: Combinator, anchor: &E, element: &E) -> bool {
    match combinator {
        Combinator::Descendant => {
            let mut ancestor = element.parent_element();
            while let Some(current) = ancestor {
                if *anchor == current {
                    return true;
                }
                ancestor = current.parent_element();
            }
            false
        }
        Combinator::Child => element
            .parent_element()
            .is_some_and(|parent| *anchor == parent),
        Combinator::NextSibling => element
            .prev_sibling_element()
            .is_some_and(|sibling| *anchor == sibling),
        Combinator::SubsequentSibling => {
            let mut sibling = element.prev_sibling_element();
            while let Some(current) = sibling {
                if *anchor == current {
                    return true;
                }
                sibling = current.prev_sibling_element();
            }
            false
        }
        Combinator::Column => false,
    }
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
            SimpleSelector::PseudoElement(PseudoElement::Slotted(argument)) => {
                argument.simples.iter().all(|part| match part {
                    SimpleSelector::PseudoClass(class) => pseudo_class_is_supported(class),
                    _ => true,
                })
            }
            SimpleSelector::PseudoElement(pe) => matches!(
                pe,
                PseudoElement::Before
                    | PseudoElement::After
                    | PseudoElement::Part(_)
                    | PseudoElement::FirstLine
                    | PseudoElement::FirstLetter
                    | PseudoElement::Selection
                    | PseudoElement::Marker
                    | PseudoElement::Placeholder
                    | PseudoElement::DetailsContent
                    | PseudoElement::FileSelectorButton
                    | PseudoElement::Backdrop
                    | PseudoElement::Cue
                    | PseudoElement::CueRegion
                    | PseudoElement::TargetText
                    | PseudoElement::SearchText
                    | PseudoElement::SpellingError
                    | PseudoElement::GrammarError
                    | PseudoElement::Highlight(_)
                    | PseudoElement::ViewTransition
                    | PseudoElement::ViewTransitionGroup(_)
                    | PseudoElement::ViewTransitionImagePair(_)
                    | PseudoElement::ViewTransitionOld(_)
                    | PseudoElement::ViewTransitionNew(_)
                    | PseudoElement::Picker(_)
                    | PseudoElement::PickerIcon
                    | PseudoElement::ScrollMarkerGroup
                    | PseudoElement::ScrollMarker
                    | PseudoElement::ScrollButton(_)
            ),
            _ => true,
        })
    })
}

fn pseudo_class_is_supported(pseudo: &PseudoClass) -> bool {
    match pseudo {
        PseudoClass::Is(list)
        | PseudoClass::Where(list)
        | PseudoClass::Not(list)
        | PseudoClass::HostContext(list)
        | PseudoClass::HasSlotted(Some(list))
        | PseudoClass::HostSelector(list) => selector_list_is_supported(list),
        PseudoClass::Has(relatives) => relatives
            .iter()
            .all(|relative| complex_is_supported(&relative.selector)),
        PseudoClass::NthChild(nth) | PseudoClass::NthLastChild(nth) => {
            nth.of.as_ref().is_none_or(selector_list_is_supported)
        }
        // Unimplemented selector mechanics honestly report unsupported. State-dependent
        // pseudo-classes are still supported selector syntax: their states may simply never
        // become true in a document that lacks the corresponding subsystem.
        PseudoClass::Closed
        | PseudoClass::Seeking
        | PseudoClass::Buffering
        | PseudoClass::Stalled
        | PseudoClass::Muted
        | PseudoClass::VolumeLocked
        | PseudoClass::NthCol(_)
        | PseudoClass::NthLastCol(_)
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
                SelectorKey::Id(v) => self
                    .by_id
                    .entry(v.to_ascii_lowercase())
                    .or_default()
                    .push(index),
                // Fold candidate keys only. The matcher still compares
                // exact class tokens outside quirks mode.
                SelectorKey::Class(v) => self
                    .by_class
                    .entry(v.to_ascii_lowercase())
                    .or_default()
                    .push(index),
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

    /// Collects candidate rule indices for `element` (deduplicated, sorted).
    ///
    /// Every bucket the element could possibly match is queried; missing entries in selective
    /// buckets imply non-candidates are skipped. Universal rules are always candidates.
    #[must_use]
    pub fn candidates<E: Element>(&self, element: &E) -> Vec<usize> {
        let mut out = Vec::new();
        self.candidates_into(element, &mut out);
        out
    }

    /// Reuses `out` to collect deduplicated, sorted candidate rule indices for `element`.
    pub fn candidates_into<E: Element>(&self, element: &E, out: &mut Vec<usize>) {
        out.clear();
        if self.len == 0 {
            return;
        }
        out.extend_from_slice(&self.universal);
        if !self.by_id.is_empty()
            && let Some(id) = element.id()
            && let Some(indices) = get_ascii_lowercase(&self.by_id, &id)
        {
            out.extend_from_slice(indices);
        }
        if !self.by_class.is_empty()
            && let Some(classes) = element.class_attr()
        {
            for class in classes.split_ascii_whitespace() {
                if let Some(indices) = get_ascii_lowercase(&self.by_class, class) {
                    out.extend_from_slice(indices);
                }
            }
        }
        if !self.by_type.is_empty()
            && let Some(indices) = get_ascii_lowercase(&self.by_type, &element.tag_name())
        {
            out.extend_from_slice(indices);
        }
        if !self.by_attribute.is_empty() {
            let is_html = element.has_namespace(HTML_NAMESPACE);
            for (attr_name, indices) in &self.by_attribute {
                let present = element.attribute(attr_name).is_some()
                    || (is_html
                        && attr_name.bytes().any(|b| b.is_ascii_uppercase())
                        && element.attribute(&attr_name.to_ascii_lowercase()).is_some());
                if present {
                    out.extend_from_slice(indices);
                }
            }
        }
        for indices in self.by_pseudo.values() {
            out.extend_from_slice(indices);
        }
        if out.len() > 1 {
            out.sort_unstable();
            out.dedup();
        }
    }
}

fn get_ascii_lowercase<'a, V>(map: &'a HashMap<String, V>, key: &str) -> Option<&'a V> {
    if key.bytes().any(|b| b.is_ascii_uppercase()) {
        map.get(&key.to_ascii_lowercase())
    } else {
        map.get(key)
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
    fn has_slotted_matches_only_slots_with_flattened_slottables() {
        // Spec: CSS Shadow 1 §3.2.5 — the bare form matches any non-empty
        // flattened slottable list, including a whitespace-only text node, and it
        // matches nothing on a non-slot element or on fallback-only content.
        let (tree, ns) = setup();
        let host = tree.add("div", None);
        let slot = tree.add("slot", Some(host));
        let filled = tree.add("slot", Some(host));
        let empty_text = tree.add("slot", Some(host));
        let item = tree.add("span", Some(host));
        tree.assign(slot, &[None]);
        tree.assign(filled, &[Some(item)]);
        tree.assign(empty_text, &[]);
        assert!(matches(":has-slotted", &tree.element(slot), &ns));
        assert!(matches(":has-slotted", &tree.element(filled), &ns));
        assert!(!matches(":has-slotted", &tree.element(empty_text), &ns));
        assert!(!matches(
            "slot:not(:has-slotted)",
            &tree.element(filled),
            &ns
        ));
        assert!(matches(
            "slot:not(:has-slotted)",
            &tree.element(empty_text),
            &ns
        ));
        // A non-slot element never matches, even with an assignment list.
        tree.assign(host, &[Some(item)]);
        assert!(!matches(":has-slotted", &tree.element(host), &ns));
    }

    #[test]
    fn has_slotted_argument_selects_elements_never_text() {
        // Spec: CSS Shadow 1 §3.2.5 — the functional form needs a slotted *element*
        // that matches the argument. A text slottable cannot satisfy it, so an
        // element-only slot defeats `:not(:has-slotted(div))` while a text-only slot
        // satisfies it.
        let (tree, ns) = setup();
        let host = tree.add("div", None);
        let with_div = tree.add("slot", Some(host));
        let with_text = tree.add("slot", Some(host));
        let div = tree.add("div", Some(host));
        tree.assign(with_div, &[Some(div)]);
        tree.assign(with_text, &[None]);
        assert!(matches(":has-slotted(div)", &tree.element(with_div), &ns));
        assert!(matches(
            "slot:not(:has-slotted(div))",
            &tree.element(with_text),
            &ns
        ));
        assert!(!matches(":has-slotted(div)", &tree.element(with_text), &ns));
        tree.element(div).add_class("slotted");
        assert!(matches(
            ":has-slotted(.slotted)",
            &tree.element(with_div),
            &ns
        ));
        assert!(!matches(
            ":has-slotted(.other)",
            &tree.element(with_div),
            &ns
        ));
    }

    #[test]
    fn has_slotted_argument_matches_siblings_in_the_assigned_elements_tree() {
        // Spec: CSS Shadow 1 §3.2.5 — a complex argument is matched with the slotted
        // element as subject, so two consecutive slotted elements satisfy `div + div`
        // for the slot holding the first one.
        let (tree, ns) = setup();
        let host = tree.add("div", None);
        let first = tree.add("slot", Some(host));
        let second = tree.add("slot", Some(host));
        let a = tree.add("div", Some(host));
        let b = tree.add("div", Some(host));
        tree.assign(first, &[Some(a)]);
        tree.assign(second, &[Some(b)]);
        assert!(matches(
            ":has-slotted(div + div)",
            &tree.element(second),
            &ns
        ));
        assert!(!matches(
            ":has-slotted(div + div)",
            &tree.element(first),
            &ns
        ));
        assert!(matches(
            ":has-slotted(*) + :has-slotted(*)",
            &tree.element(second),
            &ns
        ));
        assert!(!matches(
            ":has-slotted(*) + :has-slotted(*)",
            &tree.element(first),
            &ns
        ));
    }

    #[test]
    fn has_slotted_flattens_nested_slots_and_ignores_fallback() {
        // Spec: CSS Shadow 1 §3.2.5 with WHATWG DOM §4.2.2.3 — a slottable that is
        // itself a slot is replaced by its flattened contents, and an empty nested
        // slot contributes nothing. The queried slot's own fallback is not an
        // assignment.
        let (tree, ns) = setup();
        let outer_host = tree.add("div", None);
        let inner_host = tree.add("div", Some(outer_host));
        let projection = tree.add("slot", Some(inner_host));
        let inner = tree.add("slot", Some(inner_host));
        let fallback_only = tree.add("slot", Some(outer_host));
        let nested_item = tree.add("em", Some(outer_host));
        let fallback_child = tree.add("i", Some(fallback_only));
        tree.assign(projection, &[Some(inner)]);
        tree.assign(inner, &[Some(nested_item)]);
        tree.assign(fallback_only, &[]);
        let _ = fallback_child;
        assert!(matches(":has-slotted", &tree.element(inner), &ns));
        assert!(matches(":has-slotted(em)", &tree.element(inner), &ns));
        assert!(!matches(":has-slotted", &tree.element(fallback_only), &ns));
        // An assigned slot with no flattened content is not itself a slottable.
        let empty_inner = tree.add("slot", Some(outer_host));
        let wrapper = tree.add("slot", Some(outer_host));
        tree.assign(wrapper, &[Some(empty_inner)]);
        tree.assign(empty_inner, &[]);
        assert!(!matches(":has-slotted", &tree.element(wrapper), &ns));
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
            pseudo_chain: &[],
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
            pseudo_chain: &[],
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
            pseudo_chain: &[],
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
            pseudo_chain: &[],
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
    fn nth_child_of_selector_counts_only_matching_siblings() {
        // Spec: Selectors 4 §13.3.1 — `An+B` indexes the sibling list after the `of S`
        // selector list filters it, and the subject must match `S` itself.
        let (tree, ns) = setup();
        let parent = tree.add("main", None);
        let s1 = tree.add("div", Some(parent));
        let m1 = tree.add("em", Some(parent));
        let s2 = tree.add("div", Some(parent));
        let m2 = tree.add("em", Some(parent));
        tree.element(s1).add_class("x");
        tree.element(s2).add_class("x");
        let e1 = tree.element(s1);
        let e2 = tree.element(s2);
        let n1 = tree.element(m1);
        let n2 = tree.element(m2);

        assert!(matches("div:nth-child(1 of .x)", &e1, &ns));
        assert!(!matches("div:nth-child(1 of .x)", &e2, &ns));
        assert!(matches("div:nth-child(2 of .x)", &e2, &ns));
        assert!(!matches("div:nth-child(3 of .x)", &e2, &ns));
        // Unfiltered indices still see every sibling.
        assert!(matches("div:nth-child(3)", &e2, &ns));
        assert!(matches("div:nth-last-child(1 of .x)", &e2, &ns));
        assert!(!matches("div:nth-last-child(1 of .x)", &e1, &ns));
        assert!(matches("div:nth-child(-n+2 of .x)", &e1, &ns));
        assert!(matches("div:nth-child(-n+2 of .x)", &e2, &ns));
        assert!(matches("div:nth-child(odd of .x)", &e1, &ns));
        assert!(matches("div:nth-child(even of .x)", &e2, &ns));
        // The subject itself must match the filter.
        assert!(!matches("em:nth-child(1 of .x)", &n1, &ns));
        assert!(!matches("em:nth-last-child(1 of .x)", &n2, &ns));
        // A selector list argument accepts several filters.
        assert!(matches("div:nth-child(2 of .x, .y)", &e2, &ns));
        // Out-of-range and zero steps never match.
        assert!(!matches("div:nth-child(0 of .x)", &e1, &ns));
        assert!(!matches("div:nth-child(0n+0 of .x)", &e1, &ns));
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

    #[test]
    fn has_argument_scope_is_the_query_root_not_the_anchor() {
        // Spec: Selectors 4 §4.5 and §8.4 — `:scope` inside a `:has()` argument still means
        // the scoping root of the query, not the element being matched. WPT
        // `has-argument-with-explicit-scope.html` measures exactly this.
        let (tree, ns) = setup();
        let main = tree.add("main", None);
        let outer = tree.add("div", Some(main));
        tree.element(outer).add_class("a");
        let root = tree.add("div", Some(outer));
        tree.element(root).add_class("b");
        let c1 = tree.add("div", Some(root));
        let c2 = tree.add("div", Some(root));
        for idx in [c1, c2] {
            tree.element(idx).add_class("c");
        }
        let root_el = tree.element(root);
        let Ok(list) = parse_selector_list_str(".a:has(:scope) .c") else {
            return;
        };
        let context = MatchingContext {
            scope: Some(&root_el),
            pseudo: None,
            pseudo_chain: &[],
            namespaces: &ns,
            bloom: None,
            host: None,
            default_namespace: None,
        };
        assert!(matches_selector_list(&list, &tree.element(c1), &context));
        assert!(matches_selector_list(&list, &tree.element(c2), &context));

        // `:has(:scope)` can never match a descendant candidate: the scoping root is not
        // below itself.
        let direct = parse_selector_list_str(":has(:scope)");
        if let Ok(direct) = direct {
            assert!(!matches_selector_list(&direct, &tree.element(c1), &context));
        }

        // Without a scoping root, `:scope` is the document element, which is an ancestor of
        // every other element, so no element can have it as a descendant.
        let unscoped = MatchingContext::unscoped(&ns);
        if let Ok(direct) = parse_selector_list_str(":has(:scope)") {
            assert!(!matches_selector_list(
                &direct,
                &tree.element(outer),
                &unscoped
            ));
        }
    }

    #[test]
    fn has_sibling_chain_reaches_later_siblings() {
        // Spec: Selectors 4 §4.5 — `:has(+ .a + .b)` and `:has(~ .a + .b > .c)` reach past
        // the adjacent sibling, so candidate enumeration cannot stop at the first sibling.
        let (tree, ns) = setup();
        let root = tree.add("main", None);
        let anchor = tree.add("div", Some(root));
        let a = tree.add("section", Some(root));
        let b = tree.add("span", Some(root));
        let c = tree.add("em", Some(b));
        tree.element(a).add_class("a");
        tree.element(b).add_class("b");
        tree.element(c).add_class("c");
        let el = tree.element(anchor);
        assert!(matches("div:has(+ .a + .b)", &el, &ns));
        assert!(matches("div:has(~ .a + .b)", &el, &ns));
        assert!(matches("div:has(~ .a + .b > .c)", &el, &ns));
        assert!(matches("div:has(~ .a + .b .c)", &el, &ns));
        assert!(!matches("div:has(~ .a .c)", &el, &ns));
        assert!(!matches("div:has(+ .a + .missing)", &el, &ns));
        // The leading combinator still requires the immediate sibling.
        assert!(!matches("div:has(+ .b)", &el, &ns));
    }

    #[test]
    fn pseudo_element_context_matches_only_the_subject_pseudo() {
        let (tree, ns) = setup();
        let div_idx = tree.add("div", None);
        let span_idx = tree.add("span", Some(div_idx));
        let div = tree.element(div_idx);
        let span = tree.element(span_idx);
        let first_line = PseudoElement::FirstLine;
        let before = PseudoElement::Before;

        let matches_as = |sel: &str, el: &TestElement, pseudo: &PseudoElement| {
            let Ok(list) = parse_selector_list_str(sel) else {
                return false;
            };
            let context = MatchingContext {
                pseudo: Some(pseudo),
                ..MatchingContext::unscoped(&ns)
            };
            matches_selector_list(&list, el, &context)
        };

        assert!(!matches_as("div", &div, &first_line));
        assert!(matches_as("div::first-line", &div, &first_line));
        assert!(!matches_as("div::before", &div, &first_line));
        assert!(matches_as("div::before", &div, &before));
        assert!(matches_as("div span::first-line", &span, &first_line));
        assert!(!matches_as("div span::first-line", &div, &first_line));
        assert!(!matches("div::first-line", &div, &ns));
    }
}
