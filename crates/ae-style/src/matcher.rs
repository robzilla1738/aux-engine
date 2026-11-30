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
            SimpleSelector::Type { name, .. } => type_key = Some(name.clone()),
            _ => {}
        }
    }
    class_key.or(type_key)
}

fn namespace_matches<E: Element>(
    constraint: Option<&NamespaceConstraint>,
    element: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    match constraint {
        None | Some(NamespaceConstraint::Any) => true,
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
            namespace_matches(namespace.as_ref(), element, ctx) && element.tag_name() == *name
        }
        SimpleSelector::Class(class) => element.has_class(class),
        SimpleSelector::Id(id) => element.id().is_some_and(|el_id| el_id == *id),
        SimpleSelector::Attribute(attr) => matches_attribute(attr, element),
        SimpleSelector::PseudoClass(pseudo) => matches_pseudo_class(pseudo, element, ctx),
        SimpleSelector::PseudoElement(pe) => {
            // A pseudo-element selector only "matches" when we are computing style for that
            // exact pseudo-element. Legacy single-colon parsing already normalized into
            // PseudoElement variants in the parser.
            ctx.pseudo == Some(pe)
        }
        // `&` is substituted away at parse/flattening time. If one survives here it denotes
        // the scope element itself (nested top-level behavior), so match against `:scope`.
        SimpleSelector::Nesting => ctx.scope.is_some_and(|scope| *scope == *element),
    }
}

fn matches_attribute<E: Element>(attr: &AttributeSelector, element: &E) -> bool {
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
    // `of S` first filters the sibling list; An+B indexing applies within that filtered list.
    let index = sibling_index(element, !from_end, false, nth.of.as_ref(), ctx);
    nth.an_plus_b.matches(index)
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
        PseudoClass::Defined => true,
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
        PseudoClass::LocalLink => state.link,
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
        PseudoClass::Open | PseudoClass::Closed => state.open,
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
/// Spec: W3C Selectors Level 4 §4.5.
fn matches_relative<E: Element>(
    relative: &RelativeSelector,
    anchor: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    match relative.combinator {
        Combinator::Descendant => {
            let mut child = anchor.first_child_element();
            while let Some(current) = child {
                if matches_complex(&relative.selector, &current, ctx)
                    || matches_relative_subtree(relative, &current, ctx)
                {
                    return true;
                }
                child = current.next_sibling_element();
            }
            false
        }
        Combinator::Child => {
            let mut child = anchor.first_child_element();
            while let Some(current) = child {
                if matches_complex(&relative.selector, &current, ctx) {
                    return true;
                }
                child = current.next_sibling_element();
            }
            false
        }
        Combinator::NextSibling => anchor
            .next_sibling_element()
            .is_some_and(|next| matches_complex(&relative.selector, &next, ctx)),
        Combinator::SubsequentSibling => {
            let mut sibling = anchor.next_sibling_element();
            while let Some(current) = sibling {
                if matches_complex(&relative.selector, &current, ctx) {
                    return true;
                }
                sibling = current.next_sibling_element();
            }
            false
        }
        Combinator::Column => false,
    }
}

fn matches_relative_subtree<E: Element>(
    relative: &RelativeSelector,
    element: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    let mut child = element.first_child_element();
    while let Some(current) = child {
        if matches_complex(&relative.selector, &current, ctx)
            || matches_relative_subtree(relative, &current, ctx)
        {
            return true;
        }
        child = current.next_sibling_element();
    }
    false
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
                SelectorKey::Type(v) => self.by_type.entry(v).or_default().push(index),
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
        if let Some(indices) = self.by_type.get(element.tag_name().as_str()) {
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
