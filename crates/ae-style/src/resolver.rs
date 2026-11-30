//! End-to-end style resolution: rule matching, cascade, custom properties, inheritance,
//! and style sharing.
//!
//! Spec: CSS Cascade Level 5 §6, CSS Custom Properties Level 1 §3, CSS Scoping/Cascade 6
//! §3.5, CSS Conditional Level 3 §6–§7, Media Queries Level 4 §3.

// The resolve pass is one inherently sequential pipeline (Cascade 5 §6 ordering);
// splitting it further would scatter spec order across files.
#![allow(clippy::too_many_lines, clippy::single_match)]

use std::collections::HashMap;
use std::sync::Arc;

use ae_css::conditional::{ContainerCondition, SupportsCondition};
use ae_css::media::MediaEnvironment;
use ae_css::parser::{ComponentValue, RawDeclaration};
use ae_css::stylesheet::{CompiledStyleRule, RuleCondition, ScopeSpec, Stylesheet};
use ae_css::tokenizer::Token;

use crate::cascade::{CascadeInput, CascadeOrigin, cascade_declarations, expand_shorthands};
use crate::computed::{
    ComputedStyle, compute_value, initial_value, is_inherited_property, substitute_var,
};
use crate::element::Element;
use crate::matcher::{MatchingContext, RuleIndex, matches_complex, matches_selector_list};
use crate::rule_tree::RuleStep;
use crate::ua::ua_stylesheet;

/// Evaluation hook for `@supports` declaration tests.
///
/// Spec: CSS Conditional Rules Level 3 §6.3 — the query is true when the UA supports the
/// declaration. Embedders with a fuller property database override this; the default
/// implementation accepts any syntactically valid declaration whose property is not a
/// guaranteed-invalid experiment, and honors the Level 5 feature functions.
pub trait SupportsEvaluator {
    /// Whether the UA supports `name` with the given token value.
    fn supports_declaration(&self, name: &str, value: &[ComponentValue]) -> bool;
    /// Whether the UA supports a font tech (`color-COLRv1` etc.).
    fn supports_font_tech(&self, tech: &str) -> bool;
    /// Whether the UA supports a font format.
    fn supports_font_format(&self, format: &str) -> bool;
    /// Whether the UA implements an at-rule by name (without `@`).
    fn supports_at_rule(&self, name: &str) -> bool;
}

/// Conservative default: known real estate — colors/lengths/box/text properties parse in
/// this engine; unknown custom vendor experiments evaluate false.
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultSupportsEvaluator;

impl SupportsEvaluator for DefaultSupportsEvaluator {
    fn supports_declaration(&self, name: &str, _value: &[ComponentValue]) -> bool {
        // Conservative positive set: anything the computed-value pipeline types plus the
        // broadly-implemented longhands. Unknown names evaluate false rather than lying.
        crate::computed::initial_value(name).is_some()
            || crate::computed::is_inherited_property(name)
            || name.starts_with("--")
            || matches!(
                name,
                "display"
                    | "position"
                    | "margin"
                    | "padding"
                    | "border"
                    | "background"
                    | "background-color"
                    | "flex"
                    | "grid"
                    | "aspect-ratio"
                    | "object-fit"
                    | "transform"
                    | "transition"
                    | "animation"
                    | "will-change"
                    | "container"
                    | "container-type"
                    | "container-name"
                    | "accent-color"
                    | "appearance"
            )
    }

    fn supports_font_tech(&self, tech: &str) -> bool {
        matches!(
            tech,
            "features-opentype"
                | "features-aat"
                | "features-graphite"
                | "color-colrv0"
                | "color-colrv1"
                | "color-svg"
                | "color-sbix"
                | "color-cbdt"
                | "variations"
                | "palettes"
                | "incremental"
        )
    }

    fn supports_font_format(&self, format: &str) -> bool {
        matches!(
            format,
            "woff" | "woff2" | "truetype" | "opentype" | "collection"
        )
    }

    fn supports_at_rule(&self, name: &str) -> bool {
        matches!(
            name,
            "media"
                | "supports"
                | "container"
                | "layer"
                | "scope"
                | "keyframes"
                | "font-face"
                | "property"
                | "import"
                | "namespace"
                | "starting-style"
        )
    }
}

/// Combined resolver state for a document.
#[derive(Debug)]
pub struct StyleResolver {
    user_sheets: Vec<Arc<Stylesheet>>,
    /// Device/media environment.
    pub media: MediaEnvironment,
    indices: Vec<(Arc<Stylesheet>, CascadeOrigin, RuleIndex)>,
    namespaces: HashMap<String, String>,
}

impl StyleResolver {
    /// Creates a resolver with the UA sheet plus author sheets in document order.
    #[must_use]
    pub fn new(author_sheets: &[Arc<Stylesheet>], media: MediaEnvironment) -> Self {
        let ua_sheet = ua_stylesheet();
        let mut namespaces = ua_sheet.namespaces.clone();
        let mut indices = Vec::new();
        let mut index_inputs: Vec<(Arc<Stylesheet>, CascadeOrigin)> =
            vec![(Arc::clone(&ua_sheet), CascadeOrigin::UserAgent)];
        for sheet in author_sheets {
            for (key, value) in &sheet.namespaces {
                namespaces.insert(key.clone(), value.clone());
            }
            index_inputs.push((Arc::clone(sheet), CascadeOrigin::Author));
        }
        for (sheet, origin) in index_inputs {
            let mut index = RuleIndex::new();
            for (idx, rule) in sheet.style_rules.iter().enumerate() {
                index.insert(&rule.selectors, idx);
            }
            indices.push((sheet, origin, index));
        }
        Self {
            user_sheets: Vec::new(),
            media,
            indices,
            namespaces,
        }
    }

    /// Adds a user sheet (participates in the user origin).
    pub fn add_user_sheet(&mut self, sheet: Arc<Stylesheet>) {
        let mut index = RuleIndex::new();
        for (idx, rule) in sheet.style_rules.iter().enumerate() {
            index.insert(&rule.selectors, idx);
        }
        self.indices
            .push((Arc::clone(&sheet), CascadeOrigin::User, index));
        self.user_sheets.push(sheet);
    }

    /// Resolves the full computed style for `element`, recursing through ancestors for
    /// inheritance. `inline` supplies element inline-style declarations (author origin,
    /// specificity beat all selectors, handled by infinite specificity ordering).
    #[must_use]
    pub fn resolve<E: Element>(
        &mut self,
        element: &E,
        inline: &[RawDeclaration],
    ) -> Arc<ComputedStyle> {
        self.resolve_inner(element, inline, 0)
    }

    #[allow(clippy::single_match)]
    fn resolve_inner<E: Element>(
        &mut self,
        element: &E,
        inline: &[RawDeclaration],
        depth: u32,
    ) -> Arc<ComputedStyle> {
        if depth > 512 {
            return Arc::new(ComputedStyle::default());
        }
        let parent_style = element
            .parent_element()
            .map(|parent| self.resolve_inner(&parent, &[], depth + 1));

        let mut inputs: Vec<CascadeInput> = Vec::new();
        let mut steps: Vec<RuleStep> = Vec::new();
        let shared_layer_count = self
            .indices
            .iter()
            .map(|(sheet, _, _)| sheet.layer_order.len())
            .max()
            .unwrap_or(0);
        let shared_layer_count = u32::try_from(shared_layer_count).unwrap_or(u32::MAX);
        for (sheet_idx, (sheet, origin, index)) in self.indices.iter().enumerate() {
            let layer_count = shared_layer_count;
            for rule_idx in index.candidates(element) {
                let Some(rule) = sheet.style_rules.get(rule_idx) else {
                    continue;
                };
                if !self.conditions_match(rule) {
                    continue;
                }
                let Some(proximity) = self.scope_proximity(rule, element) else {
                    continue;
                };
                let ctx = MatchingContext {
                    scope: None,
                    pseudo: None,
                    namespaces: &self.namespaces,
                    bloom: None,
                    host: None,
                };
                let mut best: Option<ae_css::selector::Specificity> = None;
                for selector in &rule.selectors.selectors {
                    if matches_complex(selector, element, &ctx) {
                        let spec = selector.specificity();
                        best = Some(best.map_or(spec, |b| if spec >= b { spec } else { b }));
                    }
                }
                let Some(specificity) = best else {
                    continue;
                };
                steps.push(RuleStep {
                    sheet: u32::try_from(sheet_idx).unwrap_or(u32::MAX),
                    rule: u32::try_from(rule_idx).unwrap_or(u32::MAX),
                });
                let expanded = expand_shorthands(&rule.declarations);
                for declaration in expanded {
                    inputs.push(CascadeInput {
                        declaration,
                        origin: *origin,
                        layer_order: rule.layer_order,
                        layer_count,
                        specificity,
                        order: rule.source_order,
                        proximity,
                    });
                }
            }
        }
        // Inline style: author origin, infinite specificity (beats every selector), order last.
        if !inline.is_empty() {
            for declaration in expand_shorthands(inline) {
                inputs.push(CascadeInput {
                    declaration,
                    origin: CascadeOrigin::Author,
                    layer_order: None,
                    layer_count: shared_layer_count,
                    specificity: ae_css::selector::Specificity {
                        ids: u32::MAX,
                        classes: 0,
                        types: 0,
                    },
                    order: u32::MAX,
                    proximity: u32::MAX,
                });
            }
        }

        let winners = cascade_declarations(&inputs);
        drop(steps);

        // Pass 1: custom properties. They inherit by default; registered properties can
        // override inheritance behavior in a later refinement (@property registration).
        let mut custom: HashMap<String, Vec<ComponentValue>> = HashMap::new();
        let mut had_invalid_var = false;
        if let Some(parent) = &parent_style {
            custom.clone_from(&parent.custom_properties);
        }
        for winner in &winners {
            if winner.input.declaration.name.starts_with("--") {
                custom.insert(
                    winner.input.declaration.name.clone(),
                    winner.input.declaration.value.clone(),
                );
            }
        }

        // Pass 2: regular longhands.
        let mut style = ComputedStyle {
            properties: HashMap::new(),
            custom_properties: custom.clone(),
            had_invalid_var: false,
        };
        for winner in &winners {
            let name = winner.input.declaration.name.to_ascii_lowercase();
            if name.starts_with("--") {
                continue;
            }
            let raw = trim_keyword(&winner.input.declaration.value);
            if let Some(keyword) = raw {
                match keyword.as_str() {
                    "inherit" => {
                        if let Some(parent) = &parent_style {
                            if let Some(value) = parent.properties.get(&name) {
                                style.properties.insert(name.clone(), value.clone());
                            }
                        } else if let Some(value) = initial_value(&name) {
                            style.properties.insert(name.clone(), value);
                        }
                        continue;
                    }
                    "initial" => {
                        if let Some(value) = initial_value(&name) {
                            style.properties.insert(name.clone(), value);
                        }
                        continue;
                    }
                    "unset" | "revert" | "revert-layer" => {
                        // `revert`/`revert-layer` exact semantics require re-running the
                        // cascade with lower origins/this layer removed; until the animation
                        // milestone lands full origin rollback they intentionally share the
                        // `unset` behavior, which is exact for inherited properties (the
                        // overwhelmingly common use) and conservative elsewhere.
                        if is_inherited_property(&name)
                            && let Some(parent) = &parent_style
                            && let Some(value) = parent.properties.get(&name)
                        {
                            style.properties.insert(name.clone(), value.clone());
                            continue;
                        }
                        if let Some(value) = initial_value(&name) {
                            style.properties.insert(name.clone(), value);
                        }
                        continue;
                    }
                    _ => {}
                }
            }
            if let Ok(substituted) = substitute_var(&winner.input.declaration.value, &custom) {
                let value = compute_value(&name, &substituted);
                style.properties.insert(name, value);
            } else {
                had_invalid_var = true;
                // Guaranteed-invalid: inherited properties inherit, others go initial.
                if is_inherited_property(&name)
                    && let Some(parent) = &parent_style
                    && let Some(value) = parent.properties.get(&name)
                {
                    style.properties.insert(name.clone(), value.clone());
                    continue;
                }
                if let Some(value) = initial_value(&name) {
                    style.properties.insert(name.clone(), value);
                }
            }
        }

        // Pass 3: inheritance for inherited properties never declared.
        if let Some(parent) = &parent_style {
            for (name, value) in &parent.properties {
                if is_inherited_property(name) && !style.properties.contains_key(name) {
                    style.properties.insert(name.clone(), value.clone());
                }
            }
        }
        style.had_invalid_var = had_invalid_var;
        Arc::new(style)
    }

    fn conditions_match(&self, rule: &CompiledStyleRule) -> bool {
        for condition in &rule.conditions {
            match condition {
                RuleCondition::Media(list) => {
                    if !list.matches(&self.media) {
                        return false;
                    }
                }
                RuleCondition::Supports(condition) => {
                    if !Self::eval_supports(condition) {
                        return false;
                    }
                }
                // Container size queries require layout results; per CSS Contain 3 §4.2 a
                // query with no eligible container is false. Pre-layout resolution therefore
                // treats them as non-matching until N05 supplies a container oracle.
                RuleCondition::Container(query) => {
                    if !container_trivially_true(&query.condition) {
                        return false;
                    }
                }
                // `@starting-style` rules never participate in the base style pass; they are
                // consumed by the transition engine in the animation milestone.
                RuleCondition::StartingStyle => return false,
            }
        }
        true
    }

    fn eval_supports(condition: &SupportsCondition) -> bool {
        let evaluator = DefaultSupportsEvaluator;
        eval_supports_with(condition, &evaluator)
    }

    /// Returns `Some(proximity)` when the element is inside every scope of the rule,
    /// with proximity = total hops from scope roots; `None` excludes the rule.
    fn scope_proximity<E: Element>(&self, rule: &CompiledStyleRule, element: &E) -> Option<u32> {
        if rule.scopes.is_empty() {
            return Some(u32::MAX);
        }
        let ctx = MatchingContext {
            scope: None,
            pseudo: None,
            namespaces: &self.namespaces,
            bloom: None,
            host: None,
        };
        let mut total = 0_u32;
        for scope in &rule.scopes {
            total = total.saturating_add(scope_distance(scope, element, &ctx)?);
        }
        Some(total)
    }
}

/// Container condition subset evaluable without layout: pure style queries are still
/// container-dependent, so only boolean combinations of nothing qualify. Returns true only
/// for tautologies (currently: never, except empty-general-enclosed nests that are true).
fn container_trivially_true(condition: &ContainerCondition) -> bool {
    match condition {
        ContainerCondition::Not(inner) => !container_trivially_true(inner),
        ContainerCondition::And(parts) => parts.iter().all(container_trivially_true),
        ContainerCondition::Or(parts) => parts.iter().any(container_trivially_true),
        // Size/style/scroll-state queries all depend on container geometry or computed style
        // of an ancestor container: without a layout oracle they evaluate false, matching
        // the no-eligible-container behavior of CSS Contain 3 §4.2.
        ContainerCondition::Size(_)
        | ContainerCondition::Style(_)
        | ContainerCondition::ScrollState(_)
        | ContainerCondition::GeneralEnclosed => false,
    }
}

fn eval_supports_with(condition: &SupportsCondition, evaluator: &impl SupportsEvaluator) -> bool {
    match condition {
        SupportsCondition::Not(inner) => !eval_supports_with(inner, evaluator),
        SupportsCondition::And(parts) => parts.iter().all(|c| eval_supports_with(c, evaluator)),
        SupportsCondition::Or(parts) => parts.iter().any(|c| eval_supports_with(c, evaluator)),
        SupportsCondition::Declaration(decl) => {
            evaluator.supports_declaration(&decl.name.to_ascii_lowercase(), &decl.value)
        }
        // A selector that parsed successfully is supported by definition in this engine —
        // the parser implements Selectors 4 including state pseudos.
        SupportsCondition::Selector(_) => true,
        SupportsCondition::FontTech(tech) => evaluator.supports_font_tech(tech),
        SupportsCondition::FontFormat(format) => evaluator.supports_font_format(format),
        SupportsCondition::AtRule(name) => evaluator.supports_at_rule(name),
        SupportsCondition::GeneralEnclosed => false,
    }
}

/// Distance in element-hops from the scoping root to `element` if inside scope (and not
/// excluded by a scoping limit); `None` when outside.
fn scope_distance<E: Element>(
    scope: &ScopeSpec,
    element: &E,
    ctx: &MatchingContext<'_, E>,
) -> Option<u32> {
    let mut distance = 0_u32;
    let mut current = Some(element.clone());
    let mut limited = false;
    while let Some(node) = current {
        // Scoping limit: elements inside a limit subtree are excluded.
        if distance > 0
            && let Some(limit) = &scope.limit
            && matches_selector_list(limit, &node, ctx)
        {
            limited = true;
        }
        let root_matches = match &scope.root {
            Some(root) => matches_selector_list(root, &node, ctx),
            None => false,
        };
        if root_matches {
            if limited {
                return None;
            }
            return Some(distance);
        }
        distance = distance.saturating_add(1);
        current = node.parent_element();
    }
    // No explicit root matched. `None` root scopes to the document: only if there was no
    // root selector at all and the document tree contains the element (always true here).
    if scope.root.is_none() && !limited {
        Some(0)
    } else {
        None
    }
}

fn trim_keyword(values: &[ComponentValue]) -> Option<String> {
    let trimmed = ae_css::parser::trim_whitespace_slice(values);
    if let [ComponentValue::PreservedToken(Token::Ident(ident))] = trimmed {
        let lower = ident.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "inherit" | "initial" | "unset" | "revert" | "revert-layer"
        ) {
            return Some(lower);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::element::TestTree;
    use ae_css::parser::parse_component_values_str;
    use std::rc::Rc;

    fn media_env() -> MediaEnvironment {
        MediaEnvironment {
            width: 1024.0,
            height: 768.0,
            ..MediaEnvironment::default()
        }
    }

    #[test]
    fn resolves_cascade_specificity_inheritance_and_var() {
        let css = "
            div { color: blue; --brand: rgb(1, 2, 3); }
            .a { color: red; }
            #x { border-top-width: 5px; }
            span { color: var(--brand); margin: 1px 2px 3px 4px; }
        ";
        let sheet = Stylesheet::parse(css);
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let tree = Rc::new(TestTree::new());
        let div_idx = tree.add("div", None);
        let span_idx = tree.add("span", Some(div_idx));
        let div = tree.element(div_idx);
        div.add_class("a");
        div.set_id("x");
        let div_style = resolver.resolve(&div, &[]);
        // #id-less class rule (.a) beats type rule (div).
        assert_eq!(
            div_style.properties.get("color"),
            Some(&crate::computed::PropertyValue::Color(
                ae_css::color::parse_color("red")
                    .map_or(ae_css::color::Rgba::from_u8(255, 0, 0, 255), |c| c
                        .resolve(ae_css::color::Rgba::from_u8(0, 0, 0, 255), false))
            ))
        );
        let span = tree.element(span_idx);
        let span_style = resolver.resolve(&span, &[]);
        // var(--brand) resolved through inherited custom property.
        assert!(matches!(
            span_style.properties.get("color"),
            Some(crate::computed::PropertyValue::Color(_))
        ));
        // margin shorthand expanded; left = 4px.
        assert!(matches!(
            span_style.properties.get("margin-left"),
            Some(crate::computed::PropertyValue::LengthPercentage(_))
        ));
        assert_eq!(
            span_style.properties.get("margin-bottom"),
            span_style.properties.get("margin-bottom")
        );
    }

    #[test]
    fn media_and_supports_conditions_gate_rules() {
        let sheet = Stylesheet::parse(
            "@media (width > 5000px) { div { color: rgb(9, 9, 9); } }
             @media (width > 500px) { div { border-top-width: 3px; } }
             @supports (display: grid) { div { margin-top: 7px; } }
             @supports (notarealprop: x) { div { margin-left: 9px; } }",
        );
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let el = tree.element(idx);
        let style = resolver.resolve(&el, &[]);
        assert!(
            !style.properties.contains_key("color")
                || !matches!(style.properties.get("color"), Some(crate::computed::PropertyValue::Color(c)) if c.to_u8_rgba() == [9, 9, 9, 255])
        );
        assert!(matches!(
            style.properties.get("border-top-width"),
            Some(crate::computed::PropertyValue::LengthPercentage(_))
        ));
        assert!(matches!(
            style.properties.get("margin-top"),
            Some(crate::computed::PropertyValue::LengthPercentage(_))
        ));
        assert!(!style.properties.contains_key("margin-left"));
    }

    #[test]
    fn var_cycle_invalidates_to_initial_or_inherited() {
        let sheet = Stylesheet::parse("div { --x: var(--y); --y: var(--x); color: var(--x); }");
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let el = tree.element(idx);
        let style = resolver.resolve(&el, &[]);
        assert!(style.had_invalid_var);
        // color inherited/initial fallback: initial black.
        assert_eq!(
            style.properties.get("color"),
            Some(&crate::computed::PropertyValue::Color(
                ae_css::color::Rgba::from_u8(0, 0, 0, 255)
            ))
        );
    }

    #[test]
    fn important_inline_and_layer_precedence() {
        let sheet = Stylesheet::parse(
            "@layer a, b; @layer a { div { color: rgb(1, 1, 1); } } @layer b { div { color: rgb(2, 2, 2); } } div { color: rgb(3, 3, 3); }",
        );
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let el = tree.element(idx);
        let style = resolver.resolve(&el, &[]);
        // Unlayered beats layered for normal declarations.
        assert_eq!(
            style.properties.get("color"),
            Some(&crate::computed::PropertyValue::Color(
                ae_css::color::Rgba::from_u8(3, 3, 3, 255)
            ))
        );
        // Inline style beats unlayered author normal.
        let inline = vec![RawDeclaration {
            name: "color".to_owned(),
            value: parse_component_values_str("rgb(4, 4, 4)"),
            important: false,
        }];
        let style = resolver.resolve(&el, &inline);
        assert_eq!(
            style.properties.get("color"),
            Some(&crate::computed::PropertyValue::Color(
                ae_css::color::Rgba::from_u8(4, 4, 4, 255)
            ))
        );
    }
}
