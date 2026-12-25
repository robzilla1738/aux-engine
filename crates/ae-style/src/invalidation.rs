//! Dependency analysis for precise style invalidation on DOM mutation.
//!
//! Spec: W3C Selectors Level 4 §4.5 (`:has` upward invalidation), §14 (sibling combinators),
//! §13 (tree-structural pseudo-classes). The analysis is exact about *direction*: a change
//! can only affect elements related to the mutated element through combinators/pseudo-classes
//! present in some rule. It is conservative about *attributes*: any class/attr/state mutation
//! invalidates along the directions present, since per-attribute exactness is a performance
//! refinement, not a correctness input.
//!
//! ## `:has()` invalidation edges
//!
//! Reverse sibling invalidation (`:has(+ …)` / `:has(~ …)`) anchors *before* the mutated
//! sibling, which is why the leading sibling combinator sets
//! [`InvalidationKind::preceding_siblings`]. The direction is not always one sibling hop away:
//! when the relative selector's subject can sit below the sibling root (`:has(+ .x .y)`), the
//! anchor is a preceding sibling of an *ancestor* of the mutated element. That composition is
//! recorded in [`InvalidationAnalysis::sibling_relative_descends`] and applied by
//! [`InvalidationAnalysis::attribute_targets`] / [`InvalidationAnalysis::structural_targets`],
//! so a deep mutation still reaches the anchor while a single-compound `:has(+ .x)` never
//! climbs (Selectors 4 §4.5, SPEC §10 "exact sibling and upward `:has()` invalidation").
//!
//! True nested `:has()` is invalid authored syntax (Selectors 4 §4.5) and the `ae-css` parser
//! rejects it, including through `:is()`/`:not()`/`:where()` arguments. Analysis still recurses
//! into relative selectors as defense in depth for programmatically constructed selector trees:
//! a descendant-leading outer `:has()` has the enclosing anchor on the mutation's ancestor chain
//! ([`InvalidationKind::ancestors`]), while a sibling-leading outer `:has()` whose subject
//! contains the nested `:has()` already records [`InvalidationAnalysis::sibling_relative_descends`]
//! because the subject compound depends on its own subtree.

// The direction set is a small bitfield-like record; independent named bools document
// Selectors 4 invalidation directions better than packed bits.
#![allow(clippy::struct_excessive_bools)]

use std::collections::HashMap;

use ae_css::selector::{
    Combinator, ComplexSelector, CompoundSelector, PseudoClass, PseudoElement, RelativeSelector,
    SelectorList, SimpleSelector,
};
use ae_css::stylesheet::Stylesheet;

use crate::element::Element;

/// Direction set describing which elements may need restyling when one element mutates.
///
/// Each flag names a *separate* direction from the mutated element; the directions are applied
/// independently and unioned, which keeps the record small. Targets collected from ancestors
/// and siblings are *own-match candidates*: their own matched declarations may change. What
/// happens below such a candidate is subject tracking — when its match changes, the restyle
/// driver cascades its subtree according to the matched rule's compounds to the right (SPEC §10
/// "subject tracking"), instead of this analysis enumerating every ancestor subtree, which
/// would degenerate into a document-wide restyle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct InvalidationKind {
    /// The element itself and its descendants (always true for correctness; tracked for clarity).
    pub self_and_descendants: bool,
    /// Following siblings (`~` / `+` combinators, structural pseudo-classes).
    pub following_siblings: bool,
    /// Ancestors (`:has()` upward evaluation, `:empty` and `*-within` pseudo-classes).
    pub ancestors: bool,
    /// Preceding siblings (reverse selectors via `:has(~ …)` / `:has(+ …)`, end-relative
    /// structural pseudo-classes).
    pub preceding_siblings: bool,
}

impl InvalidationKind {
    /// Everything: used when analysis cannot prove narrowness.
    pub const EVERYTHING: Self = Self {
        self_and_descendants: true,
        following_siblings: true,
        ancestors: true,
        preceding_siblings: true,
    };

    /// Narrow self-only invalidation.
    pub const SELF: Self = Self {
        self_and_descendants: true,
        following_siblings: false,
        ancestors: false,
        preceding_siblings: false,
    };

    /// Union of two direction sets.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self {
            self_and_descendants: self.self_and_descendants || other.self_and_descendants,
            following_siblings: self.following_siblings || other.following_siblings,
            ancestors: self.ancestors || other.ancestors,
            preceding_siblings: self.preceding_siblings || other.preceding_siblings,
        }
    }
}

/// Stylesheet-wide invalidation analysis result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidationAnalysis {
    /// Union of invalidation directions needed when any element's classes/attributes/state change.
    pub attribute_change: InvalidationKind,
    /// Directions needed when children are inserted/removed (structural mutations).
    pub structural_change: InvalidationKind,
    /// Whether any rule uses `:has()` anywhere.
    pub uses_has: bool,
    /// Whether any rule uses sibling combinators.
    pub uses_sibling_combinators: bool,
    /// Whether any rule uses tree-structural pseudo-classes.
    pub uses_structural_pseudos: bool,
    /// Whether a sibling-relative `:has()` can match a subject below its sibling root
    /// (`:has(+ .x .y)`, `:has(~ .x:empty)`, or nested `:has()`), which requires
    /// preceding-sibling invalidation to climb the mutated element's ancestor chain.
    pub sibling_relative_descends: bool,
}

impl InvalidationAnalysis {
    /// Union of two analyses across sheets: any direction required by either sheet.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self {
            attribute_change: self.attribute_change.union(other.attribute_change),
            structural_change: self.structural_change.union(other.structural_change),
            uses_has: self.uses_has || other.uses_has,
            uses_sibling_combinators: self.uses_sibling_combinators
                || other.uses_sibling_combinators,
            uses_structural_pseudos: self.uses_structural_pseudos || other.uses_structural_pseudos,
            sibling_relative_descends: self.sibling_relative_descends
                || other.sibling_relative_descends,
        }
    }

    /// Elements whose own matched declarations can change after an attribute/state mutation of
    /// `mutated`.
    ///
    /// The result is the own-match candidate set: the mutated element's subtree (structural
    /// index shifts and inherited changes), its ancestors, and its preceding and following
    /// siblings. Descendants of an ancestor or sibling candidate are deliberately not
    /// enumerated — enumerating every ancestor subtree would degenerate into a document-wide
    /// restyle (SPEC §10). Subject tracking closes that gap in the restyle driver: when a
    /// candidate's matched declarations change, the rule's compounds to the right of the
    /// candidate decide how far its subtree is recascaded.
    ///
    /// Spec: W3C Selectors Level 4 §4.5 (`:has()`), §13 (structural pseudo-classes), §14
    /// (combinators). The result is deduplicated in a deterministic walk order.
    #[must_use]
    pub fn attribute_targets<E: Element>(&self, mutated: &E) -> Vec<E> {
        self.targets_for(self.attribute_change, mutated)
    }

    /// Elements whose own matched declarations can change after a structural mutation (a child
    /// list change). Callers pass the element whose child list changed as `mutated`.
    ///
    /// Structural mutations shift the mutated element's children's sibling indices, so its
    /// subtree is included exactly; ancestors and siblings follow the same candidate rules as
    /// [`Self::attribute_targets`].
    ///
    /// Spec: W3C Selectors Level 4 §4.5 and §13.
    #[must_use]
    pub fn structural_targets<E: Element>(&self, mutated: &E) -> Vec<E> {
        self.targets_for(self.structural_change, mutated)
    }

    fn targets_for<E: Element>(&self, kind: InvalidationKind, mutated: &E) -> Vec<E> {
        let mut targets = Vec::new();
        // The mutated element's subtree is always a target: its own match can change, and for
        // structural mutations every descendant's sibling indices can shift (Selectors 4 §13).
        if kind.self_and_descendants {
            push_subtree(&mut targets, mutated);
        }
        let mut node = Some(mutated.clone());
        let mut on_mutated = true;
        while let Some(current) = node {
            if !on_mutated && kind.ancestors {
                push_unique(&mut targets, &current);
            }
            // A `:has(+ …)` / `:has(~ …)` anchor is a preceding sibling of the subject's
            // sibling root. The root is the mutated element itself, or — when the relative
            // subject can descend below it — any ancestor of the mutated element.
            if (on_mutated || self.sibling_relative_descends) && kind.preceding_siblings {
                let mut sibling = current.prev_sibling_element();
                while let Some(previous) = sibling {
                    push_unique(&mut targets, &previous);
                    sibling = previous.prev_sibling_element();
                }
            }
            // Forward sibling directions are only reachable from the mutated element: a
            // mutation cannot change a rule's match for a following sibling of an ancestor.
            if on_mutated && kind.following_siblings {
                let mut sibling = current.next_sibling_element();
                while let Some(next) = sibling {
                    push_unique(&mut targets, &next);
                    sibling = next.next_sibling_element();
                }
            }
            on_mutated = false;
            node = current.parent_element();
        }
        targets
    }
}

fn push_unique<E: Element>(targets: &mut Vec<E>, element: &E) {
    if !targets.contains(element) {
        targets.push(element.clone());
    }
}

fn push_subtree<E: Element>(targets: &mut Vec<E>, root: &E) {
    push_unique(targets, root);
    let mut child = root.first_child_element();
    while let Some(current) = child {
        push_subtree(targets, &current);
        child = current.next_sibling_element();
    }
}

impl Default for InvalidationAnalysis {
    fn default() -> Self {
        Self {
            attribute_change: InvalidationKind::SELF,
            structural_change: InvalidationKind::SELF,
            uses_has: false,
            uses_sibling_combinators: false,
            uses_structural_pseudos: false,
            sibling_relative_descends: false,
        }
    }
}

/// Analyzes a stylesheet's selectors to derive exact invalidation directions.
///
/// Spec-derived reasoning:
/// - `A ~ B` / `A + B`: mutating `A` can flip `B` matches → following siblings must invalidate.
/// - `:nth-*`/`:first-child` etc.: inserting/removing siblings changes indices → siblings.
/// - `:has(> x)` / `:has(x)`: mutating a descendant can flip ancestor matches → ancestors.
/// - `:has(+ x)` / `:has(~ x)`: mutating following siblings flips the anchor → preceding siblings
///   of the mutated element need restyle (they are potential anchors). When the relative subject
///   can descend below the sibling root, the walk starts at every ancestor instead; see
///   [`InvalidationAnalysis::sibling_relative_descends`]. Callers that walk the bare direction
///   flags must apply the same climb; [`InvalidationAnalysis::attribute_targets`] and
///   [`InvalidationAnalysis::structural_targets`] do it for them.
#[must_use]
pub fn analyze_stylesheet(sheet: &Stylesheet) -> InvalidationAnalysis {
    let mut analysis = InvalidationAnalysis::default();
    for rule in &sheet.style_rules {
        analyze_selector_list(&rule.selectors, &mut analysis);
        // Scope roots and limits are selectors too. `.gate + .card` must invalidate
        // following siblings when the gate is removed (Cascade 6 §3.5).
        for scope in &rule.scopes {
            if let Some(root) = &scope.root {
                analyze_selector_list(root, &mut analysis);
            }
            if let Some(limit) = &scope.limit {
                analyze_selector_list(limit, &mut analysis);
            }
        }
    }
    analysis
}

/// Analyzes one selector list and unions its invalidation directions into `analysis`.
///
/// Exposed for callers that hold a selector list without a full stylesheet — CSSOM edits and
/// programmatically constructed selectors — so they derive exactly the same directions as
/// [`analyze_stylesheet`].
pub fn analyze_selector_list(list: &SelectorList, analysis: &mut InvalidationAnalysis) {
    for selector in &list.selectors {
        analyze_complex(selector, analysis);
    }
    // Sheet-wide implications of the features seen so far. Applying them per call is
    // idempotent (both directions only ever get set), which keeps a standalone selector list
    // analysis complete.
    if analysis.uses_sibling_combinators || analysis.uses_structural_pseudos {
        analysis.attribute_change.following_siblings = true;
        analysis.structural_change.following_siblings = true;
    }
    if analysis.uses_has {
        analysis.attribute_change.ancestors = true;
        analysis.structural_change.ancestors = true;
    }
}

fn analyze_complex(selector: &ComplexSelector, analysis: &mut InvalidationAnalysis) {
    for combinator in &selector.combinators {
        if matches!(
            combinator,
            Combinator::NextSibling | Combinator::SubsequentSibling
        ) {
            analysis.uses_sibling_combinators = true;
        }
    }
    for compound in &selector.compounds {
        for simple in &compound.simples {
            if let SimpleSelector::PseudoClass(pseudo) = simple {
                analyze_pseudo(pseudo, analysis);
            }
        }
    }
}

fn analyze_pseudo(pseudo: &PseudoClass, analysis: &mut InvalidationAnalysis) {
    match pseudo {
        PseudoClass::NthChild(nth) => {
            analysis.uses_structural_pseudos = true;
            if let Some(of) = &nth.of {
                analyze_selector_list(of, analysis);
            }
        }
        PseudoClass::NthLastChild(nth) => {
            analysis.uses_structural_pseudos = true;
            analysis.attribute_change.preceding_siblings = true;
            analysis.structural_change.preceding_siblings = true;
            if let Some(of) = &nth.of {
                analyze_selector_list(of, analysis);
            }
        }
        PseudoClass::FirstChild | PseudoClass::FirstOfType | PseudoClass::NthOfType(_) => {
            analysis.uses_structural_pseudos = true;
        }
        PseudoClass::LastChild
        | PseudoClass::OnlyChild
        | PseudoClass::LastOfType
        | PseudoClass::OnlyOfType
        | PseudoClass::NthLastOfType(_) => {
            // Spec: Selectors 4 §13.3–§13.4 — adding/removing a sibling changes end-relative
            // indices of preceding siblings.
            analysis.uses_structural_pseudos = true;
            analysis.attribute_change.preceding_siblings = true;
            analysis.structural_change.preceding_siblings = true;
        }
        PseudoClass::Empty => {
            // Spec: Selectors 4 §13.2 — inserting/removing children flips `:empty` on the
            // parent (an ancestor of the mutated child).
            analysis.uses_structural_pseudos = true;
            analysis.attribute_change.ancestors = true;
            analysis.structural_change.ancestors = true;
        }
        PseudoClass::FocusWithin | PseudoClass::TargetWithin => {
            // Spec: Selectors 4 §8.3, §9.5 — focus/target state changes on a descendant flip
            // `:focus-within` / `:target-within` on all ancestors.
            analysis.attribute_change.ancestors = true;
            analysis.structural_change.ancestors = true;
        }
        PseudoClass::Is(list)
        | PseudoClass::Where(list)
        | PseudoClass::Not(list)
        | PseudoClass::HostSelector(list)
        | PseudoClass::HostContext(list) => {
            analyze_selector_list(list, analysis);
        }
        PseudoClass::HasSlotted(argument) => {
            analysis.uses_structural_pseudos = true;
            analysis.attribute_change.ancestors = true;
            analysis.structural_change.ancestors = true;
            if let Some(list) = argument {
                analyze_selector_list(list, analysis);
            }
        }
        PseudoClass::Has(relatives) => {
            analysis.uses_has = true;
            for relative in relatives {
                if matches!(
                    relative.combinator,
                    Combinator::NextSibling | Combinator::SubsequentSibling
                ) {
                    // `:has(+ x)` anchors match before the mutated sibling (Selectors 4 §4.5).
                    analysis.attribute_change.preceding_siblings = true;
                    analysis.structural_change.preceding_siblings = true;
                    if relative_selector_descends(relative) {
                        // The anchor is separated from the mutation by the subject's position
                        // below the sibling root, so the preceding-sibling walk must start at
                        // every ancestor of the mutation, not only at the mutation itself.
                        analysis.sibling_relative_descends = true;
                    }
                }
                analyze_complex(&relative.selector, analysis);
            }
        }
        _ => {}
    }
}

/// Whether the subject of a sibling-relative `:has()` selector can be affected by a mutation
/// *below* the sibling root, forcing preceding-sibling invalidation to climb ancestors.
///
/// Two shapes qualify:
/// - a multi-compound relative selector (`:has(+ .x .y)` and `:has(~ .x > .y)`), where the
///   subject is a descendant of the sibling root rather than the sibling itself;
/// - a single-compound subject whose own match depends on its subtree (`:empty`,
///   `:focus-within`, `:target-within`, nested `:has()`), including dependencies hidden inside
///   `:is()`/`:where()`/`:not()`/`:host()` arguments and `:nth-child(… of S)` filters.
///
/// Spec: W3C Selectors Level 4 §4.5, §8.3, §9.5, §13.2.
fn relative_selector_descends(relative: &RelativeSelector) -> bool {
    relative.selector.compounds.len() > 1
        || relative
            .selector
            .compounds
            .last()
            .is_some_and(compound_depends_on_descendants)
}

fn compound_depends_on_descendants(compound: &CompoundSelector) -> bool {
    compound.simples.iter().any(|simple| match simple {
        SimpleSelector::PseudoClass(pseudo) => pseudo_depends_on_descendants(pseudo),
        _ => false,
    })
}

fn pseudo_depends_on_descendants(pseudo: &PseudoClass) -> bool {
    match pseudo {
        // Selectors 4 §8.3, §9.5, §13.2, §4.5: these pseudo-classes are decided by the
        // element's subtree, so a mutation inside the subtree flips the element's own match.
        PseudoClass::Empty
        | PseudoClass::FocusWithin
        | PseudoClass::TargetWithin
        | PseudoClass::HasSlotted(_)
        | PseudoClass::Has(_) => true,
        PseudoClass::Is(list)
        | PseudoClass::Where(list)
        | PseudoClass::Not(list)
        | PseudoClass::HostSelector(list)
        | PseudoClass::HostContext(list) => selector_list_depends_on_descendants(list),
        PseudoClass::NthChild(nth) | PseudoClass::NthLastChild(nth) => nth
            .of
            .as_ref()
            .is_some_and(selector_list_depends_on_descendants),
        _ => false,
    }
}

fn selector_list_depends_on_descendants(list: &SelectorList) -> bool {
    list.selectors.iter().any(|selector| {
        selector
            .compounds
            .iter()
            .any(compound_depends_on_descendants)
    })
}

/// Maximum recursive nesting depth for chained sibling/ancestor invalidation sets.
const MAX_INVALIDATION_DEPTH: usize = 4;

/// State pseudo-class category keyed in [`InvalidationMap::states`].
///
/// Spec: W3C Selectors Level 4 §7–§13.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StateKey {
    Hover,
    Active,
    Focus,
    FocusVisible,
    FocusWithin,
    Enabled,
    Disabled,
    Checked,
    Unchecked,
    Indeterminate,
    ReadOnly,
    ReadWrite,
    Required,
    Optional,
    Valid,
    Invalid,
    InRange,
    OutOfRange,
    UserValid,
    UserInvalid,
    Link,
    AnyLink,
    Visited,
    LocalLink,
    Target,
    TargetWithin,
    Open,
    Closed,
    PopoverOpen,
    Modal,
    Fullscreen,
    PlaceholderShown,
    Autofill,
    Default,
    Playing,
    Paused,
    Blank,
    Dir,
    Lang,
    Empty,
    Defined,
    HasSlotted,
    Root,
    CustomState,
}

/// Positive single-element filter key used to prune descendant and `:has()` anchor walks.
///
/// Every key is ASCII-lowercased so HTML quirks-mode comparisons never produce false negatives.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FilterKey {
    /// Class token (ASCII-lowercased).
    Class(String),
    /// Element ID (ASCII-lowercased).
    Id(String),
    /// Attribute local name (ASCII-lowercased).
    Attr(String),
    /// Element local tag name (ASCII-lowercased).
    Tag(String),
}

impl FilterKey {
    /// Returns whether `element` satisfies this filter key (ASCII case-insensitive for safety).
    #[must_use]
    pub fn matches_element<E: Element>(&self, element: &E) -> bool {
        match self {
            Self::Class(wanted) => element.class_attr().is_some_and(|raw| {
                raw.split_ascii_whitespace()
                    .any(|token| token.eq_ignore_ascii_case(wanted))
            }),
            Self::Id(wanted) => element.has_id(wanted, true),
            Self::Attr(wanted) => element.attribute(wanted).is_some(),
            Self::Tag(wanted) => element.tag_name().eq_ignore_ascii_case(wanted),
        }
    }
}

/// Descendant scope attached to an [`InvalidationSet`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DescendantSet {
    /// No descendants need restyling (only `invalidate_self` / siblings / `:has()` edges).
    #[default]
    None,
    /// Only descendants matching at least one [`FilterKey`] in the list need restyling.
    Filtered(Vec<FilterKey>),
    /// Every descendant in the subtree must be restyled.
    WholeSubtree,
}

impl DescendantSet {
    /// Unions `other` into `self`.
    pub fn merge(&mut self, other: &Self) {
        match (&mut *self, other) {
            (_, Self::None) | (Self::WholeSubtree, _) => {}
            (_, Self::WholeSubtree) => *self = Self::WholeSubtree,
            (Self::None, Self::Filtered(keys)) => *self = Self::Filtered(keys.clone()),
            (Self::Filtered(existing), Self::Filtered(keys)) => {
                for key in keys {
                    if !existing.contains(key) {
                        existing.push(key.clone());
                    }
                }
            }
        }
    }

    /// Returns whether `self` requires inspecting no descendants.
    #[must_use]
    pub const fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    /// Returns whether `element` matches this descendant filter.
    #[must_use]
    pub fn matches_element<E: Element>(&self, element: &E) -> bool {
        match self {
            Self::None => false,
            Self::WholeSubtree => true,
            Self::Filtered(keys) => keys.iter().any(|key| key.matches_element(element)),
        }
    }
}

/// Upward traversal scope for a `:has()` invalidation edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UpScope {
    /// Stay on the mutated element (used by single-compound `:has(+ .x)` / `:has(~ .x)`).
    SelfOnly,
    /// Visit only the mutated element's direct parent (`:has(> .x)`).
    Parent,
    /// Visit all strict ancestors (or self + ancestors when paired with sibling steps).
    Ancestors,
}

/// Leftward sibling traversal scope applied after stepping via [`UpScope`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrevSiblingScope {
    /// Do not step to preceding siblings (descendant/child relative selectors).
    None,
    /// Step to the immediately preceding element sibling (`:has(+ ...)`).
    Prev,
    /// Step to every preceding element sibling (`:has(~ ...)` or inner sibling combinators).
    AllPrev,
}

/// Reverse invalidation edge generated from `:has()` (Selectors 4 §4.5) or `:nth-last-child(… of S)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HasInvalidationEdge {
    /// Upward hop(s) from the mutated element before optional sibling hops.
    pub up: UpScope,
    /// Leftward sibling hop(s) reaching the candidate anchor element.
    pub prev_sibling: PrevSiblingScope,
    /// Optional positive filter on the anchor element itself (`None` = any element).
    pub target_filter: Option<Vec<FilterKey>>,
    /// Invalidation set applied once a matching anchor element is reached.
    pub then: InvalidationSet,
}

impl HasInvalidationEdge {
    /// Returns whether `element` passes [`Self::target_filter`].
    #[must_use]
    pub fn matches_anchor<E: Element>(&self, element: &E) -> bool {
        self.target_filter
            .as_ref()
            .is_none_or(|keys| keys.iter().any(|key| key.matches_element(element)))
    }
}

/// Selector-derived invalidation instructions triggered when one key mutates on an element.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InvalidationSet {
    /// Restyle the mutated (or reached target) element itself.
    pub invalidate_self: bool,
    /// Descendants of the target element to restyle.
    pub descendants: DescendantSet,
    /// Invalidation applied to the next element sibling (`+`).
    pub sibling_next: Option<Box<InvalidationSet>>,
    /// Invalidation applied to all following element siblings (`~` / `:nth-child(… of S)`).
    pub sibling_subsequent: Option<Box<InvalidationSet>>,
    /// Reverse edges for `:has()` anchors and end-relative `:nth-last-child(… of S)`.
    pub has_edges: Vec<HasInvalidationEdge>,
}

impl InvalidationSet {
    /// Invalidates only the target element itself.
    pub const SELF: Self = Self {
        invalidate_self: true,
        descendants: DescendantSet::None,
        sibling_next: None,
        sibling_subsequent: None,
        has_edges: Vec::new(),
    };

    /// Returns `true` when this set schedules no work.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.invalidate_self
            && self.descendants.is_none()
            && self.sibling_next.is_none()
            && self.sibling_subsequent.is_none()
            && self.has_edges.is_empty()
    }

    /// Unions `other` into `self`, flattening overly deep chains into `WholeSubtree`.
    pub fn merge(&mut self, other: &Self) {
        self.merge_at_depth(other, 0);
    }

    fn merge_at_depth(&mut self, other: &Self, depth: usize) {
        self.invalidate_self |= other.invalidate_self;
        if depth >= MAX_INVALIDATION_DEPTH {
            if !other.descendants.is_none()
                || other.sibling_next.is_some()
                || other.sibling_subsequent.is_some()
                || !other.has_edges.is_empty()
            {
                self.descendants = DescendantSet::WholeSubtree;
            }
            return;
        }
        self.descendants.merge(&other.descendants);
        if let Some(next) = &other.sibling_next {
            match &mut self.sibling_next {
                Some(existing) => existing.merge_at_depth(next, depth + 1),
                None => self.sibling_next = Some(next.clone()),
            }
        }
        if let Some(sub) = &other.sibling_subsequent {
            match &mut self.sibling_subsequent {
                Some(existing) => existing.merge_at_depth(sub, depth + 1),
                None => self.sibling_subsequent = Some(sub.clone()),
            }
        }
        for edge in &other.has_edges {
            if let Some(existing) = self.has_edges.iter_mut().find(|cand| {
                cand.up == edge.up
                    && cand.prev_sibling == edge.prev_sibling
                    && cand.target_filter == edge.target_filter
            }) {
                existing.then.merge_at_depth(&edge.then, depth + 1);
            } else {
                self.has_edges.push(edge.clone());
            }
        }
    }

    /// Returns whether this set only sets `invalidate_self` and/or `descendants`.
    fn is_self_or_descendants_only(&self) -> bool {
        self.sibling_next.is_none()
            && self.sibling_subsequent.is_none()
            && self.has_edges.is_empty()
    }
}

/// Structural pseudo-class and combinator presence flags guiding `ChildInserted`/`ChildRemoved`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StructuralInvalidation {
    /// Any rule selects `:empty`.
    pub uses_empty: bool,
    /// Any rule selects `:first-child`, `:first-of-type`, `:nth-child`, or `:nth-of-type`.
    pub uses_forward_child_index: bool,
    /// Any rule selects `:last-child`, `:only-child`, `:last-of-type`, `:only-of-type`, `:nth-last-*`.
    pub uses_end_relative_child_index: bool,
    /// Any rule uses `+` or `~` combinators (including inside `:has()` or `@scope`).
    pub uses_sibling_combinators: bool,
    /// Any rule uses `:has()`.
    pub uses_has: bool,
    /// A `:has()` anchor compound has no positive id/class/attribute/tag
    /// filter, so structural mutations must invalidate ancestor subtrees
    /// conservatively instead of following indexed feature sets.
    pub uses_unfiltered_has_anchor: bool,
    /// Any rule uses `:has-slotted`.
    pub uses_has_slotted: bool,
    /// Any rule uses `:focus-within` or `:target-within`.
    pub uses_within: bool,
    /// Any rule uses sibling-relative `:has(+ ...)` / `:has(~ ...)`.
    pub uses_sibling_has: bool,
    /// Any rule uses sibling-relative `:has()` whose subject descends below the sibling root.
    pub uses_sibling_has_descends: bool,
}

impl StructuralInvalidation {
    /// Unions `other` into `self`.
    pub fn union(&mut self, other: &Self) {
        self.uses_empty |= other.uses_empty;
        self.uses_forward_child_index |= other.uses_forward_child_index;
        self.uses_end_relative_child_index |= other.uses_end_relative_child_index;
        self.uses_sibling_combinators |= other.uses_sibling_combinators;
        self.uses_has |= other.uses_has;
        self.uses_unfiltered_has_anchor |= other.uses_unfiltered_has_anchor;
        self.uses_has_slotted |= other.uses_has_slotted;
        self.uses_within |= other.uses_within;
        self.uses_sibling_has |= other.uses_sibling_has;
        self.uses_sibling_has_descends |= other.uses_sibling_has_descends;
    }
}

/// Per-key invalidation sets derived directly from stylesheet selectors.
///
/// Spec: W3C Selectors Level 4 §4.5 (`:has`), §6 (attributes), §13 (structural), §14 (siblings);
/// CSS Cascade Level 6 §3.5 (`@scope`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InvalidationMap {
    /// Class token (ASCII-lowercased) -> invalidation set.
    pub classes: HashMap<String, InvalidationSet>,
    /// Class-prefix selector (`.foo-`, ASCII-lowercased) -> invalidation set.
    pub class_prefixes: Vec<(String, InvalidationSet)>,
    /// ID value (ASCII-lowercased) -> invalidation set.
    pub ids: HashMap<String, InvalidationSet>,
    /// Attribute local name (ASCII-lowercased) -> invalidation set.
    pub attributes: HashMap<String, InvalidationSet>,
    /// Element dynamic/content state -> invalidation set.
    pub states: HashMap<StateKey, InvalidationSet>,
    /// Element tag local name (ASCII-lowercased) -> invalidation set (structural mutations).
    pub tags: HashMap<String, InvalidationSet>,
    /// Structural mutation presence flags across all indexed rules.
    pub structural: StructuralInvalidation,
}

impl InvalidationMap {
    /// Builds an [`InvalidationMap`] from every style rule (and `@scope` boundary) in `sheet`.
    #[must_use]
    pub fn build(sheet: &Stylesheet) -> Self {
        let mut map = Self::default();
        for rule in &sheet.style_rules {
            let scope_then = InvalidationSet {
                invalidate_self: true,
                descendants: DescendantSet::WholeSubtree,
                ..InvalidationSet::default()
            };
            for scope in &rule.scopes {
                if let Some(root) = &scope.root {
                    map.record_selector_list(root, &scope_then, 0);
                }
                if let Some(limit) = &scope.limit {
                    map.record_selector_list(limit, &scope_then, 0);
                }
            }
            map.record_selector_list(&rule.selectors, &InvalidationSet::SELF, 0);
        }
        map
    }

    /// Unions `other` into `self`.
    pub fn union(&mut self, other: &Self) {
        for (k, v) in &other.classes {
            merge_entry(&mut self.classes, k, v);
        }
        for (prefix, set) in &other.class_prefixes {
            self.insert_class_prefix(prefix, set);
        }
        for (k, v) in &other.ids {
            merge_entry(&mut self.ids, k, v);
        }
        for (k, v) in &other.attributes {
            merge_entry(&mut self.attributes, k, v);
        }
        for (&k, v) in &other.states {
            self.states.entry(k).or_default().merge(v);
        }
        for (k, v) in &other.tags {
            merge_entry(&mut self.tags, k, v);
        }
        self.structural.union(&other.structural);
    }

    /// Looks up invalidation rules for a class token (ASCII case-insensitive).
    #[must_use]
    pub fn for_class(&self, class: &str) -> Option<&InvalidationSet> {
        let lower = class.to_ascii_lowercase();
        self.classes.get(&lower)
    }

    /// Calls `visit` for any `.prefix-` class-prefix rule matching `class`.
    pub fn visit_class_prefixes(&self, class: &str, mut visit: impl FnMut(&InvalidationSet)) {
        if self.class_prefixes.is_empty() {
            return;
        }
        let lower = class.to_ascii_lowercase();
        for (prefix, set) in &self.class_prefixes {
            if lower.starts_with(prefix) {
                visit(set);
            }
        }
    }

    /// Looks up invalidation rules for an ID value (ASCII case-insensitive).
    #[must_use]
    pub fn for_id(&self, id: &str) -> Option<&InvalidationSet> {
        let lower = id.to_ascii_lowercase();
        self.ids.get(&lower)
    }

    /// Looks up invalidation rules for an attribute local name (ASCII case-insensitive).
    #[must_use]
    pub fn for_attribute(&self, name: &str) -> Option<&InvalidationSet> {
        let lower = name.to_ascii_lowercase();
        self.attributes.get(&lower)
    }

    /// Looks up invalidation rules for a state pseudo-class category.
    #[must_use]
    pub fn for_state(&self, state: StateKey) -> Option<&InvalidationSet> {
        self.states.get(&state)
    }

    /// Looks up invalidation rules for an element local tag name (ASCII case-insensitive).
    #[must_use]
    pub fn for_tag(&self, tag: &str) -> Option<&InvalidationSet> {
        let lower = tag.to_ascii_lowercase();
        self.tags.get(&lower)
    }

    fn insert_class_prefix(&mut self, prefix: &str, set: &InvalidationSet) {
        if let Some((_, existing)) = self.class_prefixes.iter_mut().find(|(p, _)| p == prefix) {
            existing.merge(set);
        } else {
            self.class_prefixes.push((prefix.to_owned(), set.clone()));
        }
    }

    fn record_selector_list(
        &mut self,
        list: &SelectorList,
        right_base: &InvalidationSet,
        depth: usize,
    ) {
        for selector in &list.selectors {
            self.record_complex(selector, right_base, depth);
        }
    }

    fn record_complex(
        &mut self,
        selector: &ComplexSelector,
        right_base: &InvalidationSet,
        depth: usize,
    ) {
        if selector.compounds.is_empty() {
            return;
        }
        let mut right_set = right_base.clone();
        for idx in (0..selector.compounds.len()).rev() {
            let compound = &selector.compounds[idx];
            self.record_compound(compound, &right_set, depth);
            if idx == 0 {
                break;
            }
            let combinator = selector.combinators[idx - 1];
            if matches!(
                combinator,
                Combinator::NextSibling | Combinator::SubsequentSibling
            ) {
                self.structural.uses_sibling_combinators = true;
            }
            let subject_filter = compound_filter(compound);
            right_set = step_left(combinator, subject_filter, right_set, depth);
        }
    }

    fn record_compound(
        &mut self,
        compound: &CompoundSelector,
        right_set: &InvalidationSet,
        depth: usize,
    ) {
        for simple in &compound.simples {
            self.record_simple(simple, compound, right_set, depth);
        }
    }

    fn record_simple(
        &mut self,
        simple: &SimpleSelector,
        compound: &CompoundSelector,
        right_set: &InvalidationSet,
        depth: usize,
    ) {
        match simple {
            SimpleSelector::Class(name) => {
                merge_entry(&mut self.classes, &name.to_ascii_lowercase(), right_set);
            }
            SimpleSelector::ClassPrefix(prefix) => {
                self.insert_class_prefix(&prefix.to_ascii_lowercase(), right_set);
            }
            SimpleSelector::Id(id) => {
                merge_entry(&mut self.ids, &id.to_ascii_lowercase(), right_set);
            }
            SimpleSelector::Attribute(attr) => {
                merge_entry(
                    &mut self.attributes,
                    &attr.name.to_ascii_lowercase(),
                    right_set,
                );
            }
            SimpleSelector::Type { name, .. } => {
                merge_entry(&mut self.tags, &name.to_ascii_lowercase(), right_set);
            }
            SimpleSelector::PseudoClass(pseudo) => {
                self.record_pseudo(pseudo, compound, right_set, depth);
            }
            SimpleSelector::PseudoElement(PseudoElement::Slotted(inner)) => {
                self.record_compound(inner, right_set, depth + 1);
            }
            SimpleSelector::Universal(_)
            | SimpleSelector::PseudoElement(_)
            | SimpleSelector::Nesting => {}
        }
    }

    fn record_pseudo(
        &mut self,
        pseudo: &PseudoClass,
        compound: &CompoundSelector,
        right_set: &InvalidationSet,
        depth: usize,
    ) {
        if depth >= MAX_INVALIDATION_DEPTH {
            return;
        }
        if let Some(key) = pseudo_state_key(pseudo) {
            self.states.entry(key).or_default().merge(right_set);
        }
        match pseudo {
            PseudoClass::Empty => self.structural.uses_empty = true,
            PseudoClass::FocusWithin | PseudoClass::TargetWithin => {
                self.structural.uses_within = true;
            }
            PseudoClass::FirstChild | PseudoClass::FirstOfType | PseudoClass::NthOfType(_) => {
                self.structural.uses_forward_child_index = true;
            }
            PseudoClass::LastChild
            | PseudoClass::OnlyChild
            | PseudoClass::LastOfType
            | PseudoClass::OnlyOfType
            | PseudoClass::NthLastOfType(_) => {
                self.structural.uses_end_relative_child_index = true;
            }
            PseudoClass::NthChild(nth) => {
                self.structural.uses_forward_child_index = true;
                if let Some(of) = &nth.of {
                    let mut filter_set = right_set.clone();
                    let sub = widen_for_sibling_filter(right_set);
                    filter_set.sibling_subsequent = Some(Box::new(sub));
                    self.record_selector_list(of, &filter_set, depth + 1);
                }
            }
            PseudoClass::NthLastChild(nth) => {
                self.structural.uses_end_relative_child_index = true;
                if let Some(of) = &nth.of {
                    let mut filter_set = right_set.clone();
                    filter_set.has_edges.push(HasInvalidationEdge {
                        up: UpScope::SelfOnly,
                        prev_sibling: PrevSiblingScope::AllPrev,
                        target_filter: None,
                        then: widen_for_sibling_filter(right_set),
                    });
                    self.record_selector_list(of, &filter_set, depth + 1);
                }
            }
            PseudoClass::Is(list)
            | PseudoClass::Where(list)
            | PseudoClass::Not(list)
            | PseudoClass::HostSelector(list)
            | PseudoClass::HostContext(list) => {
                self.record_selector_list(list, right_set, depth + 1);
            }
            PseudoClass::HasSlotted(argument) => {
                self.structural.uses_has_slotted = true;
                if let Some(list) = argument {
                    self.record_selector_list(list, right_set, depth + 1);
                }
            }
            PseudoClass::Has(relatives) => {
                self.structural.uses_has = true;
                let target_filter = compound_filter(compound);
                if target_filter.is_none() {
                    self.structural.uses_unfiltered_has_anchor = true;
                }
                for relative in relatives {
                    self.record_has_relative(
                        relative,
                        target_filter.as_ref(),
                        right_set,
                        depth + 1,
                    );
                }
            }
            _ => {}
        }
    }

    fn record_has_relative(
        &mut self,
        relative: &RelativeSelector,
        target_filter: Option<&Vec<FilterKey>>,
        right_set: &InvalidationSet,
        depth: usize,
    ) {
        let is_sibling_rel = matches!(
            relative.combinator,
            Combinator::NextSibling | Combinator::SubsequentSibling
        );
        if is_sibling_rel {
            self.structural.uses_sibling_has = true;
            if relative_selector_descends(relative) {
                self.structural.uses_sibling_has_descends = true;
            }
        }
        let has_inner_sibling = relative
            .selector
            .combinators
            .iter()
            .any(|c| matches!(c, Combinator::NextSibling | Combinator::SubsequentSibling));
        if has_inner_sibling {
            self.structural.uses_sibling_combinators = true;
        }
        let prev_sibling = match relative.combinator {
            Combinator::NextSibling if has_inner_sibling => PrevSiblingScope::AllPrev,
            Combinator::NextSibling => PrevSiblingScope::Prev,
            Combinator::SubsequentSibling => PrevSiblingScope::AllPrev,
            _ => PrevSiblingScope::None,
        };
        let total = relative.selector.compounds.len();
        for (idx, compound) in relative.selector.compounds.iter().enumerate() {
            let descends_below_root = idx > 0
                || relative.combinator == Combinator::Descendant
                || compound_depends_on_descendants(compound);
            let up = match relative.combinator {
                Combinator::Child if idx == 0 => UpScope::Parent,
                Combinator::NextSibling | Combinator::SubsequentSibling if descends_below_root => {
                    UpScope::Ancestors
                }
                Combinator::NextSibling | Combinator::SubsequentSibling => UpScope::SelfOnly,
                Combinator::Descendant | Combinator::Child | Combinator::Column => {
                    UpScope::Ancestors
                }
            };
            let edge = HasInvalidationEdge {
                up,
                prev_sibling,
                target_filter: target_filter.cloned(),
                then: right_set.clone(),
            };
            let mut key_set = InvalidationSet::default();
            key_set.has_edges.push(edge);
            // If an element inside `:has()` is nested in a compound selector, mark inner
            // structural pseudo flags as well.
            if idx + 1 < total
                && matches!(
                    relative.selector.combinators[idx],
                    Combinator::NextSibling | Combinator::SubsequentSibling
                )
            {
                self.structural.uses_sibling_combinators = true;
            }
            self.record_compound(compound, &key_set, depth);
        }
    }
}

/// Maps an ASCII-lowercased attribute name to pseudo-classes whose match it can flip.
///
/// Spec: W3C Selectors Level 4 §7–§8, §11–§12; WHATWG HTML §4.10, §4.12.
#[must_use]
pub fn attr_pseudo_states(attr_lower: &str) -> &'static [StateKey] {
    match attr_lower {
        "href" => &[
            StateKey::Link,
            StateKey::AnyLink,
            StateKey::Visited,
            StateKey::LocalLink,
        ],
        "disabled" => &[StateKey::Disabled, StateKey::Enabled],
        "checked" => &[
            StateKey::Checked,
            StateKey::Unchecked,
            StateKey::Indeterminate,
        ],
        "open" => &[StateKey::Open, StateKey::Closed],
        "popover" => &[StateKey::PopoverOpen],
        "required" => &[StateKey::Required, StateKey::Optional],
        "readonly" | "contenteditable" => &[StateKey::ReadOnly, StateKey::ReadWrite],
        "selected" => &[StateKey::Default],
        "dir" => &[StateKey::Dir],
        "lang" => &[StateKey::Lang],
        "id" => &[StateKey::Target, StateKey::TargetWithin],
        "value" | "placeholder" | "min" | "max" | "step" | "pattern" | "type" | "minlength"
        | "maxlength" => &[
            StateKey::Valid,
            StateKey::Invalid,
            StateKey::InRange,
            StateKey::OutOfRange,
            StateKey::PlaceholderShown,
            StateKey::Blank,
            StateKey::Required,
            StateKey::Optional,
            StateKey::Enabled,
            StateKey::Disabled,
            StateKey::ReadOnly,
            StateKey::ReadWrite,
            StateKey::Checked,
            StateKey::Unchecked,
        ],
        _ => &[],
    }
}

fn merge_entry(map: &mut HashMap<String, InvalidationSet>, key: &str, set: &InvalidationSet) {
    if set.is_empty() {
        return;
    }
    if let Some(existing) = map.get_mut(key) {
        existing.merge(set);
    } else {
        map.insert(key.to_owned(), set.clone());
    }
}

fn widen_for_sibling_filter(right_set: &InvalidationSet) -> InvalidationSet {
    if right_set.is_self_or_descendants_only() && right_set.descendants.is_none() {
        InvalidationSet::SELF
    } else {
        InvalidationSet {
            invalidate_self: true,
            descendants: DescendantSet::WholeSubtree,
            ..InvalidationSet::default()
        }
    }
}

fn filter_to_descendant_set(filter: Option<Vec<FilterKey>>) -> DescendantSet {
    match filter {
        Some(keys) if !keys.is_empty() => DescendantSet::Filtered(keys),
        _ => DescendantSet::WholeSubtree,
    }
}

fn step_left(
    combinator: Combinator,
    subject_filter: Option<Vec<FilterKey>>,
    right_set: InvalidationSet,
    depth: usize,
) -> InvalidationSet {
    if depth >= MAX_INVALIDATION_DEPTH {
        return InvalidationSet {
            invalidate_self: false,
            descendants: DescendantSet::WholeSubtree,
            ..InvalidationSet::default()
        };
    }
    match combinator {
        Combinator::Descendant | Combinator::Child => {
            if !right_set.has_edges.is_empty() {
                // Inside `:has(+ :is(.b .c))`, mutating `.b` can reach anchors via both
                // `.b`'s subtree and ancestor-climbed `:has()` edges.
                let mut edges = right_set.has_edges;
                for edge in &mut edges {
                    edge.up = UpScope::Ancestors;
                }
                InvalidationSet {
                    invalidate_self: false,
                    descendants: DescendantSet::WholeSubtree,
                    has_edges: edges,
                    ..InvalidationSet::default()
                }
            } else if right_set.is_self_or_descendants_only() {
                let descendants = if right_set.descendants.is_none() {
                    filter_to_descendant_set(subject_filter)
                } else {
                    right_set.descendants
                };
                InvalidationSet {
                    invalidate_self: false,
                    descendants,
                    ..InvalidationSet::default()
                }
            } else {
                InvalidationSet {
                    invalidate_self: false,
                    descendants: DescendantSet::WholeSubtree,
                    ..InvalidationSet::default()
                }
            }
        }
        Combinator::NextSibling => {
            if right_set.sibling_next.is_some() || right_set.sibling_subsequent.is_some() {
                InvalidationSet {
                    invalidate_self: false,
                    sibling_subsequent: Some(Box::new(InvalidationSet {
                        invalidate_self: true,
                        descendants: DescendantSet::WholeSubtree,
                        ..InvalidationSet::default()
                    })),
                    ..InvalidationSet::default()
                }
            } else {
                InvalidationSet {
                    invalidate_self: false,
                    sibling_next: Some(Box::new(right_set)),
                    ..InvalidationSet::default()
                }
            }
        }
        Combinator::SubsequentSibling => {
            if right_set.sibling_next.is_some() || right_set.sibling_subsequent.is_some() {
                InvalidationSet {
                    invalidate_self: false,
                    sibling_subsequent: Some(Box::new(InvalidationSet {
                        invalidate_self: true,
                        descendants: DescendantSet::WholeSubtree,
                        ..InvalidationSet::default()
                    })),
                    ..InvalidationSet::default()
                }
            } else {
                InvalidationSet {
                    invalidate_self: false,
                    sibling_subsequent: Some(Box::new(right_set)),
                    ..InvalidationSet::default()
                }
            }
        }
        Combinator::Column => InvalidationSet {
            invalidate_self: true,
            descendants: DescendantSet::WholeSubtree,
            ..InvalidationSet::default()
        },
    }
}

/// Returns a sound positive filter for elements matching `compound`, preferring the narrowest
/// key (`#id` > `.class` > `[attr]` > `tag`), or `None` if no sound filter exists.
fn compound_filter(compound: &CompoundSelector) -> Option<Vec<FilterKey>> {
    let mut best_id: Option<FilterKey> = None;
    let mut best_class: Option<FilterKey> = None;
    let mut best_attr: Option<FilterKey> = None;
    let mut best_tag: Option<FilterKey> = None;
    let mut best_or: Option<Vec<FilterKey>> = None;

    for simple in &compound.simples {
        match simple {
            SimpleSelector::Id(id) if best_id.is_none() => {
                best_id = Some(FilterKey::Id(id.to_ascii_lowercase()));
            }
            SimpleSelector::Class(name) if best_class.is_none() => {
                best_class = Some(FilterKey::Class(name.to_ascii_lowercase()));
            }
            SimpleSelector::Attribute(attr)
                if best_attr.is_none() && !attr.name.bytes().any(|b| b.is_ascii_uppercase()) =>
            {
                best_attr = Some(FilterKey::Attr(attr.name.clone()));
            }
            SimpleSelector::Type { name, .. } if best_tag.is_none() => {
                best_tag = Some(FilterKey::Tag(name.to_ascii_lowercase()));
            }
            SimpleSelector::PseudoClass(PseudoClass::Is(list) | PseudoClass::Where(list))
                if best_or.is_none() =>
            {
                let mut combined = Vec::new();
                let mut all_filtered = !list.selectors.is_empty();
                for sel in &list.selectors {
                    if let Some(subject) = sel.subject()
                        && let Some(keys) = compound_filter(subject)
                    {
                        for key in keys {
                            if !combined.contains(&key) {
                                combined.push(key);
                            }
                        }
                    } else {
                        all_filtered = false;
                        break;
                    }
                }
                if all_filtered && !combined.is_empty() {
                    best_or = Some(combined);
                }
            }
            _ => {}
        }
    }

    best_id
        .or(best_class)
        .or(best_attr)
        .or(best_tag)
        .map(|key| vec![key])
        .or(best_or)
}

fn pseudo_state_key(pseudo: &PseudoClass) -> Option<StateKey> {
    match pseudo {
        PseudoClass::Hover => Some(StateKey::Hover),
        PseudoClass::Active => Some(StateKey::Active),
        PseudoClass::Focus => Some(StateKey::Focus),
        PseudoClass::FocusVisible => Some(StateKey::FocusVisible),
        PseudoClass::FocusWithin => Some(StateKey::FocusWithin),
        PseudoClass::Enabled => Some(StateKey::Enabled),
        PseudoClass::Disabled => Some(StateKey::Disabled),
        PseudoClass::Checked => Some(StateKey::Checked),
        PseudoClass::Unchecked => Some(StateKey::Unchecked),
        PseudoClass::Indeterminate => Some(StateKey::Indeterminate),
        PseudoClass::ReadOnly => Some(StateKey::ReadOnly),
        PseudoClass::ReadWrite => Some(StateKey::ReadWrite),
        PseudoClass::Required => Some(StateKey::Required),
        PseudoClass::Optional => Some(StateKey::Optional),
        PseudoClass::Valid => Some(StateKey::Valid),
        PseudoClass::Invalid => Some(StateKey::Invalid),
        PseudoClass::InRange => Some(StateKey::InRange),
        PseudoClass::OutOfRange => Some(StateKey::OutOfRange),
        PseudoClass::UserValid => Some(StateKey::UserValid),
        PseudoClass::UserInvalid => Some(StateKey::UserInvalid),
        PseudoClass::Link => Some(StateKey::Link),
        PseudoClass::AnyLink => Some(StateKey::AnyLink),
        PseudoClass::Visited => Some(StateKey::Visited),
        PseudoClass::LocalLink => Some(StateKey::LocalLink),
        PseudoClass::Target => Some(StateKey::Target),
        PseudoClass::TargetWithin => Some(StateKey::TargetWithin),
        PseudoClass::Open => Some(StateKey::Open),
        PseudoClass::Closed => Some(StateKey::Closed),
        PseudoClass::PopoverOpen => Some(StateKey::PopoverOpen),
        PseudoClass::Modal => Some(StateKey::Modal),
        PseudoClass::Fullscreen => Some(StateKey::Fullscreen),
        PseudoClass::PlaceholderShown => Some(StateKey::PlaceholderShown),
        PseudoClass::Autofill => Some(StateKey::Autofill),
        PseudoClass::Default => Some(StateKey::Default),
        PseudoClass::Playing => Some(StateKey::Playing),
        PseudoClass::Paused => Some(StateKey::Paused),
        PseudoClass::Blank => Some(StateKey::Blank),
        PseudoClass::Dir(_) => Some(StateKey::Dir),
        PseudoClass::Lang(_) => Some(StateKey::Lang),
        PseudoClass::Empty => Some(StateKey::Empty),
        PseudoClass::Defined => Some(StateKey::Defined),
        PseudoClass::HasSlotted(_) => Some(StateKey::HasSlotted),
        PseudoClass::Root => Some(StateKey::Root),
        PseudoClass::CustomState(_) => Some(StateKey::CustomState),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::rc::Rc;

    use ae_css::selector::parse_selector_list_str;

    use crate::element::{TestElement, TestTree};

    #[test]
    fn has_and_sibling_directions() {
        let plain = Stylesheet::parse(".a .b { color: red; }");
        let a = analyze_stylesheet(&plain);
        assert_eq!(a.attribute_change, InvalidationKind::SELF);

        let sib = Stylesheet::parse(".a + .b { color: red; }");
        let a = analyze_stylesheet(&sib);
        assert!(a.attribute_change.following_siblings);
        assert!(!a.attribute_change.ancestors);

        let has = Stylesheet::parse(".a:has(> .b) { color: red; }");
        let a = analyze_stylesheet(&has);
        assert!(a.attribute_change.ancestors);
        assert!(a.uses_has);

        let has_sib = Stylesheet::parse(".a:has(+ .b) { color: red; }");
        let a = analyze_stylesheet(&has_sib);
        assert!(a.attribute_change.preceding_siblings);

        let nth = Stylesheet::parse("li:nth-child(2n) { color: red; }");
        let a = analyze_stylesheet(&nth);
        assert!(a.uses_structural_pseudos);
    }

    #[test]
    fn end_relative_structural_pseudos_invalidate_preceding_siblings() {
        for css in [
            "li:last-child { color: red; }",
            "li:only-child { color: red; }",
            "li:nth-last-child(2n) { color: red; }",
            "li:last-of-type { color: red; }",
            "li:only-of-type { color: red; }",
            "li:nth-last-of-type(2n) { color: red; }",
        ] {
            let a = analyze_stylesheet(&Stylesheet::parse(css));
            assert!(
                a.structural_change.preceding_siblings,
                "{css} must set structural_change.preceding_siblings"
            );
            assert!(
                a.attribute_change.preceding_siblings,
                "{css} must set attribute_change.preceding_siblings"
            );
        }
    }

    #[test]
    fn within_and_empty_pseudos_invalidate_ancestors() {
        for css in [
            "form:focus-within { color: red; }",
            "section:target-within { color: red; }",
            "div:empty { color: red; }",
        ] {
            let a = analyze_stylesheet(&Stylesheet::parse(css));
            assert!(
                a.attribute_change.ancestors,
                "{css} must set attribute_change.ancestors"
            );
            assert!(
                a.structural_change.ancestors,
                "{css} must set structural_change.ancestors"
            );
        }
    }

    #[test]
    fn scope_boundary_sibling_invalidates_following_siblings() {
        let sheet = Stylesheet::parse("@scope (.gate + .card) { p { color: red; } }");
        let analysis = analyze_stylesheet(&sheet);
        assert!(analysis.uses_sibling_combinators);
        assert!(analysis.attribute_change.following_siblings);
        assert!(analysis.structural_change.following_siblings);
        assert!(analysis.attribute_change.self_and_descendants);
    }

    fn analyze(css: &str) -> InvalidationAnalysis {
        analyze_stylesheet(&Stylesheet::parse(css))
    }

    #[test]
    fn sibling_relative_has_directions_are_exact() {
        // Spec: Selectors 4 §4.5 — `:has(+ x)` / `:has(~ x)` anchors match before the mutated
        // sibling, so the reverse direction plus the always-on upward `:has()` direction is
        // required, and no forward sibling direction is (the leading combinator is not part of
        // the selector's own combinator list).
        for css in [
            "div:has(+ .b) { color: red; }",
            "div:has(~ .b) { color: red; }",
        ] {
            let analysis = analyze(css);
            assert!(analysis.uses_has, "{css}");
            assert_eq!(
                analysis.attribute_change,
                InvalidationKind {
                    self_and_descendants: true,
                    following_siblings: false,
                    ancestors: true,
                    preceding_siblings: true,
                },
                "{css}"
            );
            assert_eq!(
                analysis.structural_change, analysis.attribute_change,
                "{css}"
            );
            assert!(!analysis.uses_sibling_combinators, "{css}");
            assert!(!analysis.sibling_relative_descends, "{css}");
        }
    }

    #[test]
    fn descendant_relative_has_needs_only_upward_invalidation() {
        // Spec: Selectors 4 §4.5 — a descendant/child relative selector can only match inside
        // the anchor's subtree, so mutating a descendant flips the anchor match upward and no
        // sibling invalidation is needed.
        for css in [
            "div:has(> .b) { color: red; }",
            "div:has(.a .b) { color: red; }",
            "div:has(> .b .c) { color: red; }",
        ] {
            let analysis = analyze(css);
            assert_eq!(
                analysis.attribute_change,
                InvalidationKind {
                    self_and_descendants: true,
                    following_siblings: false,
                    ancestors: true,
                    preceding_siblings: false,
                },
                "{css}"
            );
            assert_eq!(
                analysis.structural_change, analysis.attribute_change,
                "{css}"
            );
            assert!(!analysis.sibling_relative_descends, "{css}");
            assert!(!analysis.uses_sibling_combinators, "{css}");
        }
    }

    #[test]
    fn has_slotted_needs_ancestor_and_forward_sibling_invalidation() {
        // Spec: CSS Shadow 1 §3.2.5 — `:has-slotted` is decided by the slot's
        // assignment list, which is fed by the *host's* child list, so a mutation
        // anywhere below the slot must restyle every ancestor. The bare form and both
        // polarities (the functional argument, and `:not()` around either) derive the
        // same directions.
        for css in [
            "slot:has-slotted { color: red; }",
            "slot:not(:has-slotted) + p { color: red; }",
            "slot:not(:has-slotted(div)) + p { color: red; }",
            "slot:has-slotted(.item) ~ p { color: red; }",
        ] {
            let analysis = analyze(css);
            assert!(analysis.uses_structural_pseudos, "{css}");
            assert!(analysis.structural_change.ancestors, "{css}");
            assert!(analysis.attribute_change.ancestors, "{css}");
            assert!(analysis.structural_change.self_and_descendants, "{css}");
        }
        // The left compound's own `+` also needs forward sibling invalidation.
        let analysis = analyze("slot:not(:has-slotted(div)) + p { color: red; }");
        assert!(analysis.uses_sibling_combinators);
        assert!(analysis.structural_change.following_siblings);
        assert!(analysis.attribute_change.following_siblings);
    }

    #[test]
    fn has_slotted_argument_dependencies_are_analyzed() {
        // Spec: CSS Shadow 1 §3.2.5 with Selectors 4 §4.5 — the argument is matched
        // against the slotted element, so its own subtree dependencies must reach the
        // analysis too: `:has-slotted(:has(.x))` needs ancestor invalidation for `.x`
        // as well.
        let analysis = analyze("slot:has-slotted(:has(> .x)) { color: red; }");
        assert!(analysis.uses_has);
        assert!(analysis.attribute_change.ancestors);
        assert!(analysis.structural_change.ancestors);
    }

    #[test]
    fn sibling_has_with_descendant_subject_marks_the_ancestor_climb() {
        // Spec: Selectors 4 §4.5 — when the sibling-relative subject can sit below the sibling
        // root, the anchor is a preceding sibling of an *ancestor* of the mutation, so target
        // collection must climb. This is the identified gap the flag records.
        for css in [
            "div:has(+ .x .y) { color: red; }",
            "div:has(~ .x .y) { color: red; }",
            "div:has(+ .x > .y) { color: red; }",
            "div:has(+ .x:empty) { color: red; }",
            "div:has(+ .x:focus-within) { color: red; }",
            "div:has(+ .x:target-within) { color: red; }",
            "div:has(+ .x:is(.y:empty)) { color: red; }",
            "div:has(+ .x:not(.y:is(:empty))) { color: red; }",
            "div:has(+ .x:nth-child(2 of .y:empty)) { color: red; }",
        ] {
            let analysis = analyze(css);
            assert!(
                analysis.sibling_relative_descends,
                "{css} must require the ancestor climb"
            );
            assert!(
                analysis.attribute_change.preceding_siblings,
                "{css} must set attribute_change.preceding_siblings"
            );
            assert!(
                analysis.structural_change.preceding_siblings,
                "{css} must set structural_change.preceding_siblings"
            );
            assert!(analysis.attribute_change.ancestors, "{css}");
        }

        // A single-compound subject without a subtree-dependent pseudo-class stays exact.
        for css in [
            "div:has(+ .x) { color: red; }",
            "div:has(+ .x:nth-child(2 of .y)) { color: red; }",
            "div:has(+ .x:is(.y, .z)) { color: red; }",
        ] {
            let analysis = analyze(css);
            assert!(
                !analysis.sibling_relative_descends,
                "{css} must not require the ancestor climb"
            );
        }
    }

    #[test]
    fn sibling_combinators_inside_has_set_following_siblings() {
        // Spec: Selectors 4 §14 — `.b + .c` inside the anchor's subtree means mutating `.b`
        // flips the anchor's match through `.c`, so forward sibling invalidation is required.
        let analysis = analyze("div:has(> .b + .c) { color: red; }");
        assert!(analysis.uses_sibling_combinators);
        assert!(analysis.attribute_change.following_siblings);
        assert!(analysis.attribute_change.ancestors);
        assert!(!analysis.attribute_change.preceding_siblings);
        assert!(!analysis.sibling_relative_descends);

        // A leading sibling combinator plus an inner sibling hop keeps both directions.
        let combined = analyze("div:has(+ .b ~ .c) { color: red; }");
        assert!(combined.attribute_change.preceding_siblings);
        assert!(combined.attribute_change.following_siblings);
        assert!(combined.attribute_change.ancestors);
        assert!(combined.sibling_relative_descends);
    }

    #[test]
    fn has_inside_functional_pseudo_classes_keeps_directions() {
        // Spec: Selectors 4 §4.2–§4.4, §13.3.1 — `:has()` nested in these arguments still
        // drives the same invalidation directions.
        for css in [
            ".a:is(:has(+ .b)) { color: red; }",
            ".a:where(:has(~ .b)) { color: red; }",
            ".a:not(:has(+ .b)) { color: red; }",
            "li:nth-child(2n of :has(+ .b)) { color: red; }",
        ] {
            let analysis = analyze(css);
            assert!(analysis.uses_has, "{css}");
            assert!(
                analysis.attribute_change.preceding_siblings,
                "{css} must set attribute_change.preceding_siblings"
            );
            assert!(
                analysis.structural_change.preceding_siblings,
                "{css} must set structural_change.preceding_siblings"
            );
            assert!(analysis.attribute_change.ancestors, "{css}");
        }

        for css in [
            ".a:is(:has(> .b)) { color: red; }",
            ".a:not(:has(.b .c)) { color: red; }",
        ] {
            let analysis = analyze(css);
            assert!(analysis.uses_has, "{css}");
            assert!(
                !analysis.attribute_change.preceding_siblings,
                "{css} must not add sibling directions"
            );
            assert!(analysis.attribute_change.ancestors, "{css}");
        }
    }

    #[test]
    fn has_in_scope_root_and_limit_sets_directions() {
        // Spec: CSS Cascade 6 §3.5 — scope roots and limits are selectors and participate in
        // invalidation the same way as rule selectors.
        let sheet = Stylesheet::parse("@scope (:has(+ .b)) to (:has(~ .c)) { p { color: red; } }");
        let analysis = analyze_stylesheet(&sheet);
        assert!(analysis.uses_has);
        assert!(analysis.attribute_change.preceding_siblings);
        assert!(analysis.structural_change.preceding_siblings);
    }

    #[test]
    fn programmatic_nested_has_is_analyzed_recursively() {
        // Spec: Selectors 4 §4.5 — `:has()` may not nest; the parser rejects it in authored
        // CSS. `:not()` is unforgiving, so the whole rule is dropped. The analysis still
        // recurses for programmatically constructed selector trees.
        for css in [
            ".a:has(.b:has(> .c)) { color: red; }",
            ".a:has(:not(.b:has(> .c))) { color: red; }",
        ] {
            assert!(
                Stylesheet::parse(css).style_rules.is_empty(),
                "{css} must be rejected as invalid nested :has()"
            );
        }
        // `:is()` is forgiving (Selectors 4 §4.2, §16.1): the invalid nested `:has()` argument
        // is dropped, leaving a rule that can never match rather than an invalid rule.
        let forgiving = analyze(".a:has(:is(.b:has(> .c))) { color: red; }");
        assert!(forgiving.uses_has);
        assert!(!forgiving.sibling_relative_descends);

        let nested =
            |inner: &str| -> Option<InvalidationAnalysis> {
                let mut outer = parse_selector_list_str(".a:has(.b)").ok()?;
                let inner = parse_selector_list_str(inner).ok()?;
                let inner_pseudo = inner.selectors[0].compounds[0].simples.iter().find_map(
                    |simple| match simple {
                        SimpleSelector::PseudoClass(PseudoClass::Has(relatives)) => {
                            Some(PseudoClass::Has(relatives.clone()))
                        }
                        _ => None,
                    },
                )?;
                let outer_has = outer.selectors[0].compounds[0]
                    .simples
                    .iter_mut()
                    .find_map(|simple| match simple {
                        SimpleSelector::PseudoClass(PseudoClass::Has(relatives)) => Some(relatives),
                        _ => None,
                    })?;
                outer_has[0].selector.compounds[0]
                    .simples
                    .push(SimpleSelector::PseudoClass(inner_pseudo));
                let mut analysis = InvalidationAnalysis::default();
                analyze_selector_list(&outer, &mut analysis);
                Some(analysis)
            };

        // `.b:has(+ .c)`: the inner anchor is reached from the mutated `.c` itself (single
        // sibling hop), so no ancestor climb is required; the upward direction covers `.a`.
        let analysis = nested(".c:has(+ .d)");
        assert!(analysis.is_some());
        if let Some(analysis) = analysis {
            assert!(analysis.uses_has);
            assert!(analysis.attribute_change.ancestors);
            assert!(analysis.attribute_change.preceding_siblings);
            assert!(!analysis.sibling_relative_descends);
        }

        // `.b:has(+ .c .d)`: the inner subject descends below the sibling root, so the walk
        // must climb ancestors to reach both anchors.
        let analysis = nested(".c:has(+ .d .e)");
        assert!(analysis.is_some());
        if let Some(analysis) = analysis {
            assert!(analysis.sibling_relative_descends);
        }
    }

    struct SiblingTree {
        root: TestElement,
        anchor: TestElement,
        x: TestElement,
        wrap: TestElement,
        y: TestElement,
        tail: TestElement,
    }

    fn sibling_tree() -> SiblingTree {
        // main
        // ├── div.anchor
        // ├── section.x
        // │    └── span.wrap
        // │         └── em.y
        // └── aside.tail
        let tree = Rc::new(TestTree::new());
        let root = tree.add("main", None);
        let anchor = tree.add("div", Some(root));
        let x = tree.add("section", Some(root));
        let wrap = tree.add("span", Some(x));
        let y = tree.add("em", Some(wrap));
        let tail = tree.add("aside", Some(root));
        tree.element(anchor).add_class("anchor");
        tree.element(x).add_class("x");
        tree.element(y).add_class("y");
        SiblingTree {
            root: tree.element(root),
            anchor: tree.element(anchor),
            x: tree.element(x),
            wrap: tree.element(wrap),
            y: tree.element(y),
            tail: tree.element(tail),
        }
    }

    #[test]
    fn attribute_targets_climb_ancestors_for_descendant_sibling_subjects() {
        let tree = sibling_tree();
        let analysis = analyze("div.anchor:has(+ .x .y) { color: red; }");
        assert!(analysis.sibling_relative_descends);

        // Mutating the deep `.y` can flip `.anchor`'s `:has(+ .x .y)` match. `.anchor` is a
        // preceding sibling of `.x`, an ancestor of `.y`, so only the ancestor-climbed walk
        // reaches it — the gap this lane fixes.
        let targets = analysis.attribute_targets(&tree.y);
        assert!(targets.contains(&tree.anchor), "anchor must be restyled");
        assert!(
            targets.contains(&tree.x),
            "sibling root is on the ancestor chain"
        );
        assert!(
            targets.contains(&tree.wrap),
            "wrapping ancestors are targets"
        );
        assert!(targets.contains(&tree.root), "root is an ancestor");
        assert!(targets.contains(&tree.y), "mutated element is a target");
        assert!(
            !targets.contains(&tree.tail),
            "later siblings are not affected by `+`"
        );

        // Exactly one entry per element even though `.y` is also inside the walked subtrees.
        let mut unique = targets.clone();
        unique.sort_by_key(TestElement::index);
        unique.dedup();
        assert_eq!(unique.len(), targets.len(), "targets must be deduplicated");
    }

    #[test]
    fn single_hop_sibling_has_does_not_climb_ancestors() {
        let tree = sibling_tree();
        let analysis = analyze("div.anchor:has(+ .x) { color: red; }");
        assert!(!analysis.sibling_relative_descends);

        // `.x` itself did not change, so mutating inside `.x` cannot flip the anchor.
        let targets = analysis.attribute_targets(&tree.y);
        assert!(!targets.contains(&tree.anchor));
        assert!(targets.contains(&tree.x));
        assert!(targets.contains(&tree.root));

        // Mutating `.x` itself does flip the anchor and is reached by the plain sibling walk.
        let targets = analysis.attribute_targets(&tree.x);
        assert!(targets.contains(&tree.anchor));
    }

    #[test]
    fn subsequent_sibling_has_targets_preceding_siblings_from_deep_mutations() {
        let tree = sibling_tree();
        let analysis = analyze("div.anchor:has(~ .x > .y) { color: red; }");
        assert!(analysis.sibling_relative_descends);
        let targets = analysis.attribute_targets(&tree.y);
        assert!(targets.contains(&tree.anchor));
    }

    #[test]
    fn structural_targets_climb_ancestors_when_a_child_list_changes() {
        // Removing `.y` from `.wrap` changes the `:has(+ .x .y)` match of `.anchor`; a
        // structural caller passes the parent whose child list changed (`.wrap`).
        let tree = sibling_tree();
        let analysis = analyze("div.anchor:has(+ .x .y) { color: red; }");
        let targets = analysis.structural_targets(&tree.wrap);
        assert!(targets.contains(&tree.anchor));
        assert!(targets.contains(&tree.root));
        assert!(!targets.contains(&tree.tail));

        // A parent whose own match changed stays reachable without a climb.
        let exact = analyze("div.anchor:has(+ .x) { color: red; }");
        let targets = exact.structural_targets(&tree.x);
        assert!(targets.contains(&tree.anchor));
    }

    #[test]
    fn attribute_targets_include_upward_has_ancestors() {
        let tree = Rc::new(TestTree::new());
        let root = tree.add("main", None);
        let anchor = tree.add("div", Some(root));
        let child = tree.add("span", Some(anchor));
        let other = tree.add("aside", Some(root));
        tree.element(anchor).add_class("a");
        tree.element(child).add_class("b");

        let analysis = analyze(".a:has(> .b) { color: red; }");
        assert!(!analysis.sibling_relative_descends);
        let targets = analysis.attribute_targets(&tree.element(child));
        assert!(targets.contains(&tree.element(anchor)));
        assert!(targets.contains(&tree.element(root)));
        assert!(!targets.contains(&tree.element(other)));
    }

    #[test]
    fn sibling_targets_are_own_match_candidates_for_subject_tracking() {
        // `.a + .b .c`: mutating `.a` flips `.b`'s own match, which in turn decides `.c`. The
        // walk returns the candidate `.b`; the restyle driver recascades `.b`'s subtree after
        // re-matching it (SPEC §10 subject tracking) instead of invalidating the document.
        let tree = Rc::new(TestTree::new());
        let root = tree.add("main", None);
        let a = tree.add("div", Some(root));
        let b = tree.add("section", Some(root));
        let c = tree.add("span", Some(b));
        tree.element(a).add_class("a");
        tree.element(b).add_class("b");
        tree.element(c).add_class("c");

        let analysis = analyze(".a + .b .c { color: red; }");
        let targets = analysis.attribute_targets(&tree.element(a));
        assert!(targets.contains(&tree.element(b)));
        assert!(!targets.contains(&tree.element(c)));
        assert!(
            !targets.contains(&tree.element(root)),
            "the root is not an ancestor of the mutated element"
        );
    }

    #[test]
    fn plain_sheet_targets_are_only_the_mutated_subtree() {
        let tree = sibling_tree();
        let analysis = analyze(".a .b { color: red; }");
        let targets = analysis.attribute_targets(&tree.y);
        assert_eq!(targets, vec![tree.y.clone()]);
    }

    #[test]
    fn invalidation_map_keys_classes_ids_attrs_states_siblings_and_has() {
        let sheet = Stylesheet::parse(
            ".card.active { color: red; }
             .theme .label { color: blue; }
             #hero { font-weight: bold; }
             [data-flag=\"1\"] { display: block; }
             a:hover { opacity: 0.5; }
             .trig + .next { margin: 1px; }
             .anchor:has(> .flag) { padding: 2px; }
             .sib-anchor:has(+ .x .y) { border-width: 1px; }
             .sib-anchor:has(+ :is(.b .c)) { border-top-width: 2px; }
             li:nth-child(2n of .item) { color: green; }
             @scope (.gate) to (.limit) { .scoped { color: purple; } }",
        );
        let map = InvalidationMap::build(&sheet);
        assert!(map.for_class("unused").is_none());
        let active = map.for_class("active");
        assert!(active.is_some_and(|set| set.invalidate_self && set.descendants.is_none()));
        let theme = map.for_class("theme");
        assert!(theme.is_some_and(|set| !set.invalidate_self
            && matches!(
                &set.descendants,
                DescendantSet::Filtered(keys) if keys == &[FilterKey::Class("label".to_owned())]
            )));
        assert!(map.for_id("hero").is_some_and(|set| set.invalidate_self));
        assert!(
            map.for_attribute("data-flag")
                .is_some_and(|set| set.invalidate_self)
        );
        assert!(
            map.for_state(StateKey::Hover)
                .is_some_and(|set| set.invalidate_self)
        );
        assert!(map.for_class("trig").is_some_and(|set| {
            set.sibling_next
                .as_deref()
                .is_some_and(|n| n.invalidate_self)
        }));
        assert!(map.for_class("flag").is_some_and(|set| {
            set.has_edges
                .iter()
                .any(|e| e.up == UpScope::Parent && e.prev_sibling == PrevSiblingScope::None)
        }));
        assert!(map.for_class("y").is_some_and(|set| {
            set.has_edges
                .iter()
                .any(|e| e.up == UpScope::Ancestors && e.prev_sibling == PrevSiblingScope::Prev)
        }));
        assert!(map.for_class("b").is_some_and(|set| {
            set.has_edges
                .iter()
                .any(|e| e.up == UpScope::Ancestors && e.prev_sibling == PrevSiblingScope::Prev)
        }));
        assert!(
            map.for_class("item")
                .is_some_and(|set| set.sibling_subsequent.is_some())
        );
        assert!(
            map.for_class("gate")
                .is_some_and(|set| set.descendants == DescendantSet::WholeSubtree)
        );
        assert!(
            map.for_class("limit")
                .is_some_and(|set| set.descendants == DescendantSet::WholeSubtree)
        );
        assert!(attr_pseudo_states("href").contains(&StateKey::Link));
        assert!(attr_pseudo_states("disabled").contains(&StateKey::Disabled));
        assert_eq!(attr_pseudo_states("data-random"), []);
    }
}
