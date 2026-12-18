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

use ae_css::selector::{
    Combinator, ComplexSelector, CompoundSelector, PseudoClass, RelativeSelector, SelectorList,
    SimpleSelector,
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
}
