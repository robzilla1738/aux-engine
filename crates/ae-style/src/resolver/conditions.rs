use super::DefaultSupportsEvaluator;
use super::RegisteredProperty;
use super::SupportsEvaluator;
use ae_css::conditional::ContainerCondition;
use ae_css::conditional::SupportsCondition;
use ae_css::media::MediaEnvironment;
use ae_css::parser::ComponentValue;
use ae_css::parser::parse_declaration_list;
use ae_css::stylesheet::RuleCondition;
use ae_css::tokenizer::Token;
use std::collections::HashMap;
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
            if decl.name.starts_with("--") {
                decl.name.len() > 2
            } else {
                evaluator.supports_declaration(&decl.name.to_ascii_lowercase(), &decl.value)
            }
        }
        SupportsCondition::Selector(list) => {
            // CSS Conditional 5 §2.2: true only when every feature used by the selector is
            // actually implemented — parsing alone must not overstate support.
            crate::matcher::selector_list_is_supported(list)
        }
        SupportsCondition::FontTech(tech) => evaluator.supports_font_tech(tech),
        SupportsCondition::FontFormat(format) => evaluator.supports_font_format(format),
        SupportsCondition::AtRule(name) => evaluator.supports_at_rule(name),
        SupportsCondition::GeneralEnclosed => false,
    }
}

/// Evaluates `CSS.supports(conditionText)` against [`DefaultSupportsEvaluator`].
///
/// Spec: CSS Conditional Rules Level 3 §7.1 (`CSS.supports(conditionText)`).
#[must_use]
pub fn supports_condition_text(condition_text: &str) -> bool {
    let tokens = ae_css::parser::parse_component_values_str(condition_text);
    if let Ok(condition) = ae_css::conditional::parse_supports_condition(&tokens) {
        return eval_supports_with(&condition, &DefaultSupportsEvaluator);
    }
    // CSS Conditional Rules Level 3 §7.1: single-argument `CSS.supports(conditionText)`
    // also accepts an unparenthesized declaration (`property: value`) by wrapping in `(...)`.
    let wrapped = [ComponentValue::SimpleBlock {
        kind: ae_css::parser::BlockKind::Paren,
        value: tokens,
    }];
    ae_css::conditional::parse_supports_condition(&wrapped)
        .is_ok_and(|condition| eval_supports_with(&condition, &DefaultSupportsEvaluator))
}

/// Evaluates `CSS.supports(property, value)` against [`DefaultSupportsEvaluator`].
///
/// Spec: CSS Conditional Rules Level 3 §7.1 (`CSS.supports(property, value)`).
#[must_use]
pub fn supports_declaration_text(property: &str, value_text: &str) -> bool {
    let prop_tokens = ae_css::parser::parse_component_values_str(property);
    let [ComponentValue::PreservedToken(Token::Ident(ident))] = prop_tokens.as_slice() else {
        return false;
    };
    let source = format!("{ident}: {value_text}");
    let parsed = parse_declaration_list(&source);
    if parsed.len() != 1 {
        return false;
    }
    let decl = &parsed[0];
    if ident.starts_with("--") {
        ident.len() > 2 && decl.name == *ident
    } else {
        let lower = ident.to_ascii_lowercase();
        decl.name.eq_ignore_ascii_case(&lower)
            && DefaultSupportsEvaluator.supports_declaration(&lower, &decl.value)
    }
}

/// Whether a list of rule conditions matches with no layout oracle.
///
/// `@container` is false here. Element rule application reads the query container layout
/// recorded on an ancestor. `@property` registration still uses this check, so a container
/// query does not register a custom property. Layer order uses [`document_conditions_active`].
pub(super) fn conditions_active(conditions: &[RuleCondition], media: &MediaEnvironment) -> bool {
    for condition in conditions {
        match condition {
            RuleCondition::Media(list) => {
                if !list.matches(media) {
                    return false;
                }
            }
            RuleCondition::Supports(condition) => {
                let evaluator = DefaultSupportsEvaluator;
                if !eval_supports_with(condition, &evaluator) {
                    return false;
                }
            }
            RuleCondition::Container(query) => {
                if !container_trivially_true(&query.condition) {
                    return false;
                }
            }
            RuleCondition::StartingStyle => return false,
        }
    }
    true
}

/// Conditions that establish document-wide layer order.
///
/// Spec: CSS Cascade Level 5 §6.4.3 — `@media` and `@supports` are document-wide. A first
/// `@layer` inside `@container` still claims its position when the query matches no element.
/// `@starting-style` is not a document-wide condition.
pub(super) fn document_conditions_active(
    conditions: &[RuleCondition],
    media: &MediaEnvironment,
) -> bool {
    for condition in conditions {
        match condition {
            RuleCondition::Media(list) => {
                if !list.matches(media) {
                    return false;
                }
            }
            RuleCondition::Supports(condition) => {
                let evaluator = DefaultSupportsEvaluator;
                if !eval_supports_with(condition, &evaluator) {
                    return false;
                }
            }
            RuleCondition::Container(_) => {}
            RuleCondition::StartingStyle => return false,
        }
    }
    true
}

/// Derives the effective custom-property registration from a parsed `@property` rule
/// (CSS Properties & Values API 1 §2.3). Non-universal syntax (`syntax != "*"`) requires a
/// valid `initial-value` matching the syntax; invalid `@property` rules are ignored.
pub(super) fn registered_property(
    rule: &ae_css::stylesheet::PropertyRule,
) -> Option<RegisteredProperty> {
    let syntax = rule.syntax.trim();
    // Spec: CSS Properties and Values API Level 1 §5.4 — an unparsable syntax string makes
    // the whole registration invalid, even when the initial value would match one branch.
    if !registered_syntax_is_supported(syntax) {
        return None;
    }
    if syntax == "*" {
        return Some(RegisteredProperty {
            syntax: rule.syntax.clone(),
            inherits: rule.inherits,
            initial_value: rule.initial_value.clone(),
        });
    }
    let initial = rule
        .initial_value
        .as_ref()
        .filter(|tokens| validate_registered_syntax(syntax, tokens))?;
    Some(RegisteredProperty {
        syntax: rule.syntax.clone(),
        inherits: rule.inherits,
        initial_value: Some(canonicalize_registered_tokens(syntax, initial)),
    })
}

/// Canonicalizes a validated registered custom-property value at computed-value time.
///
/// Spec: CSS Properties and Values API Level 1 §2.4 & CSS Values 4 §5 — a
/// registered `<length>` or `<length-percentage>` value whose unitless `0`
/// matched as a length computes to `0px`, so substituting it into `calc()`
/// (for example `calc(8px + var(--offset) / 4)`) preserves length typing.
#[allow(clippy::float_cmp)]
pub(super) fn canonicalize_registered_tokens(
    syntax: &str,
    tokens: &[ComponentValue],
) -> Vec<ComponentValue> {
    let syntax = syntax.trim();
    if syntax == "*" {
        return tokens.to_vec();
    }
    let trimmed = ae_css::parser::trim_whitespace_slice(tokens);
    let Some(branch) = syntax
        .split('|')
        .map(str::trim)
        .find(|branch| syntax_branch_matches(branch, trimmed))
    else {
        return tokens.to_vec();
    };
    let Some((core, multiplier)) = split_syntax_branch(branch) else {
        return tokens.to_vec();
    };
    let is_length = matches!(data_type_name(core), Some("length" | "length-percentage"));
    if !is_length {
        return tokens.to_vec();
    }
    let zero_px = || {
        ComponentValue::PreservedToken(Token::Dimension {
            value: 0.0,
            int_value: Some(0),
            has_sign: false,
            unit: "px".to_owned(),
        })
    };
    let is_unitless_zero = |slice: &[ComponentValue]| {
        matches!(
            slice,
            [ComponentValue::PreservedToken(Token::Number { value, .. })] if *value == 0.0
        )
    };
    match multiplier {
        SyntaxMultiplier::Single => {
            if is_unitless_zero(trimmed) {
                vec![zero_px()]
            } else {
                tokens.to_vec()
            }
        }
        SyntaxMultiplier::Space => {
            let groups = crate::cascade::whitespace_groups(trimmed);
            let mut out = Vec::with_capacity(trimmed.len());
            for (idx, group) in groups.iter().enumerate() {
                if idx > 0 {
                    out.push(ComponentValue::PreservedToken(Token::Whitespace));
                }
                if is_unitless_zero(group) {
                    out.push(zero_px());
                } else {
                    out.extend(group.iter().cloned());
                }
            }
            out
        }
        SyntaxMultiplier::Comma => {
            let parts = ae_css::parser::split_top_level_commas(trimmed);
            let mut out = Vec::with_capacity(trimmed.len());
            for (idx, part) in parts.iter().enumerate() {
                if idx > 0 {
                    out.push(ComponentValue::PreservedToken(Token::Comma));
                }
                let part = ae_css::parser::trim_whitespace_slice(part);
                if is_unitless_zero(part) {
                    out.push(zero_px());
                } else {
                    out.extend(part.iter().cloned());
                }
            }
            out
        }
    }
}

/// Whether `syntax` is a universal definition or a list of supported components.
///
/// Spec: CSS Properties and Values API Level 1 §5.1–§5.4. Bracketed numeric ranges are
/// CSS value-definition notation, not `@property` syntax, so they fail here. `*` cannot
/// be combined or multiplied. `<image>`, `<transform-function>`, and `<transform-list>`
/// are unsupported until those values can be parsed, so a registration using them is invalid.
fn registered_syntax_is_supported(syntax: &str) -> bool {
    let syntax = syntax.trim();
    if syntax.is_empty() {
        return false;
    }
    if syntax == "*" {
        return true;
    }
    syntax
        .split('|')
        .all(|branch| syntax_branch_is_supported(branch.trim()))
}

fn syntax_branch_is_supported(branch: &str) -> bool {
    split_syntax_branch(branch).is_some_and(|(core, _)| syntax_component_is_supported(core))
}

/// Validates a token stream against a registered `@property` syntax descriptor.
///
/// Spec: CSS Properties and Values API Level 1 §2.4 and §5. Callers must pass a syntax
/// string that [`registered_syntax_is_supported`] already accepted.
pub(super) fn validate_registered_syntax(syntax: &str, tokens: &[ComponentValue]) -> bool {
    let syntax = syntax.trim();
    if syntax == "*" {
        return true;
    }
    let trimmed = ae_css::parser::trim_whitespace_slice(tokens);
    if trimmed.is_empty() {
        return false;
    }
    syntax
        .split('|')
        .any(|branch| syntax_branch_matches(branch.trim(), trimmed))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyntaxMultiplier {
    Single,
    Space,
    Comma,
}

/// Splits a syntax component from an immediate `+` or `#` multiplier.
///
/// Spec: CSS Properties and Values API Level 1 §5.2 — the multiplier must follow the
/// component with no intervening whitespace. A space before `+`/`#` is not a multiplier
/// and is not a valid component name either.
fn split_syntax_branch(branch: &str) -> Option<(&str, SyntaxMultiplier)> {
    let branch = branch.trim();
    if branch.is_empty() {
        return None;
    }
    if let Some(stripped) = branch.strip_suffix('+') {
        if stripped.is_empty() || stripped.ends_with(char::is_whitespace) {
            return None;
        }
        return Some((stripped, SyntaxMultiplier::Space));
    }
    if let Some(stripped) = branch.strip_suffix('#') {
        if stripped.is_empty() || stripped.ends_with(char::is_whitespace) {
            return None;
        }
        return Some((stripped, SyntaxMultiplier::Comma));
    }
    Some((branch, SyntaxMultiplier::Single))
}

fn syntax_branch_matches(branch: &str, tokens: &[ComponentValue]) -> bool {
    let Some((core, multiplier)) = split_syntax_branch(branch) else {
        return false;
    };
    match multiplier {
        SyntaxMultiplier::Single => syntax_component_matches(core, tokens),
        SyntaxMultiplier::Space => {
            let groups = crate::cascade::whitespace_groups(tokens);
            !groups.is_empty()
                && groups
                    .iter()
                    .all(|group| syntax_component_matches(core, group))
        }
        SyntaxMultiplier::Comma => {
            let parts = ae_css::parser::split_top_level_commas(tokens);
            !parts.is_empty()
                && parts.iter().all(|part| {
                    let part = ae_css::parser::trim_whitespace_slice(part);
                    !part.is_empty() && syntax_component_matches(core, part)
                })
        }
    }
}

fn syntax_component_is_supported(core: &str) -> bool {
    if let Some(type_name) = data_type_name(core) {
        return matches!(
            type_name,
            "length"
                | "number"
                | "percentage"
                | "length-percentage"
                | "string"
                | "color"
                | "url"
                | "integer"
                | "angle"
                | "time"
                | "resolution"
                | "custom-ident"
        );
    }
    is_syntax_literal(core)
}

fn syntax_component_matches(core: &str, tokens: &[ComponentValue]) -> bool {
    if let Some(type_name) = data_type_name(core) {
        return match type_name {
            "color" => ae_css::color::parse_color_from_values(tokens).is_ok(),
            "length" => ae_css::values::parse_length(tokens).is_ok(),
            "length-percentage" => ae_css::values::LengthPercentage::parse(tokens).is_ok(),
            "number" => is_number_token(tokens),
            "integer" => is_integer_token(tokens),
            "percentage" => is_percentage_value(tokens),
            "angle" => ae_css::values::parse_angle(tokens).is_ok(),
            "time" => ae_css::values::parse_time(tokens).is_ok(),
            "resolution" => ae_css::values::parse_resolution(tokens).is_ok(),
            "custom-ident" => is_custom_ident(tokens),
            "string" => {
                matches!(tokens, [ComponentValue::PreservedToken(Token::String(_))])
            }
            "url" => is_url_value(tokens),
            _ => false,
        };
    }
    // Keyword literals are compared codepoint-wise (Properties and Values API §5.1).
    matches!(
        tokens,
        [ComponentValue::PreservedToken(Token::Ident(ident))] if ident == core
    )
}

fn data_type_name(core: &str) -> Option<&str> {
    let inner = core.strip_prefix('<')?.strip_suffix('>')?;
    (!inner.is_empty() && !inner.contains(['<', '>', ' ', '\t'])).then_some(inner)
}

fn is_syntax_literal(core: &str) -> bool {
    !core.is_empty()
        && !core.contains(char::is_whitespace)
        && core
            .chars()
            .next()
            .is_some_and(|ch| ch == '_' || ch == '-' || ch.is_ascii_alphabetic())
        && core
            .chars()
            .all(|ch| ch == '_' || ch == '-' || ch.is_ascii_alphanumeric())
        && !is_css_wide_keyword_ident(core)
}

fn is_css_wide_keyword_ident(ident: &str) -> bool {
    matches!(
        ident.to_ascii_lowercase().as_str(),
        "initial" | "inherit" | "unset" | "revert" | "revert-layer"
    )
}

fn is_number_token(tokens: &[ComponentValue]) -> bool {
    matches!(
        tokens,
        [ComponentValue::PreservedToken(Token::Number { .. })]
    )
}

fn is_integer_token(tokens: &[ComponentValue]) -> bool {
    // CSS Syntax §4.3.2: `<integer>` is a number token with the integer flag, not `1.0`.
    matches!(
        tokens,
        [ComponentValue::PreservedToken(Token::Number {
            int_value: Some(_),
            ..
        })]
    )
}

fn is_percentage_value(tokens: &[ComponentValue]) -> bool {
    match ae_css::values::LengthPercentage::parse(tokens) {
        Ok(ae_css::values::LengthPercentage::Percentage(_)) => true,
        Ok(ae_css::values::LengthPercentage::Calc(expr)) => {
            matches!(expr.calc_type(), Ok(ae_css::values::CalcType::Percentage))
        }
        _ => false,
    }
}
fn is_custom_ident(tokens: &[ComponentValue]) -> bool {
    // Spec: CSS Values Level 4 §4.2 — `<custom-ident>` excludes CSS-wide keywords.
    match tokens {
        [ComponentValue::PreservedToken(Token::Ident(ident))] => !is_css_wide_keyword_ident(ident),
        _ => false,
    }
}

fn is_url_value(tokens: &[ComponentValue]) -> bool {
    match tokens {
        [ComponentValue::PreservedToken(Token::Url(_))] => true,
        [ComponentValue::Function { name, .. }] => name.eq_ignore_ascii_case("url"),
        _ => false,
    }
}
pub(super) fn trim_keyword(values: &[ComponentValue]) -> Option<String> {
    let trimmed = ae_css::parser::trim_whitespace_slice(values);
    if let [ComponentValue::PreservedToken(Token::Ident(ident))] = trimmed {
        let lower = ident.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "inherit" | "initial" | "unset" | "revert" | "revert-layer" | "revert-rule"
        ) {
            return Some(lower);
        }
    }
    None
}

/// Initial-value descriptor of a registered custom property, if valid.
pub(super) fn registered_initial_of(
    registry: &HashMap<String, RegisteredProperty>,
    name: &str,
) -> Option<Vec<ComponentValue>> {
    registry.get(name).and_then(|reg| reg.initial_value.clone())
}

/// Whether a custom property inherits: unregistered properties always do
/// (CSS Custom Properties 1 §2.3); registered ones follow their `inherits` descriptor.
pub(super) fn registered_inherits_of(
    registry: &HashMap<String, RegisteredProperty>,
    name: &str,
) -> bool {
    registry.get(name).is_none_or(|reg| reg.inherits)
}
