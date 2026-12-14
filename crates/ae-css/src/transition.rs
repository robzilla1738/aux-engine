//! CSS Transitions Level 2 property parsing.
//!
//! Spec: W3C CSS Transitions Level 2 §2 (transition-property, transition-duration,
//! transition-timing-function, transition-delay) and §3 (transition-behavior).

use crate::animation::{AnimationParseError, parse_animation_delay, parse_animation_duration};
use crate::animation::{EasingFunction, StepPosition, parse_animation_timing_function};
use crate::parser::ComponentValue;
use crate::tokenizer::Token;
use crate::values::{Time, TimeUnit, parse_time};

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

/// One `<single-transition>` from the `transition` shorthand.
///
/// Spec: CSS Transitions Level 2 §2.1 —
/// `<single-transition> = [ none | <custom-ident> ] || <time> || <easing-function> || <time>`.
/// The first `<time>` is `transition-duration`, the second is `transition-delay`;
/// omitted components take their initial values (`all`, `0s`, `ease`, `0s`).
#[derive(Debug, Clone, PartialEq)]
pub struct SingleTransition {
    /// `transition-property` component (initial `all`).
    pub property: TransitionProperty,
    /// `transition-duration` component (initial `0s`).
    pub duration: Time,
    /// `transition-delay` component (initial `0s`; may be negative).
    pub delay: Time,
    /// `transition-timing-function` component (initial `ease`).
    pub timing_function: EasingFunction,
}

impl Default for SingleTransition {
    fn default() -> Self {
        Self {
            property: TransitionProperty::All,
            duration: Time {
                value: 0.0,
                unit: TimeUnit::S,
            },
            delay: Time {
                value: 0.0,
                unit: TimeUnit::S,
            },
            timing_function: EasingFunction::Ease,
        }
    }
}

/// Parses the `transition` shorthand (`<single-transition>#`).
///
/// Spec: CSS Transitions Level 2 §2.1. Components may appear in any order
/// except that the first `<time>` is the duration and the second is the delay.
/// Easing keywords claim the timing-function slot before `<custom-ident>` may
/// claim them as a property name, mirroring the `||` ambiguity resolution.
///
/// # Errors
/// Returns [`AnimationParseError`] for an empty list or item, a third `<time>`,
/// a negative or non-finite duration, a duplicate property or easing component,
/// a CSS-wide keyword used as a property name, or any unrecognized component.
pub fn parse_transition_shorthand(
    values: &[ComponentValue],
) -> Result<Vec<SingleTransition>, AnimationParseError> {
    let mut out = Vec::new();
    for part in list_parts(values) {
        if part.is_empty() {
            return Err(AnimationParseError::InvalidSyntax);
        }
        out.push(parse_single_transition(part)?);
    }
    if out.is_empty() {
        return Err(AnimationParseError::Empty);
    }
    Ok(out)
}

// Each flag tracks one `<single-transition>` component slot; a bitfield would
// obscure the CSS Transitions Level 2 §2.1 claiming order.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Default)]
struct SingleTransitionSlots {
    property: bool,
    duration: bool,
    delay: bool,
    easing: bool,
}

fn parse_single_transition(
    values: &[ComponentValue],
) -> Result<SingleTransition, AnimationParseError> {
    let mut single = SingleTransition::default();
    let mut slots = SingleTransitionSlots::default();
    for item in values {
        if matches!(item, ComponentValue::PreservedToken(Token::Whitespace)) {
            continue;
        }
        if let Ok(time) = parse_time(std::slice::from_ref(item)) {
            assign_transition_time(&mut single, &mut slots, time)?;
            continue;
        }
        match item {
            ComponentValue::Function { .. } => {
                let easing = parse_animation_timing_function(std::slice::from_ref(item))
                    .ok()
                    .and_then(|mut list| list.pop())
                    .ok_or(AnimationParseError::InvalidSyntax)?;
                assign_easing(&mut single, &mut slots, easing)?;
            }
            ComponentValue::PreservedToken(Token::Ident(ident)) => {
                assign_transition_ident(&mut single, &mut slots, item, ident)?;
            }
            _ => return Err(AnimationParseError::InvalidSyntax),
        }
    }
    Ok(single)
}

fn assign_transition_time(
    single: &mut SingleTransition,
    slots: &mut SingleTransitionSlots,
    time: Time,
) -> Result<(), AnimationParseError> {
    let seconds = time.to_seconds();
    if !seconds.is_finite() {
        return Err(AnimationParseError::InvalidValue);
    }
    if !slots.duration {
        if seconds < 0.0 {
            return Err(AnimationParseError::InvalidValue);
        }
        single.duration = time;
        slots.duration = true;
        return Ok(());
    }
    if !slots.delay {
        single.delay = time;
        slots.delay = true;
        return Ok(());
    }
    Err(AnimationParseError::InvalidValue)
}

fn assign_easing(
    single: &mut SingleTransition,
    slots: &mut SingleTransitionSlots,
    easing: EasingFunction,
) -> Result<(), AnimationParseError> {
    if slots.easing {
        return Err(AnimationParseError::InvalidValue);
    }
    single.timing_function = easing;
    slots.easing = true;
    Ok(())
}

fn assign_property(
    single: &mut SingleTransition,
    slots: &mut SingleTransitionSlots,
    property: TransitionProperty,
) -> Result<(), AnimationParseError> {
    if slots.property {
        return Err(AnimationParseError::InvalidValue);
    }
    single.property = property;
    slots.property = true;
    Ok(())
}

fn assign_transition_ident(
    single: &mut SingleTransition,
    slots: &mut SingleTransitionSlots,
    item: &ComponentValue,
    ident: &str,
) -> Result<(), AnimationParseError> {
    // Easing keywords claim the easing slot first (Transitions 2 §2.1): an
    // identifier like `ease` is the timing function, not a property name,
    // while the timing slot is still free.
    if !slots.easing
        && let Ok(mut list) = parse_animation_timing_function(std::slice::from_ref(item))
        && let Some(easing) = list.pop()
    {
        return assign_easing(single, slots, easing);
    }
    if ident.starts_with("--") {
        return assign_property(single, slots, TransitionProperty::Name(ident.to_owned()));
    }
    let lower = ident.to_ascii_lowercase();
    match lower.as_str() {
        "none" => assign_property(single, slots, TransitionProperty::None),
        "all" => assign_property(single, slots, TransitionProperty::All),
        // CSS-wide keywords are not valid transitionable property names.
        "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "default" => {
            Err(AnimationParseError::InvalidValue)
        }
        _ => assign_property(single, slots, TransitionProperty::Name(lower)),
    }
}

/// Serializes one [`TransitionProperty`] for a longhand value.
#[must_use]
pub fn serialize_transition_property(property: &TransitionProperty) -> String {
    match property {
        TransitionProperty::None => "none".to_owned(),
        TransitionProperty::All => "all".to_owned(),
        TransitionProperty::Name(name) => name.clone(),
    }
}

/// Serializes a `<time>` in seconds for a longhand value.
#[must_use]
pub fn serialize_time(time: Time) -> String {
    format!("{}s", time.to_seconds())
}

/// Serializes one [`EasingFunction`] for a longhand value.
///
/// Spec: CSS Easing Functions Level 2 §2 serialization. `step-start` and
/// `step-end` keep their keyword forms; other step easings serialize as
/// `steps(<n>, <position>)`.
#[must_use]
pub fn serialize_easing_function(easing: &EasingFunction) -> String {
    match easing {
        EasingFunction::Linear => "linear".to_owned(),
        EasingFunction::Ease => "ease".to_owned(),
        EasingFunction::EaseIn => "ease-in".to_owned(),
        EasingFunction::EaseOut => "ease-out".to_owned(),
        EasingFunction::EaseInOut => "ease-in-out".to_owned(),
        EasingFunction::CubicBezier(bezier) => format!(
            "cubic-bezier({}, {}, {}, {})",
            bezier.x1, bezier.y1, bezier.x2, bezier.y2
        ),
        EasingFunction::Steps(steps) => match (steps.steps, steps.position) {
            (1, StepPosition::Start) => "step-start".to_owned(),
            (1, StepPosition::End) => "step-end".to_owned(),
            _ => format!(
                "steps({}, {})",
                steps.steps,
                step_position_ident(steps.position)
            ),
        },
        EasingFunction::LinearStops(linear) => {
            use std::fmt::Write as _;
            let stops: Vec<String> = linear
                .stops
                .iter()
                .map(|stop| {
                    let mut text = format!("{}", stop.output);
                    for input in &stop.inputs {
                        let _ = write!(text, " {}%", input * 100.0);
                    }
                    text
                })
                .collect();
            format!("linear({})", stops.join(", "))
        }
    }
}

fn step_position_ident(position: StepPosition) -> &'static str {
    match position {
        StepPosition::JumpStart => "jump-start",
        StepPosition::JumpEnd => "jump-end",
        StepPosition::JumpNone => "jump-none",
        StepPosition::JumpBoth => "jump-both",
        StepPosition::Start => "start",
        StepPosition::End => "end",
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

    #[test]
    fn parses_transition_shorthand_components_in_any_order() -> Result<(), AnimationParseError> {
        let list = parse_transition_shorthand(&values("opacity 50ms step-start"))?;
        assert_eq!(list.len(), 1);
        assert_eq!(
            list[0].property,
            TransitionProperty::Name("opacity".to_owned())
        );
        assert!((list[0].duration.to_seconds() - 0.05).abs() < 1e-12);
        assert_eq!(list[0].delay.to_seconds(), 0.0);
        assert_eq!(
            list[0].timing_function,
            parse_animation_timing_function(&values("step-start"))?[0]
        );

        let swapped = parse_transition_shorthand(&values("1s opacity"))?;
        assert_eq!(
            swapped[0].property,
            TransitionProperty::Name("opacity".to_owned())
        );
        assert_eq!(swapped[0].duration.to_seconds(), 1.0);
        assert_eq!(swapped[0].timing_function, EasingFunction::Ease);
        Ok(())
    }

    #[test]
    fn parses_transition_shorthand_duration_then_delay() -> Result<(), AnimationParseError> {
        let list = parse_transition_shorthand(&values("opacity 1s ease-in 2s, color 2s -0.5s"))?;
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].duration.to_seconds(), 1.0);
        assert_eq!(list[0].delay.to_seconds(), 2.0);
        assert_eq!(list[0].timing_function, EasingFunction::EaseIn);
        assert_eq!(
            list[1].property,
            TransitionProperty::Name("color".to_owned())
        );
        assert_eq!(list[1].duration.to_seconds(), 2.0);
        assert_eq!(list[1].delay.to_seconds(), -0.5);
        let calc = parse_transition_shorthand(&values("opacity calc(1s + 500ms)"))?;
        assert_eq!(calc[0].duration.to_seconds(), 1.5);
        Ok(())
    }

    #[test]
    fn parses_transition_shorthand_none_all_and_defaults() -> Result<(), AnimationParseError> {
        let none = parse_transition_shorthand(&values("none"))?;
        assert_eq!(none[0].property, TransitionProperty::None);
        assert_eq!(none[0].duration.to_seconds(), 0.0);
        let all = parse_transition_shorthand(&values("all 2s linear"))?;
        assert_eq!(all[0].property, TransitionProperty::All);
        assert_eq!(all[0].timing_function, EasingFunction::Linear);
        let bezier =
            parse_transition_shorthand(&values("opacity cubic-bezier(0.1, 0.2, 0.3, 1.5) 250ms"))?;
        assert_eq!(bezier[0].duration.to_millis(), 250.0);
        assert!(matches!(
            bezier[0].timing_function,
            EasingFunction::CubicBezier(_)
        ));
        Ok(())
    }

    #[test]
    fn transition_shorthand_rejects_invalid_forms() {
        for input in [
            "",
            "opacity 1s 2s 3s",
            "opacity -1s",
            "opacity 1s,",
            "opacity color 1s",
            "opacity ease linear",
            "opacity 1x",
            "opacity initial",
            "opacity 7",
        ] {
            assert!(
                parse_transition_shorthand(&values(input)).is_err(),
                "transition: {input} must be rejected"
            );
        }
    }

    #[test]
    fn transition_shorthand_serializes_longhand_components() -> Result<(), AnimationParseError> {
        let list = parse_transition_shorthand(&values("opacity 50ms step-start, color 1s 2s"))?;
        assert_eq!(serialize_transition_property(&list[0].property), "opacity");
        assert_eq!(serialize_time(list[0].duration), "0.05s");
        assert_eq!(
            serialize_easing_function(&list[0].timing_function),
            "step-start"
        );
        assert_eq!(serialize_time(list[1].delay), "2s");
        assert_eq!(serialize_easing_function(&EasingFunction::Ease), "ease");
        Ok(())
    }
}
