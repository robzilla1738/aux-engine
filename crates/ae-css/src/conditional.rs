//! CSS Conditional Rules (`@supports`) and CSS Containment container-query parsing.
//!
//! Spec: W3C CSS Conditional Rules Module Level 3 §6, Level 5 §2, and
//! W3C CSS Containment Module Level 3 §4.4 and §5.2.

use crate::media::{MediaFeature, parse_media_feature};
use crate::parser::{
    BlockKind, ComponentValue, RawDeclaration, parse_declaration_slice, trim_whitespace_slice,
};
use crate::selector::{SelectorList, SelectorParseOptions, parse_selector_list};
use crate::tokenizer::Token;

/// Feature-query condition tree for `@supports`.
///
/// Spec: W3C CSS Conditional Rules Level 3 §6 and Level 5 §2.
#[derive(Debug, Clone, PartialEq)]
pub enum SupportsCondition {
    /// `not <supports-in-parens>`.
    Not(Box<Self>),
    /// Conjunction.
    And(Vec<Self>),
    /// Disjunction.
    Or(Vec<Self>),
    /// Parenthesized declaration test.
    Declaration(RawDeclaration),
    /// `selector(<complex-real-selector>)`.
    Selector(SelectorList),
    /// `font-tech(<font-tech>)`.
    FontTech(String),
    /// `font-format(<font-format>)`.
    FontFormat(String),
    /// `at-rule(<at-keyword>)` without the leading `@`.
    AtRule(String),
    /// Grammatically enclosed future syntax; evaluates false.
    GeneralEnclosed,
}

/// Errors parsing a supports or container condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConditionParseError {
    /// Empty input.
    Empty,
    /// Invalid condition grammar.
    InvalidGrammar,
}

impl std::fmt::Display for ConditionParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("empty CSS condition"),
            Self::InvalidGrammar => f.write_str("invalid CSS condition grammar"),
        }
    }
}

impl std::error::Error for ConditionParseError {}

/// Parses an `@supports` condition.
///
/// Spec: W3C CSS Conditional Rules Level 3 §6 (`<supports-condition>`).
///
/// # Errors
/// Returns [`ConditionParseError`] when the loose forward-compatible grammar is not matched.
pub fn parse_supports_condition(
    values: &[ComponentValue],
) -> Result<SupportsCondition, ConditionParseError> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return Err(ConditionParseError::Empty);
    }
    let mut parser = ConditionParser::new(trimmed);
    let result = parser
        .parse_supports_condition()
        .ok_or(ConditionParseError::InvalidGrammar)?;
    parser.skip_ws();
    if parser.is_eof() {
        Ok(result)
    } else {
        Err(ConditionParseError::InvalidGrammar)
    }
}

#[derive(Clone, Copy)]
struct ConditionParser<'a> {
    values: &'a [ComponentValue],
    pos: usize,
}

impl<'a> ConditionParser<'a> {
    const fn new(values: &'a [ComponentValue]) -> Self {
        Self { values, pos: 0 }
    }

    fn peek(&self) -> Option<&'a ComponentValue> {
        self.values.get(self.pos)
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.values.len()
    }

    fn skip_ws(&mut self) {
        while matches!(
            self.peek(),
            Some(ComponentValue::PreservedToken(Token::Whitespace))
        ) {
            self.pos += 1;
        }
    }

    fn peek_keyword(&self, keyword: &str) -> bool {
        matches!(
            self.peek(),
            Some(ComponentValue::PreservedToken(Token::Ident(ident)))
                if ident.eq_ignore_ascii_case(keyword)
        )
    }

    fn eat_keyword(&mut self, keyword: &str) -> bool {
        self.skip_ws();
        if self.peek_keyword(keyword) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_supports_condition(&mut self) -> Option<SupportsCondition> {
        self.skip_ws();
        if self.eat_keyword("not") {
            let inner = self.parse_supports_in_parens()?;
            return Some(SupportsCondition::Not(Box::new(inner)));
        }
        let first = self.parse_supports_in_parens()?;
        self.skip_ws();
        if self.is_eof() {
            return Some(first);
        }
        let is_and = self.peek_keyword("and");
        let is_or = self.peek_keyword("or");
        if !is_and && !is_or {
            return None;
        }
        let mut parts = vec![first];
        loop {
            let consumed = if is_and {
                self.eat_keyword("and")
            } else {
                self.eat_keyword("or")
            };
            if !consumed {
                break;
            }
            parts.push(self.parse_supports_in_parens()?);
            self.skip_ws();
            if self.is_eof() {
                break;
            }
            let same = if is_and {
                self.peek_keyword("and")
            } else {
                self.peek_keyword("or")
            };
            if !same {
                if self.peek_keyword("and") || self.peek_keyword("or") {
                    return None;
                }
                break;
            }
        }
        Some(if is_and {
            SupportsCondition::And(parts)
        } else {
            SupportsCondition::Or(parts)
        })
    }

    fn parse_supports_in_parens(&mut self) -> Option<SupportsCondition> {
        self.skip_ws();
        match self.peek()? {
            ComponentValue::Function { name, value } => {
                let lower = name.to_ascii_lowercase();
                let value = value.clone();
                self.pos += 1;
                parse_supports_function(&lower, &value).or(Some(SupportsCondition::GeneralEnclosed))
            }
            ComponentValue::SimpleBlock {
                kind: BlockKind::Paren,
                value,
            } => {
                let inner_values = value.as_slice();
                self.pos += 1;
                if trim_whitespace_slice(inner_values).is_empty() {
                    return Some(SupportsCondition::GeneralEnclosed);
                }

                // Nested boolean condition.
                let mut nested = Self::new(inner_values);
                if let Some(condition) = nested.parse_supports_condition() {
                    nested.skip_ws();
                    if nested.is_eof() {
                        return Some(condition);
                    }
                }

                if let Some(declaration) = parse_declaration_slice(inner_values) {
                    return Some(SupportsCondition::Declaration(declaration));
                }

                if matches!(
                    trim_whitespace_slice(inner_values).first(),
                    Some(
                        ComponentValue::Function { .. }
                            | ComponentValue::SimpleBlock {
                                kind: BlockKind::Paren,
                                ..
                            }
                    )
                ) {
                    Some(SupportsCondition::GeneralEnclosed)
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

fn parse_supports_function(name: &str, args: &[ComponentValue]) -> Option<SupportsCondition> {
    let single_ident = || {
        let trimmed = trim_whitespace_slice(args);
        match trimmed {
            [ComponentValue::PreservedToken(Token::Ident(ident))] => {
                Some(ident.to_ascii_lowercase())
            }
            _ => None,
        }
    };
    match name {
        "selector" => parse_selector_list(
            args,
            SelectorParseOptions {
                unforgiving: true,
                ..SelectorParseOptions::default()
            },
        )
        .ok()
        .map(SupportsCondition::Selector),
        "font-tech" => single_ident().map(SupportsCondition::FontTech),
        "font-format" => single_ident().map(SupportsCondition::FontFormat),
        "at-rule" => single_ident().map(SupportsCondition::AtRule),
        _ => None,
    }
}

/// Container query parsed from an `@container` prelude.
///
/// Spec: W3C CSS Containment Level 3 §4.4.
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerQuery {
    /// Optional query container name.
    pub name: Option<String>,
    /// Boolean container condition.
    pub condition: ContainerCondition,
}

/// Boolean container condition.
///
/// Spec: W3C CSS Containment Level 3 §4.4.
#[derive(Debug, Clone, PartialEq)]
pub enum ContainerCondition {
    /// Negation.
    Not(Box<Self>),
    /// Conjunction.
    And(Vec<Self>),
    /// Disjunction.
    Or(Vec<Self>),
    /// Size feature using media-query range/plain syntax.
    Size(MediaFeature),
    /// `style(<style-query>)`.
    Style(StyleQuery),
    /// `scroll-state(<scroll-state-query>)`; parsed for forward-compatible evaluation.
    ScrollState(Vec<ComponentValue>),
    /// Future compatible enclosed syntax.
    GeneralEnclosed,
}

/// Boolean style query used inside `style(...)`.
///
/// Spec: W3C CSS Containment Level 3 §5.2.
#[derive(Debug, Clone, PartialEq)]
pub enum StyleQuery {
    /// Negation.
    Not(Box<Self>),
    /// Conjunction.
    And(Vec<Self>),
    /// Disjunction.
    Or(Vec<Self>),
    /// One declaration compared against the query container's computed style.
    Feature(RawDeclaration),
    /// Future compatible enclosed syntax.
    GeneralEnclosed,
}

/// Spec: CSS Conditional 5 §5.2 and CSS Values 4 §3.2. A container
/// name is a case-sensitive custom identifier with reserved keywords.
#[must_use]
pub fn is_container_name(ident: &str) -> bool {
    !matches!(
        ident.to_ascii_lowercase().as_str(),
        "none"
            | "and"
            | "or"
            | "not"
            | "default"
            | "inherit"
            | "initial"
            | "unset"
            | "revert"
            | "revert-layer"
            | "revert-rule"
    )
}

/// Parses an `@container` prelude (`[container-name]? <container-condition>`).
///
/// Spec: W3C CSS Containment Level 3 §4.4.
///
/// # Errors
/// Returns [`ConditionParseError`] when the grammar is not matched.
pub fn parse_container_query(
    values: &[ComponentValue],
) -> Result<ContainerQuery, ConditionParseError> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return Err(ConditionParseError::Empty);
    }
    let mut parser = ConditionParser::new(trimmed);
    parser.skip_ws();

    let name = if let Some(ComponentValue::PreservedToken(Token::Ident(ident))) = parser.peek()
        && is_container_name(ident)
    {
        let name = ident.clone();
        parser.pos += 1;
        Some(name)
    } else {
        None
    };

    let condition = parser
        .parse_container_condition()
        .ok_or(ConditionParseError::InvalidGrammar)?;
    parser.skip_ws();
    if !parser.is_eof() {
        return Err(ConditionParseError::InvalidGrammar);
    }
    Ok(ContainerQuery { name, condition })
}

impl ConditionParser<'_> {
    fn parse_container_condition(&mut self) -> Option<ContainerCondition> {
        self.skip_ws();
        if self.eat_keyword("not") {
            let inner = self.parse_query_in_parens()?;
            return Some(ContainerCondition::Not(Box::new(inner)));
        }
        let first = self.parse_query_in_parens()?;
        self.skip_ws();
        if self.is_eof() {
            return Some(first);
        }
        let is_and = self.peek_keyword("and");
        let is_or = self.peek_keyword("or");
        if !is_and && !is_or {
            return None;
        }
        let mut parts = vec![first];
        loop {
            let consumed = if is_and {
                self.eat_keyword("and")
            } else {
                self.eat_keyword("or")
            };
            if !consumed {
                break;
            }
            parts.push(self.parse_query_in_parens()?);
            self.skip_ws();
            if self.is_eof() {
                break;
            }
            let same = if is_and {
                self.peek_keyword("and")
            } else {
                self.peek_keyword("or")
            };
            if !same {
                if self.peek_keyword("and") || self.peek_keyword("or") {
                    return None;
                }
                break;
            }
        }
        Some(if is_and {
            ContainerCondition::And(parts)
        } else {
            ContainerCondition::Or(parts)
        })
    }

    fn parse_query_in_parens(&mut self) -> Option<ContainerCondition> {
        self.skip_ws();
        match self.peek()? {
            ComponentValue::SimpleBlock {
                kind: BlockKind::Paren,
                value,
            } => {
                let inner_values = value.as_slice();
                self.pos += 1;
                let mut nested = Self::new(inner_values);
                if let Some(condition) = nested.parse_container_condition() {
                    nested.skip_ws();
                    if nested.is_eof() {
                        return Some(condition);
                    }
                }
                if let Some(feature) = parse_media_feature(inner_values) {
                    return Some(ContainerCondition::Size(feature));
                }
                if matches!(
                    trim_whitespace_slice(inner_values).first(),
                    Some(ComponentValue::SimpleBlock {
                        kind: BlockKind::Paren,
                        ..
                    })
                ) {
                    Some(ContainerCondition::GeneralEnclosed)
                } else {
                    None
                }
            }
            ComponentValue::Function { name, value } => {
                let lower = name.to_ascii_lowercase();
                let args = value.clone();
                self.pos += 1;
                match lower.as_str() {
                    "style" => parse_style_query(&args).ok().map(ContainerCondition::Style),
                    "scroll-state" => Some(ContainerCondition::ScrollState(args)),
                    _ => Some(ContainerCondition::GeneralEnclosed),
                }
            }
            _ => None,
        }
    }
}

/// Parses a style query (the contents of `style(...)`).
///
/// Spec: W3C CSS Containment Level 3 §5.2.
///
/// # Errors
/// Returns [`ConditionParseError`] when the boolean grammar is invalid.
pub fn parse_style_query(values: &[ComponentValue]) -> Result<StyleQuery, ConditionParseError> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return Err(ConditionParseError::Empty);
    }
    // A lone declaration is the non-boolean `<style-feature>` form.
    if let Some(declaration) = parse_declaration_slice(trimmed) {
        return Ok(StyleQuery::Feature(declaration));
    }
    let mut parser = ConditionParser::new(trimmed);
    let result = parser
        .parse_style_condition()
        .ok_or(ConditionParseError::InvalidGrammar)?;
    parser.skip_ws();
    if parser.is_eof() {
        Ok(result)
    } else {
        Err(ConditionParseError::InvalidGrammar)
    }
}

impl ConditionParser<'_> {
    fn parse_style_condition(&mut self) -> Option<StyleQuery> {
        self.skip_ws();
        if self.eat_keyword("not") {
            let inner = self.parse_style_in_parens()?;
            return Some(StyleQuery::Not(Box::new(inner)));
        }
        let first = self.parse_style_in_parens()?;
        self.skip_ws();
        if self.is_eof() {
            return Some(first);
        }
        let is_and = self.peek_keyword("and");
        let is_or = self.peek_keyword("or");
        if !is_and && !is_or {
            return None;
        }
        let mut parts = vec![first];
        loop {
            let consumed = if is_and {
                self.eat_keyword("and")
            } else {
                self.eat_keyword("or")
            };
            if !consumed {
                break;
            }
            parts.push(self.parse_style_in_parens()?);
            self.skip_ws();
            if self.is_eof() {
                break;
            }
            let same = if is_and {
                self.peek_keyword("and")
            } else {
                self.peek_keyword("or")
            };
            if !same {
                if self.peek_keyword("and") || self.peek_keyword("or") {
                    return None;
                }
                break;
            }
        }
        Some(if is_and {
            StyleQuery::And(parts)
        } else {
            StyleQuery::Or(parts)
        })
    }

    fn parse_style_in_parens(&mut self) -> Option<StyleQuery> {
        self.skip_ws();
        let ComponentValue::SimpleBlock {
            kind: BlockKind::Paren,
            value,
        } = self.peek()?
        else {
            return None;
        };
        let inner_values = value.as_slice();
        self.pos += 1;
        if let Some(declaration) = parse_declaration_slice(inner_values) {
            return Some(StyleQuery::Feature(declaration));
        }
        let mut nested = Self::new(inner_values);
        if let Some(condition) = nested.parse_style_condition() {
            nested.skip_ws();
            if nested.is_eof() {
                return Some(condition);
            }
        }
        if matches!(
            trim_whitespace_slice(inner_values).first(),
            Some(ComponentValue::SimpleBlock {
                kind: BlockKind::Paren,
                ..
            })
        ) {
            Some(StyleQuery::GeneralEnclosed)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values_str;

    fn values(input: &str) -> Vec<ComponentValue> {
        parse_component_values_str(input)
    }

    #[test]
    fn parses_supports_declaration_and_boolean_combinations() {
        let condition = parse_supports_condition(&values(
            "(display: grid) and ((color: oklch(0.5 0.1 200)) or (not (display: nosuch)))",
        ))
        .ok();
        assert!(matches!(condition, Some(SupportsCondition::And(_))));
        assert!(parse_supports_condition(&values("display: grid")).is_err());
        assert!(parse_supports_condition(&values("(a: b) or (c: d) and (e: f)")).is_err());
    }

    #[test]
    fn parses_level_5_supports_functions() {
        let condition = parse_supports_condition(&values(
            "selector(div:has(> img)) and font-tech(color-COLRv1) and font-format(woff2) and at-rule(layer)",
        ));
        assert!(matches!(condition, Ok(SupportsCondition::And(_))));
        assert!(matches!(
            parse_supports_condition(&values("selector(div:has(> img))")),
            Ok(SupportsCondition::Selector(_))
        ));
    }

    #[test]
    fn parses_container_names_size_style_and_boolean_queries() {
        let query = parse_container_query(&values(
            "card (inline-size > 30em) and style(--responsive: true)",
        ));
        assert!(query.is_ok());
        if let Ok(query) = query {
            assert_eq!(query.name.as_deref(), Some("card"));
            assert!(matches!(query.condition, ContainerCondition::And(_)));
        }
        assert!(parse_container_query(&values("(400px < width < 800px)")).is_ok());
        assert!(parse_container_query(&values("not (inline-size > 10px)")).is_ok());
    }

    #[test]
    fn named_container_functions_preserve_case_and_reject_reserved_names() {
        for condition in [
            "style(--mode: dark)",
            "scroll-state(stuck: top)",
            "not (width > 4px)",
        ] {
            let query = parse_container_query(&values(&format!("SideBar {condition}"))).ok();
            assert_eq!(query.and_then(|q| q.name).as_deref(), Some("SideBar"));
        }
        for name in ["Initial", "NONE", "Default", "and", "or"] {
            assert!(
                parse_container_query(&values(&format!("{name} style(--mode: dark)"))).is_err()
            );
        }
    }

    #[test]
    fn parses_nested_style_queries() {
        let query = parse_style_query(&values(
            "(color: red) and ((display: grid) or not (--flat: true))",
        ));
        assert!(matches!(query, Ok(StyleQuery::And(_))));
    }
}
