//! Dependency analysis for precise style invalidation on DOM mutation.
//!
//! Spec: W3C Selectors Level 4 §4.5 (`:has` upward invalidation), §14 (sibling combinators),
//! §13 (tree-structural pseudo-classes). The analysis is exact about *direction*: a change
//! can only affect elements related to the mutated element through combinators/pseudo-classes
//! present in some rule. It is conservative about *attributes*: any class/attr/state mutation
//! invalidates along the directions present, since per-attribute exactness is a performance
//! refinement, not a correctness input.

// The direction set is a small bitfield-like record; independent named bools document
// Selectors 4 invalidation directions better than packed bits.
#![allow(clippy::struct_excessive_bools)]

use ae_css::selector::{Combinator, ComplexSelector, PseudoClass, SelectorList, SimpleSelector};
use ae_css::stylesheet::Stylesheet;

/// Direction set describing which elements may need restyling when one element mutates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct InvalidationKind {
    /// The element itself and its descendants (always true for correctness; tracked for clarity).
    pub self_and_descendants: bool,
    /// Following siblings and their subtrees (`~` / `+` combinators, structural pseudo-classes).
    pub following_siblings: bool,
    /// Ancestors and their subtrees (`:has()` upward evaluation).
    pub ancestors: bool,
    /// Preceding siblings (rare reverse selectors via `:has(~ ...)`).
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
        }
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
///   of the mutated element need restyle (they are potential anchors).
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
    if analysis.uses_sibling_combinators || analysis.uses_structural_pseudos {
        analysis.attribute_change.following_siblings = true;
        analysis.structural_change.following_siblings = true;
    }
    if analysis.uses_has {
        analysis.attribute_change.ancestors = true;
        analysis.structural_change.ancestors = true;
    }
    analysis
}

fn analyze_selector_list(list: &SelectorList, analysis: &mut InvalidationAnalysis) {
    for selector in &list.selectors {
        analyze_complex(selector, analysis);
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
        PseudoClass::Has(relatives) => {
            analysis.uses_has = true;
            for relative in relatives {
                if matches!(
                    relative.combinator,
                    Combinator::NextSibling | Combinator::SubsequentSibling
                ) {
                    // `:has(+ x)` anchors match before the mutated sibling.
                    analysis.attribute_change.preceding_siblings = true;
                    analysis.structural_change.preceding_siblings = true;
                }
                analyze_complex(&relative.selector, analysis);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
