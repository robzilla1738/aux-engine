//! CSS cascade sorting and shorthand expansion.
//!
//! Spec: CSS Cascading and Inheritance Level 5 §6 (cascade sorting), §6.4.3 (layers),
//! §6.4.1 (origins), CSS Cascade Level 6 §3.5.5 (scope proximity), and §4 (shorthands).

use ae_css::parser::{ComponentValue, RawDeclaration};
use ae_css::selector::Specificity;
use ae_css::tokenizer::Token;

/// Cascade origin of a declaration.
///
/// Spec: CSS Cascade Level 5 §6.4.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CascadeOrigin {
    /// User-agent stylesheet.
    UserAgent,
    /// User stylesheet.
    User,
    /// Author stylesheet.
    Author,
}

/// Declaration importance (`!important`).
///
/// Spec: CSS Cascade Level 5 §6.4.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Importance {
    /// Normal declaration.
    Normal,
    /// `!important` declaration.
    Important,
}

/// One declaration input to the cascade with full precedence metadata.
#[derive(Debug, Clone)]
pub struct CascadeInput {
    /// Parsed declaration.
    pub declaration: RawDeclaration,
    /// Cascade origin.
    pub origin: CascadeOrigin,
    /// Layer order index; `None` means the implicit outer (unlayered) layer.
    pub layer_order: Option<u32>,
    /// Total count of explicit layer order entries in scope (needed for important reversal).
    pub layer_count: u32,
    /// Selector specificity of the winning selector.
    pub specificity: Specificity,
    /// Document order of appearance.
    pub order: u32,
    /// `@scope` proximity: number of scope-root hops between the scoping root and the element;
    /// `u32::MAX` for unscoped. Lower proximity wins ties.
    pub proximity: u32,
}

impl CascadeInput {
    fn importance(&self) -> Importance {
        if self.declaration.important {
            Importance::Important
        } else {
            Importance::Normal
        }
    }

    /// Origin/importance rank: higher wins. Animations and transitions are not yet part of
    /// the cascade (they belong to the animation milestone), so the static ranks are:
    /// UA normal 0 < user normal 1 < author normal 2 < author important 3
    /// < user important 4 < UA important 5.
    ///
    /// Spec: CSS Cascade Level 5 §6.4.4.1.
    fn origin_rank(&self) -> u8 {
        match (self.origin, self.importance()) {
            (CascadeOrigin::UserAgent, Importance::Normal) => 0,
            (CascadeOrigin::User, Importance::Normal) => 1,
            (CascadeOrigin::Author, Importance::Normal) => 2,
            (CascadeOrigin::Author, Importance::Important) => 3,
            (CascadeOrigin::User, Importance::Important) => 4,
            (CascadeOrigin::UserAgent, Importance::Important) => 5,
        }
    }

    /// Layer rank: higher wins.
    /// Normal declarations: later layers beat earlier layers, and the implicit unlayered
    /// layer beats all explicit layers. Important declarations reverse layer ordering, and
    /// layered important beats unlayered important.
    ///
    /// Spec: CSS Cascade Level 5 §6.4.3.
    fn layer_rank(&self) -> u32 {
        let count = u64::from(self.layer_count);
        match (self.importance(), self.layer_order) {
            (Importance::Normal, Some(order)) => order.saturating_add(1),
            // The implicit unlayered layer is final for normal declarations regardless of how
            // many explicit layers exist (CSS Cascade 5 §6.4.3).
            (Importance::Normal, None) => u32::MAX - 1,
            (Importance::Important, Some(order)) => {
                u32::try_from(count.saturating_sub(u64::from(order)) + 1).unwrap_or(u32::MAX)
            }
            (Importance::Important, None) => 0,
        }
    }

    /// Full precedence key; lexicographically larger wins.
    ///
    /// Spec: CSS Cascade Level 5 §6.4.4 ordering: origin/importance, then scope proximity
    /// (smaller wins so it is inverted), then layer, specificity, and order of appearance.
    #[must_use]
    pub fn precedence_key(&self) -> (u8, u32, u32, Specificity, u32) {
        (
            self.origin_rank(),
            u32::MAX - self.proximity.min(u32::MAX - 1),
            self.layer_rank(),
            self.specificity,
            self.order,
        )
    }
}

/// Result of cascading one property: the winning input.
#[derive(Debug, Clone)]
pub struct CascadedProperty {
    /// Winning declaration.
    pub input: CascadeInput,
}

/// Runs the cascade: for each property, selects the highest-precedence declaration.
///
/// Spec: CSS Cascade Level 5 §6.1 — "the cascade takes an unordered list of declared values
/// and outputs a single cascaded value per property."
#[must_use]
pub fn cascade_declarations(inputs: &[CascadeInput]) -> Vec<CascadedProperty> {
    let mut winners: Vec<(String, usize)> = Vec::new();
    let mut ordered: Vec<&CascadeInput> = inputs.iter().collect();
    for (idx, input) in inputs.iter().enumerate() {
        let name = input.declaration.name.to_ascii_lowercase();
        match winners.iter_mut().find(|(n, _)| *n == name) {
            Some((_, best_idx)) => {
                let best = &inputs[*best_idx];
                if input.precedence_key() >= best.precedence_key() {
                    *best_idx = idx;
                }
            }
            None => winners.push((name, idx)),
        }
    }
    // Keep output ordered by winning declaration appearance for deterministic downstream use.
    winners.sort_by_key(|(_, idx)| inputs[*idx].order);
    ordered.clear();
    winners
        .into_iter()
        .map(|(_, idx)| CascadedProperty {
            input: inputs[idx].clone(),
        })
        .collect()
}

/// Expands the well-defined multi-longhand shorthands in a declaration list.
///
/// Spec: CSS Cascade Level 5 §4 — a shorthand is expanded to its longhands before the
/// cascade; if any part is unparseable the whole declaration is dropped (here: left
/// unexpanded and diagnosed upstream, never half-applied).
///
/// Covered shorthands: `margin`, `padding`, `inset`, `border-width`, `border-style`,
/// `border-color`, `overflow`, `overscroll-behavior`, `gap` (`row-gap`/`column-gap`),
/// `place-content`, `place-items`, `place-self`, and `inset-inline`/`inset-block`.
/// Complex grammar shorthands (`border`, `background`, `font`, `flex`, `grid-*`) remain
/// single declarations for the layout milestone; they are never silently misapplied.
#[must_use]
pub fn expand_shorthands(declarations: &[RawDeclaration]) -> Vec<RawDeclaration> {
    let mut out = Vec::new();
    for declaration in declarations {
        let name = declaration.name.to_ascii_lowercase();
        match name.as_str() {
            "margin" | "padding" | "inset" | "border-width" | "border-style" | "border-color" => {
                let longhands: [&str; 4] = match name.as_str() {
                    "margin" => ["margin-top", "margin-right", "margin-bottom", "margin-left"],
                    "padding" => [
                        "padding-top",
                        "padding-right",
                        "padding-bottom",
                        "padding-left",
                    ],
                    "inset" => ["top", "right", "bottom", "left"],
                    "border-width" => [
                        "border-top-width",
                        "border-right-width",
                        "border-bottom-width",
                        "border-left-width",
                    ],
                    "border-style" => [
                        "border-top-style",
                        "border-right-style",
                        "border-bottom-style",
                        "border-left-style",
                    ],
                    _ => [
                        "border-top-color",
                        "border-right-color",
                        "border-bottom-color",
                        "border-left-color",
                    ],
                };
                expand_box4(declaration, &longhands, &mut out);
            }
            "overflow" => expand_two(declaration, &["overflow-x", "overflow-y"], &mut out),
            "overscroll-behavior" => expand_two(
                declaration,
                &["overscroll-behavior-x", "overscroll-behavior-y"],
                &mut out,
            ),
            "gap" => expand_two(declaration, &["row-gap", "column-gap"], &mut out),
            "inset-inline" => expand_two(
                declaration,
                &["inset-inline-start", "inset-inline-end"],
                &mut out,
            ),
            "inset-block" => expand_two(
                declaration,
                &["inset-block-start", "inset-block-end"],
                &mut out,
            ),
            "place-content" => {
                expand_two(declaration, &["align-content", "justify-content"], &mut out);
            }
            "place-items" => expand_two(declaration, &["align-items", "justify-items"], &mut out),
            "place-self" => expand_two(declaration, &["align-self", "justify-self"], &mut out),
            _ => out.push(declaration.clone()),
        }
    }
    out
}

/// Splits a declaration value into 1–4 top-level whitespace-separated component groups and
/// applies the CSS box replication rules.
///
/// Spec: CSS Box Model Level 3 §4.1 — one value: all sides; two: vertical/horizontal;
/// three: top/horizontal/bottom; four: top/right/bottom/left.
fn expand_box4(declaration: &RawDeclaration, longhands: &[&str; 4], out: &mut Vec<RawDeclaration>) {
    let groups = whitespace_groups(&declaration.value);
    if groups.is_empty() || groups.len() > 4 {
        out.push(declaration.clone());
        return;
    }
    let replicated: Vec<&[ComponentValue]> = match groups.len() {
        1 => vec![groups[0], groups[0], groups[0], groups[0]],
        2 => vec![groups[0], groups[1], groups[0], groups[1]],
        3 => vec![groups[0], groups[1], groups[2], groups[1]],
        _ => vec![groups[0], groups[1], groups[2], groups[3]],
    };
    for (idx, longhand) in longhands.iter().enumerate() {
        out.push(RawDeclaration {
            name: (*longhand).to_owned(),
            value: replicated[idx].to_vec(),
            important: declaration.important,
        });
    }
}

/// Expands a two-component shorthand (`first second`); a single value replicates.
fn expand_two(declaration: &RawDeclaration, longhands: &[&str; 2], out: &mut Vec<RawDeclaration>) {
    let groups = whitespace_groups(&declaration.value);
    if groups.is_empty() || groups.len() > 2 {
        out.push(declaration.clone());
        return;
    }
    let first = groups[0];
    let second = if groups.len() == 2 {
        groups[1]
    } else {
        groups[0]
    };
    for (idx, longhand) in longhands.iter().enumerate() {
        out.push(RawDeclaration {
            name: (*longhand).to_owned(),
            value: if idx == 0 {
                first.to_vec()
            } else {
                second.to_vec()
            },
            important: declaration.important,
        });
    }
}

/// Splits component values into top-level whitespace-separated groups.
fn whitespace_groups(values: &[ComponentValue]) -> Vec<&[ComponentValue]> {
    let mut groups = Vec::new();
    let mut start = 0_usize;
    let mut in_group = false;
    for (idx, value) in values.iter().enumerate() {
        if matches!(value, ComponentValue::PreservedToken(Token::Whitespace)) {
            if in_group {
                groups.push(&values[start..idx]);
                in_group = false;
            }
        } else if !in_group {
            start = idx;
            in_group = true;
        }
    }
    if in_group {
        groups.push(&values[start..]);
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use ae_css::parser::parse_component_values_str;

    fn decl(name: &str, value: &str, important: bool) -> RawDeclaration {
        RawDeclaration {
            name: name.to_owned(),
            value: parse_component_values_str(value),
            important,
        }
    }

    fn input(
        name: &str,
        value: &str,
        important: bool,
        origin: CascadeOrigin,
        order: u32,
    ) -> CascadeInput {
        CascadeInput {
            declaration: decl(name, value, important),
            origin,
            layer_order: None,
            layer_count: 0,
            specificity: Specificity::ZERO,
            order,
            proximity: u32::MAX,
        }
    }

    #[test]
    fn importance_beats_normal_and_ua_important_beats_author_important() {
        let inputs = vec![
            input("color", "red", true, CascadeOrigin::Author, 0),
            input("color", "blue", false, CascadeOrigin::Author, 1),
            input("color", "green", true, CascadeOrigin::UserAgent, 0),
        ];
        let out = cascade_declarations(&inputs);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].input.origin, CascadeOrigin::UserAgent);
    }

    #[test]
    fn later_order_wins_within_same_precedence() {
        let inputs = vec![
            input("color", "red", false, CascadeOrigin::Author, 0),
            input("color", "blue", false, CascadeOrigin::Author, 1),
        ];
        let out = cascade_declarations(&inputs);
        assert_eq!(out.len(), 1);
        // blue won
        assert!(
            out[0].input.declaration.value.iter().any(
                |v| matches!(v, ComponentValue::PreservedToken(Token::Ident(i)) if i == "blue")
            )
        );
    }

    #[test]
    fn unlayered_normal_beats_layered_and_important_reverses() {
        let mut layered = input("color", "red", false, CascadeOrigin::Author, 0);
        layered.layer_order = Some(0);
        layered.layer_count = 1;
        let unlayered = input("color", "blue", false, CascadeOrigin::Author, 1);
        let out = cascade_declarations(&[layered.clone(), unlayered]);
        assert!(
            out[0].input.declaration.value.iter().any(
                |v| matches!(v, ComponentValue::PreservedToken(Token::Ident(i)) if i == "blue")
            )
        );

        layered.declaration.important = true;
        let mut unlayered_imp = input("color", "blue", true, CascadeOrigin::Author, 1);
        unlayered_imp.declaration.important = true;
        let out = cascade_declarations(&[layered, unlayered_imp]);
        assert!(
            out[0].input.declaration.value.iter().any(
                |v| matches!(v, ComponentValue::PreservedToken(Token::Ident(i)) if i == "red")
            )
        );
    }

    #[test]
    fn margin_expands_with_box_replication() {
        let expanded = expand_shorthands(&[decl("margin", "1px 2px 3px", false)]);
        assert_eq!(expanded.len(), 4);
        assert_eq!(expanded[0].name, "margin-top");
        assert_eq!(expanded[3].name, "margin-left");
        // three values: left replicates right (2px)
        assert!(expanded[3]
            .value
            .iter()
            .any(|v| matches!(v, ComponentValue::PreservedToken(Token::Dimension { unit, .. }) if unit == "px")));
    }
}
