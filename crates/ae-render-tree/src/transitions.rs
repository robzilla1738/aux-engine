//! CSS Transitions Level 2 for the `display` longhand: lazy state machine.
//!
//! Spec: CSS Transitions 2 §§2–3. A transition starts when an element's
//! natural computed value changes between style computations and the
//! after-change `transition-*` configuration covers the property. Because
//! `display` interpolates discretely, it is transitionable only with
//! `transition-behavior: allow-discrete`.
//!
//! # Lazy evaluation model
//!
//! Every style computation is a fresh cascade in this engine, so the machine
//! diffs the natural (untransitioned) computed `display` against the
//! persistent per-element baseline kept in [`ae_dom::ElementTransitions`].
//! The interpolated value is patched into the finished [`StyleMap`] before
//! blockification, so layout, hit-testing, and CSSOM all observe the same
//! used value. Evaluation reads the monotonic clock at computation time:
//! there is no frame-driven tick yet — values are exact at query time, and a
//! continuously animated screen still depends on the rendering milestone.

use std::sync::Arc;
use std::time::Instant;

use ae_base::NodeSlot;
use ae_css::interpolate_display;
use ae_css::parser::parse_component_values_str;
use ae_css::transition::{
    TransitionBehavior, TransitionProperty, parse_transition_behavior, parse_transition_delay,
    parse_transition_duration, parse_transition_property, parse_transition_timing_function,
};
use ae_dom::{ActiveDisplayTransition, Document};
use ae_style::computed::PropertyValue;

use crate::StyleMap;

/// One element's parsed after-change transition configuration for `display`.
#[derive(Debug)]
struct DisplayTransitionConfig {
    duration_ms: f64,
    delay_ms: f64,
    behavior: TransitionBehavior,
    easing: String,
}

fn tokens_of(style: &ae_style::ComputedStyle, name: &str) -> Vec<ae_css::ComponentValue> {
    match style.get(name) {
        Some(PropertyValue::Tokens(tokens)) => tokens.clone(),
        Some(value) => parse_component_values_str(&value.serialize()),
        None => Vec::new(),
    }
}

/// Spec: CSS Transitions 2 §2.1. A property covered more than once uses the
/// last covering list entry; shorter sibling lists repeat.
fn display_config(style: &ae_style::ComputedStyle) -> Option<DisplayTransitionConfig> {
    let properties = parse_transition_property(&tokens_of(style, "transition-property")).ok()?;
    if properties.is_empty() {
        return None;
    }
    let mut covering = None;
    for (index, property) in properties.iter().enumerate() {
        let covers = match property {
            TransitionProperty::All => true,
            TransitionProperty::Name(name) => name == "display",
            TransitionProperty::None => false,
        };
        if covers {
            covering = Some(index);
        }
    }
    let index = covering?;
    let cycle = |list: &[ae_css::values::Time], index: usize| -> Option<ae_css::values::Time> {
        if list.is_empty() {
            return None;
        }
        Some(list[index % list.len()])
    };
    let durations = parse_transition_duration(&tokens_of(style, "transition-duration")).ok()?;
    let delays = parse_transition_delay(&tokens_of(style, "transition-delay")).ok()?;
    // Spec initial values: duration 0s, delay 0s, ease, normal.
    let duration_ms = cycle(&durations, index).map_or(0.0, ae_css::values::Time::to_millis);
    let delay_ms = cycle(&delays, index).map_or(0.0, ae_css::values::Time::to_millis);
    let behaviors = parse_transition_behavior(&tokens_of(style, "transition-behavior")).ok()?;
    let behavior = if behaviors.is_empty() {
        TransitionBehavior::Normal
    } else {
        behaviors[index % behaviors.len()]
    };
    let easings =
        parse_transition_timing_function(&tokens_of(style, "transition-timing-function")).ok()?;
    let easing_tokens = tokens_of(style, "transition-timing-function");
    let easing = if easings.is_empty() {
        "ease".to_owned()
    } else {
        // Serialize the covering list entry by re-splitting the source tokens.
        split_list_entry(&easing_tokens, index).unwrap_or_else(|| "ease".to_owned())
    };
    Some(DisplayTransitionConfig {
        duration_ms,
        delay_ms,
        behavior,
        easing,
    })
}

fn split_list_entry(values: &[ae_css::ComponentValue], wanted: usize) -> Option<String> {
    let mut parts: Vec<Vec<ae_css::ComponentValue>> = vec![Vec::new()];
    for value in values {
        if matches!(
            value,
            ae_css::ComponentValue::PreservedToken(ae_css::Token::Comma)
        ) {
            parts.push(Vec::new());
        } else if let Some(part) = parts.last_mut() {
            part.push(value.clone());
        }
    }
    if parts.is_empty() {
        return None;
    }
    let entry = &parts[wanted % parts.len()];
    let text = ae_css::parser::serialize_component_values(entry);
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn computed_display(style: &ae_style::ComputedStyle) -> String {
    match style.get("display") {
        Some(PropertyValue::Keyword(keyword)) => keyword.clone(),
        _ => "inline".to_owned(),
    }
}

/// Spec: CSS Transitions 2 §§2.4–2.5 and CSS Display 3 §2.7. Diff the natural
/// computed displays against per-element baselines, start or interrupt
/// transitions, and patch the running values into the finished map.
pub(crate) fn apply_display_transitions(document: &Document, map: &mut StyleMap) {
    let now = Instant::now();
    let nodes: Vec<NodeSlot> = map.style_nodes().collect();
    for node in nodes {
        let Some(style) = map.style(node) else {
            continue;
        };
        let natural = computed_display(style);
        let config = display_config(style);
        let update = document.with_transitions_mut(node, |state| {
            let baseline_changed = state
                .natural_display
                .as_deref()
                .is_some_and(|baseline| baseline != natural);
            if baseline_changed {
                // Interrupt any running transition only when the natural end
                // value itself moved; the transition retargets from the value
                // currently shown (CSS Transitions 2 §2.4 reversing semantics
                // are future work; a fresh start is the level-1 behavior).
                let start_value = state.active.as_ref().map_or_else(
                    || state.natural_display.clone().unwrap_or_default(),
                    |active| evaluate(active, now).unwrap_or_else(|| active.to.clone()),
                );
                state.active = None;
                // CSS Transitions 2 §3.1: an element whose before-change
                // display is `none` generates no boxes and captures no
                // before-change style, so no transition can start from it.
                if let Some(config) = &config
                    && config.duration_ms > 0.0
                    && config.behavior == TransitionBehavior::AllowDiscrete
                    && start_value != natural
                    && start_value != "none"
                {
                    state.active = Some(ActiveDisplayTransition {
                        from: start_value,
                        to: natural.clone(),
                        start: now,
                        duration_ms: config.duration_ms,
                        delay_ms: config.delay_ms,
                        easing: config.easing.clone(),
                    });
                }
            }
            state.natural_display = Some(natural.clone());
            let (value, finished) = if let Some(active) = &state.active {
                let value = evaluate(active, now);
                (value.clone(), value.is_none())
            } else {
                (None, false)
            };
            if finished {
                // Past the active phase: the end value applies directly.
                state.active = None;
            }
            value
        });
        let Ok(update) = update else {
            continue;
        };
        let Some(display) = update else {
            continue;
        };
        if let Some(slot) = map.styles.get_mut(&node) {
            let mut patched = (**slot).clone();
            patched
                .properties
                .insert("display".to_owned(), PropertyValue::Keyword(display));
            *slot = Arc::new(patched);
        }
    }
}

/// Spec: CSS Transitions 2 §2.3. Before the start of the active phase the
/// start value applies; inside, interpolation proceeds along the easing.
/// Returns `None` once the active phase has fully passed.
fn evaluate(active: &ActiveDisplayTransition, now: Instant) -> Option<String> {
    if active.duration_ms <= 0.0 {
        return None;
    }
    let elapsed = now.saturating_duration_since(active.start).as_secs_f64() * 1000.0;
    let input = (elapsed - active.delay_ms) / active.duration_ms;
    if input >= 1.0 {
        return None;
    }
    if input < 0.0 {
        return Some(active.from.clone());
    }
    let easing = ae_css::animation::parse_animation_timing_function(&parse_component_values_str(
        &active.easing,
    ))
    .ok()
    .and_then(|list| list.into_iter().next())
    .unwrap_or(ae_css::animation::EasingFunction::Ease);
    let progress = easing.evaluate(input);
    Some(interpolate_display(&active.from, &active.to, progress))
}
