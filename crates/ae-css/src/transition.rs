//! CSS Transitions Level 2 property parsing.
//!
//! Spec: W3C CSS Transitions Level 2 §2 (transition-property, transition-duration,
//! transition-timing-function, transition-delay) and §3 (transition-behavior).

use crate::animation::{AnimationParseError, parse_animation_delay, parse_animation_duration};
use crate::animation::{EasingFunction, parse_animation_timing_function};
use crate::parser::ComponentValue;
use crate::tokenizer::Token;
use crate::values::Time;

/// One `transition-property` list entry.
///
/// Spec: CSS Transitions 2 §2.1 — `none | all | <custom-ident>`, comma-separated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransitionProperty {
    /// `none`: no properties transition.
    None,
    /// `all`: every transitionable property.
    All,
    /// A single property name (ASCII-lowercased) or custom property.
    Name(String),
}

/// One `transition-behavior` list entry.
///
/// Spec: CSS Transitions 2 §3.2 — `normal | allow-discrete`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionBehavior {
    /// Discrete properties do not transition.
    Normal,
    /// Discrete properties flip at the interpolation midpoint.
    AllowDiscrete,
}

/// Splits a comma-separated list into trimmed slices.
fn list_parts(values: &[ComponentValue]) -> Vec<&[ComponentValue]> {
    let mut parts = Vec::new();
    let mut start = 0;
    for (index, value) in values.iter().enumerate() {
        if matches!(value, ComponentValue::PreservedToken(Token::Comma)) {
            parts.push(trimmed(&values[start..index]));
            start = index + 1;
        }
    }
    parts.push(trimmed(&values[start..]));
    parts
}

fn trimmed(values: &[ComponentValue]) -> &[ComponentValue] {
    let mut slice = values;
    while let [ComponentValue::PreservedToken(Token::Whitespace), rest @ ..] = slice {
        slice = rest;
    }
    while let [rest @ .., ComponentValue::PreservedToken(Token::Whitespace)] = slice {
        slice = rest;
    }
    slice
}

fn single_ident(part: &[ComponentValue]) -> Result<String, AnimationParseError> {
    match part {
        [ComponentValue::PreservedToken(Token::Ident(ident))] => Ok(ident.to_ascii_lowercase()),
        _ => Err(AnimationParseError::InvalidSyntax),
    }
}

/// Parses the `transition-property` list.
///
/// # Errors
/// Returns [`AnimationParseError`] for malformed items.
pub fn parse_transition_property(
    values: &[ComponentValue],
) -> Result<Vec<TransitionProperty>, AnimationParseError> {
    let mut out = Vec::new();
    for part in list_parts(values) {
        if part.is_empty() {
            return Err(AnimationParseError::InvalidSyntax);
        }
        // Custom properties start with `--` and arrive as a single ident token
        // in this tokenizer only when written without a dash prefix collision;
        // preserve the original casing rule of custom idents by using the raw text.
        if let [ComponentValue::PreservedToken(Token::Ident(ident))] = part
            && ident.starts_with("--")
        {
            out.push(TransitionProperty::Name(ident.clone()));
            continue;
        }
        let ident = single_ident(part)?;
        out.push(match ident.as_str() {
            "none" => TransitionProperty::None,
            "all" => TransitionProperty::All,
            // CSS-wide keywords are not valid transitionable property names.
            "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "default" => {
                return Err(AnimationParseError::InvalidValue);
            }
            _ => TransitionProperty::Name(ident),
        });
    }
    Ok(out)
}

/// Parses the `transition-behavior` list.
///
/// # Errors
/// Returns [`AnimationParseError`] for malformed items.
pub fn parse_transition_behavior(
    values: &[ComponentValue],
) -> Result<Vec<TransitionBehavior>, AnimationParseError> {
    let mut out = Vec::new();
    for part in list_parts(values) {
        if part.is_empty() {
            return Err(AnimationParseError::InvalidSyntax);
        }
        out.push(match single_ident(part)?.as_str() {
            "normal" => TransitionBehavior::Normal,
            "allow-discrete" => TransitionBehavior::AllowDiscrete,
            _ => return Err(AnimationParseError::InvalidValue),
        });
    }
    Ok(out)
}

/// Parses the `transition-duration` list. Alias of the `<time>` list grammar.
///
/// # Errors
/// Returns [`AnimationParseError`] for malformed items or negative times.
pub fn parse_transition_duration(
    values: &[ComponentValue],
) -> Result<Vec<Time>, AnimationParseError> {
    parse_animation_duration(values)
}

/// Parses the `transition-delay` list. Negative delays are valid.
///
/// # Errors
/// Returns [`AnimationParseError`] for malformed items.
pub fn parse_transition_delay(values: &[ComponentValue]) -> Result<Vec<Time>, AnimationParseError> {
    parse_animation_delay(values)
}

/// Parses the `transition-timing-function` list.
///
/// # Errors
/// Returns [`AnimationParseError`] for malformed items.
pub fn parse_transition_timing_function(
    values: &[ComponentValue],
) -> Result<Vec<EasingFunction>, AnimationParseError> {
    parse_animation_timing_function(values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values_str;

    fn values(input: &str) -> Vec<ComponentValue> {
        parse_component_values_str(input)
    }

    #[test]
    fn parses_transition_property_lists() -> Result<(), AnimationParseError> {
        let list = parse_transition_property(&values("display, all, none, --custom"))?;
        assert_eq!(list[0], TransitionProperty::Name("display".to_owned()));
        assert_eq!(list[1], TransitionProperty::All);
        assert_eq!(list[2], TransitionProperty::None);
        assert_eq!(list[3], TransitionProperty::Name("--custom".to_owned()));
        assert!(parse_transition_property(&values("initial")).is_err());
        Ok(())
    }

    #[test]
    fn parses_transition_behavior() -> Result<(), AnimationParseError> {
        let list = parse_transition_behavior(&values("normal, allow-discrete"))?;
        assert_eq!(
            list,
            vec![
                TransitionBehavior::Normal,
                TransitionBehavior::AllowDiscrete
            ]
        );
        assert!(parse_transition_behavior(&values("sometimes")).is_err());
        Ok(())
    }
}
