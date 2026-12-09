//! CSS Transitions Level 2 `@starting-style` rule model.
//!
//! An `@starting-style` rule supplies the values a transition starts from for elements that have
//! no before-change style (first render, `display: none` to rendered, or reinsertion into the
//! document). The rule has two syntactic forms with different content models:
//!
//! * At the top level it is a grouping rule whose block is a `<rule-list>` of style rules.
//! * Nested inside a style rule (CSS Nesting Level 1 §3 "nested group rules") its block is parsed
//!   as `<block-contents>`, so declarations apply to the nesting style rule's elements and nested
//!   style rules keep that nesting context.
//!
//! Name-defining at-rules (`@keyframes`, `@font-face`, `@layer`) are allowed inside
//! `@starting-style` and behave as if they were outside of it, so the stylesheet builder registers
//! them globally while still gating the style rules with [`RuleCondition::StartingStyle`].
//!
//! Spec: W3C CSS Transitions Module Level 2 §3.3 (defining before-change style: the
//! `@starting-style` rule) and §3.3.1 (`CSSStartingStyleRule`), W3C CSS Nesting Module Level 1 §3,
//! and W3C CSS Syntax Module Level 3 §5.4.1–§5.4.3 for rule- and declaration-list parsing.
//!
//! [`RuleCondition::StartingStyle`]: crate::stylesheet::RuleCondition::StartingStyle

use crate::parser::{ComponentValue, RawDeclaration, trim_whitespace_slice};
use crate::stylesheet::{CssRule, StyleRuleContent};

/// Syntactic position of an `@starting-style` rule within its stylesheet.
///
/// Spec: CSS Transitions Level 2 §3.3 — the top-level grouping form takes style rules; the nested
/// form inside a style rule takes a `<declaration-list>` plus nested rules per CSS Nesting Level 1
/// §3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartingStyleContext {
    /// Top-level grouping rule (`@starting-style { .a { opacity: 0; } }`).
    TopLevel,
    /// Nested group rule inside a style rule (`div { @starting-style { opacity: 0; } }`).
    Nested,
}

/// Reason an `@starting-style` at-rule was rejected.
///
/// Spec: CSS Transitions Level 2 §3.3 defines the rule as `@starting-style { <rule-list> }`: the
/// prelude is always empty and the block is mandatory. CSS Syntax Level 3 §5.4.2 gives an at-rule
/// with an invalid prelude or a missing block no meaning, so it is dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartingStyleParseError {
    /// A prelude followed the at-keyword; the grammar allows none.
    UnexpectedPrelude,
    /// The at-rule ended with `;` instead of a `{ … }` block.
    MissingBlock,
}

impl StartingStyleParseError {
    /// Spec-oriented diagnostic text for [`crate::stylesheet::StylesheetDiagnostic`].
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::UnexpectedPrelude => "@starting-style does not take a prelude; rule dropped",
            Self::MissingBlock => "@starting-style requires a block; rule dropped",
        }
    }
}

impl std::fmt::Display for StartingStyleParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for StartingStyleParseError {}

/// Parsed `@starting-style` rule.
///
/// Spec: CSS Transitions Level 2 §3.3.
#[derive(Debug, Clone, PartialEq)]
pub struct StartingStyleRule {
    /// Whether this is the top-level grouping form or the form nested in a style rule.
    pub context: StartingStyleContext,
    /// Child contents in source order: direct declarations (nested form) and child rules.
    ///
    /// The CSSOM view is `CSSStartingStyleRule.cssRules` (CSS Transitions Level 2 §3.3.1 extends
    /// `CSSGroupingRule`); declarations of the nested form correspond to the `CSSNestedDeclarations`
    /// rules that CSS Nesting Level 1 adds to CSSOM.
    pub contents: Vec<StyleRuleContent>,
}

impl StartingStyleRule {
    /// Creates a rule from an explicit context and source-ordered contents.
    #[must_use]
    pub fn new(context: StartingStyleContext, contents: Vec<StyleRuleContent>) -> Self {
        Self { context, contents }
    }

    /// Creates the top-level grouping form from a parsed rule list.
    #[must_use]
    pub fn top_level(rules: Vec<CssRule>) -> Self {
        Self {
            context: StartingStyleContext::TopLevel,
            contents: rules.into_iter().map(StyleRuleContent::Rule).collect(),
        }
    }

    /// Creates the nested form from source-ordered declarations and nested rules.
    #[must_use]
    pub fn nested(contents: Vec<StyleRuleContent>) -> Self {
        Self {
            context: StartingStyleContext::Nested,
            contents,
        }
    }

    /// Direct declarations of the block, in source order.
    ///
    /// This is always empty for the top-level form: a top-level block is a `<rule-list>` and
    /// declarations written there are invalid.
    pub fn declarations(&self) -> impl Iterator<Item = &RawDeclaration> + '_ {
        self.contents.iter().filter_map(|content| match content {
            StyleRuleContent::Declaration(declaration) => Some(declaration),
            StyleRuleContent::Rule(_) => None,
        })
    }

    /// Child rules of the block, in source order, skipping direct declarations.
    pub fn rules(&self) -> impl Iterator<Item = &CssRule> + '_ {
        self.contents.iter().filter_map(|content| match content {
            StyleRuleContent::Rule(rule) => Some(rule),
            StyleRuleContent::Declaration(_) => None,
        })
    }

    /// Returns the declaration that wins for `name` in this block.
    ///
    /// Spec: CSS Cascade Level 5 §4.2 — when a declaration block contains several declarations
    /// for one property, the last one wins. Custom properties (`--*`) are matched case-sensitively;
    /// standard properties are matched ASCII case-insensitively (CSS Syntax Level 3 §5.5).
    #[must_use]
    pub fn declaration(&self, name: &str) -> Option<&RawDeclaration> {
        self.declarations()
            .filter(|declaration| declaration_name_matches(&declaration.name, name))
            .last()
    }

    /// Whether the block contains neither declarations nor child rules.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.contents.is_empty()
    }
}

/// Validates the at-rule shape of `@starting-style`.
///
/// Spec: CSS Transitions Level 2 §3.3 — the grammar is `@starting-style { <rule-list> }` with no
/// prelude; nested uses keep the same empty prelude.
///
/// # Errors
/// Returns [`StartingStyleParseError`] when a prelude is present or the block is missing.
pub fn validate_starting_style(
    prelude: &[ComponentValue],
    has_block: bool,
) -> Result<(), StartingStyleParseError> {
    if !has_block {
        return Err(StartingStyleParseError::MissingBlock);
    }
    if trim_whitespace_slice(prelude).is_empty() {
        Ok(())
    } else {
        Err(StartingStyleParseError::UnexpectedPrelude)
    }
}

fn declaration_name_matches(declared: &str, queried: &str) -> bool {
    if declared.starts_with("--") {
        declared == queried
    } else {
        declared.eq_ignore_ascii_case(queried)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{parse_component_values_str, serialize_component_values};
    use crate::stylesheet::{LayerSegment, RuleCondition, StyleRule, Stylesheet};

    fn first_starting_style(rules: &[CssRule]) -> Option<&StartingStyleRule> {
        rules.iter().find_map(|rule| match rule {
            CssRule::StartingStyle(rule) => Some(rule),
            _ => None,
        })
    }

    fn declaration_text(declaration: &RawDeclaration) -> String {
        format!(
            "{}: {}",
            declaration.name,
            serialize_component_values(&declaration.value).trim()
        )
    }

    fn declaration_texts(rule: &StartingStyleRule) -> Vec<String> {
        rule.declarations().map(declaration_text).collect()
    }

    fn nested_starting_style(style: &StyleRule) -> Option<&StartingStyleRule> {
        style.contents.iter().find_map(|content| match content {
            StyleRuleContent::Rule(CssRule::StartingStyle(rule)) => Some(rule),
            _ => None,
        })
    }

    fn first_style_rule(sheet: &Stylesheet) -> Option<&StyleRule> {
        sheet.rules.iter().find_map(|rule| match rule {
            CssRule::Style(style) => Some(style),
            _ => None,
        })
    }

    fn conditions_of_starting_rule(sheet: &Stylesheet) -> Vec<Vec<RuleCondition>> {
        sheet
            .style_rules
            .iter()
            .filter(|rule| rule.conditions.contains(&RuleCondition::StartingStyle))
            .map(|rule| rule.conditions.clone())
            .collect()
    }

    #[test]
    fn at_rule_shape_requires_an_empty_prelude_and_a_block() {
        assert_eq!(validate_starting_style(&[], true), Ok(()));
        assert_eq!(
            validate_starting_style(&[], false),
            Err(StartingStyleParseError::MissingBlock)
        );
        assert_eq!(
            validate_starting_style(&parse_component_values_str("screen"), true),
            Err(StartingStyleParseError::UnexpectedPrelude)
        );
        // A whitespace-only prelude is still an empty prelude.
        assert_eq!(
            validate_starting_style(&parse_component_values_str("   "), true),
            Ok(())
        );
        assert_eq!(
            StartingStyleParseError::UnexpectedPrelude.message(),
            "@starting-style does not take a prelude; rule dropped"
        );
    }

    #[test]
    fn top_level_form_models_style_rules_and_gates_the_cascade() {
        let sheet = Stylesheet::parse("@starting-style { .card, .panel { opacity: 0; } }");
        let starting = first_starting_style(&sheet.rules);
        assert_eq!(
            starting.map(|rule| rule.context),
            Some(StartingStyleContext::TopLevel)
        );
        assert_eq!(starting.map(|rule| rule.contents.len()), Some(1));
        assert_eq!(starting.map(|rule| rule.rules().count()), Some(1));
        assert_eq!(starting.map(|rule| rule.declarations().count()), Some(0));
        assert_eq!(starting.map(StartingStyleRule::is_empty), Some(false));

        // The style rule is flattened into the cascade with the starting-style condition so the
        // resolver never applies it to the after-change style (CSS Transitions 2 §3.3).
        assert_eq!(sheet.style_rules.len(), 1);
        assert_eq!(
            sheet.style_rules[0].conditions,
            vec![RuleCondition::StartingStyle]
        );
        assert_eq!(sheet.style_rules[0].selectors.selectors.len(), 2);
        assert_eq!(sheet.style_rules[0].declarations.len(), 1);
        assert_eq!(sheet.diagnostics, Vec::new());
    }

    #[test]
    fn nested_form_models_declarations_on_the_nesting_rule() {
        let sheet = Stylesheet::parse(
            ".item { transition: opacity 1s; @starting-style { opacity: 0; color: red; } }",
        );
        let style = first_style_rule(&sheet);
        let nested = style.and_then(nested_starting_style);
        assert_eq!(
            nested.map(|rule| rule.context),
            Some(StartingStyleContext::Nested)
        );
        assert_eq!(
            nested.map(declaration_texts),
            Some(vec!["opacity: 0".to_owned(), "color: red".to_owned()])
        );
        assert_eq!(nested.map(|rule| rule.rules().count()), Some(0));

        // The outer rule keeps no condition; every nested-form declaration inherits the
        // nesting style rule's selector and the starting-style condition.
        assert_eq!(sheet.style_rules[0].conditions, Vec::new());
        let starting = conditions_of_starting_rule(&sheet);
        assert_eq!(starting.len(), 2);
        assert!(
            starting
                .iter()
                .all(|conditions| conditions == &vec![RuleCondition::StartingStyle])
        );
        assert!(
            sheet
                .style_rules
                .iter()
                .skip(1)
                .all(|rule| rule.selectors.selectors.len() == 1)
        );
    }

    #[test]
    fn nested_form_supports_interleaved_declarations_and_nested_rules() {
        let sheet =
            Stylesheet::parse(".item { @starting-style { opacity: 0; & .child { color: red; } } }");
        let nested = first_style_rule(&sheet).and_then(nested_starting_style);
        assert_eq!(
            nested.map(declaration_texts),
            Some(vec!["opacity: 0".to_owned()])
        );
        assert_eq!(nested.map(|rule| rule.rules().count()), Some(1));
        // Both the declaration and the nested relative rule are starting-style rules.
        assert_eq!(conditions_of_starting_rule(&sheet).len(), 2);
        assert_eq!(sheet.diagnostics, Vec::new());
    }

    #[test]
    fn nested_form_propagates_through_nested_conditional_rules() {
        let sheet = Stylesheet::parse(
            ".item { @media (width > 10px) { @starting-style { opacity: 0; } } }",
        );
        let style = first_style_rule(&sheet);
        let media = style.and_then(|style| {
            style.contents.iter().find_map(|content| match content {
                StyleRuleContent::Rule(CssRule::Media { rules, .. }) => Some(rules),
                _ => None,
            })
        });
        assert_eq!(
            media
                .and_then(|rules| first_starting_style(rules))
                .map(|rule| rule.context),
            Some(StartingStyleContext::Nested)
        );
        // CSS Nesting 1 §3: the nested group rule is flattened to the same selector with both
        // conditions in outermost-first order.
        let conditions = conditions_of_starting_rule(&sheet);
        assert_eq!(conditions.len(), 1);
        assert!(matches!(
            conditions[0].as_slice(),
            [RuleCondition::Media(_), RuleCondition::StartingStyle]
        ));
    }

    #[test]
    fn name_defining_at_rules_inside_starting_style_register_globally() {
        let sheet = Stylesheet::parse(
            "@starting-style { @keyframes spin { from { opacity: 0; } } \
             @font-face { font-family: X; src: url(x.woff2); } @layer base; \
             .card { opacity: 0; } }",
        );
        // CSS Transitions 2 §3.3: these behave as if they were outside @starting-style.
        assert!(sheet.keyframes.contains_key("spin"));
        assert_eq!(sheet.font_faces.len(), 1);
        assert_eq!(
            sheet
                .layer_order
                .iter()
                .filter(|entry| entry.path == vec![LayerSegment::Named("base".to_owned())])
                .count(),
            1
        );
        // The style rule itself remains gated behind the starting-style condition.
        assert_eq!(sheet.style_rules.len(), 1);
        assert_eq!(
            sheet.style_rules[0].conditions,
            vec![RuleCondition::StartingStyle]
        );
    }

    #[test]
    fn layer_path_is_preserved_for_starting_style_rules() {
        let sheet = Stylesheet::parse("@layer base { @starting-style { .card { opacity: 0; } } }");
        assert_eq!(sheet.style_rules.len(), 1);
        assert_eq!(
            sheet.style_rules[0].layer_path,
            vec![LayerSegment::Named("base".to_owned())]
        );
        assert_eq!(
            sheet.style_rules[0].conditions,
            vec![RuleCondition::StartingStyle]
        );
    }

    #[test]
    fn invalid_prelude_and_statement_forms_are_dropped_with_diagnostics() {
        let prelude = Stylesheet::parse("@starting-style screen { .card { opacity: 0; } }");
        assert_eq!(prelude.style_rules, Vec::new());
        assert!(first_starting_style(&prelude.rules).is_none());
        assert!(
            prelude
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("prelude"))
        );

        let statement = Stylesheet::parse("@starting-style; .card { opacity: 0; }");
        assert_eq!(statement.style_rules.len(), 1);
        assert!(first_starting_style(&statement.rules).is_none());
        assert!(
            statement
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("requires a block"))
        );
    }

    #[test]
    fn declarations_in_the_top_level_form_are_reported_not_applied() {
        let sheet = Stylesheet::parse("@starting-style { opacity: 0; .card { opacity: 1; } }");
        assert_eq!(
            first_starting_style(&sheet.rules).map(|rule| rule.contents.len()),
            Some(1)
        );
        assert_eq!(sheet.style_rules.len(), 1);
        assert_eq!(sheet.style_rules[0].selectors.selectors.len(), 1);
        assert!(
            sheet
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("only style rules"))
        );
    }

    #[test]
    fn empty_block_is_a_valid_no_op_rule() {
        let sheet = Stylesheet::parse("@starting-style { }");
        assert_eq!(
            first_starting_style(&sheet.rules).map(StartingStyleRule::is_empty),
            Some(true)
        );
        assert_eq!(sheet.style_rules, Vec::new());
        assert_eq!(sheet.diagnostics, Vec::new());
    }

    #[test]
    fn declaration_lookup_is_last_wins_and_case_sensitive_for_custom_properties() {
        let sheet = Stylesheet::parse(
            ".card { @starting-style { opacity: 0; OPACITY: 0.5; --x: 1; --X: 2; } }",
        );
        let nested = first_style_rule(&sheet).and_then(nested_starting_style);
        assert_eq!(
            nested
                .and_then(|rule| rule.declaration("opacity"))
                .map(declaration_text),
            Some("OPACITY: 0.5".to_owned())
        );
        assert_eq!(
            nested
                .and_then(|rule| rule.declaration("--x"))
                .map(declaration_text),
            Some("--x: 1".to_owned())
        );
        assert_eq!(
            nested
                .and_then(|rule| rule.declaration("--X"))
                .map(declaration_text),
            Some("--X: 2".to_owned())
        );
        assert!(nested.and_then(|rule| rule.declaration("color")).is_none());
    }
}
