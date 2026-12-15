//! CSS Transitions Level 2 for the `display` and `opacity` longhands: lazy
//! state machines.
//!
//! Spec: CSS Transitions 2 §§2–4. A transition starts when an element's
//! natural computed value changes between style computations and the
//! after-change `transition-*` configuration covers the property. Because
//! `display` interpolates discretely, it is transitionable only with
//! `transition-behavior: allow-discrete`. `opacity` interpolates linearly
//! after easing (CSS Color 3 §3.2) and queues exactly one `transitionend`
//! completion per finished transition (CSS Transitions 2 §4).
//!
//! # Lazy evaluation model
//!
//! Every style computation is a fresh cascade in this engine, so the machines
//! diff natural (untransitioned) computed values against persistent
//! per-element baselines kept in [`ae_dom::ElementTransitions`]. The
//! interpolated value is patched into the finished [`StyleMap`] before
//! blockification, so layout, hit-testing, and CSSOM all observe the same
//! used value. Evaluation reads a clock at computation time: there is no
//! frame-driven tick — the host forces style computations at rendering
//! opportunities and drains queued `transitionend` events afterwards.
//!
//! # Clock split (documented)
//!
//! The `opacity` machine reads the host-driven document transition clock
//! ([`Document::transition_time_ms`]), so virtual-clock hosts (headless
//! pumping, deterministic tests) sample and complete transitions
//! deterministically. The `display` machine keeps reading the wall clock it
//! shipped with: its testharness lane is calibrated against wall-clock
//! sampling, and unifying the clocks is deferred until that lane is driven
//! by the document clock end to end. The split is confined to reading the
//! current time; start/interrupt/evaluate logic is otherwise parallel.

use std::sync::Arc;
use std::time::Instant;

use ae_base::NodeSlot;
use ae_css::animation::{AnimationName, AnimationPlayState};
use ae_css::interpolate_display;
use ae_css::parser::parse_component_values_str;
use ae_css::transition::{
    TransitionBehavior, TransitionProperty, parse_transition_behavior, parse_transition_delay,
    parse_transition_duration, parse_transition_property, parse_transition_timing_function,
};
use ae_dom::{
    ActiveCssAnimation, ActiveDisplayTransition, ActiveOpacityTransition, ActivePropertyTransition,
    AnimationEventKind, Document, PendingAnimationEvent, PendingTransitionEnd,
    PendingTransitionLifecycle, TransitionLifecycleKind,
};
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
            map.transitions_active = true;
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

/// One element's parsed after-change transition configuration for `opacity`.
#[derive(Debug, Clone)]
struct OpacityTransitionConfig {
    duration_ms: f64,
    delay_ms: f64,
    easing: ae_css::animation::EasingFunction,
}

/// Spec: CSS Transitions 2 §2.1. A property covered more than once uses the
/// last covering list entry; shorter sibling lists repeat.
fn opacity_config(style: &ae_style::ComputedStyle) -> Option<OpacityTransitionConfig> {
    let properties = parse_transition_property(&tokens_of(style, "transition-property")).ok()?;
    if properties.is_empty() {
        return None;
    }
    let mut covering = None;
    for (index, property) in properties.iter().enumerate() {
        let covers = match property {
            TransitionProperty::All => true,
            TransitionProperty::Name(name) => name == "opacity",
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
    // Absent longhands take initial values (empty lists below), so only a
    // present-but-malformed list rejects the configuration.
    let duration_tokens = tokens_of(style, "transition-duration");
    let durations = if duration_tokens.is_empty() {
        Vec::new()
    } else {
        parse_transition_duration(&duration_tokens).ok()?
    };
    let delay_tokens = tokens_of(style, "transition-delay");
    let delays = if delay_tokens.is_empty() {
        Vec::new()
    } else {
        parse_transition_delay(&delay_tokens).ok()?
    };
    // Spec initial values: duration 0s, delay 0s, ease.
    let duration_ms = cycle(&durations, index).map_or(0.0, ae_css::values::Time::to_millis);
    let delay_ms = cycle(&delays, index).map_or(0.0, ae_css::values::Time::to_millis);
    let easing_tokens = tokens_of(style, "transition-timing-function");
    let easings = if easing_tokens.is_empty() {
        Vec::new()
    } else {
        parse_transition_timing_function(&easing_tokens).ok()?
    };
    let easing = if easings.is_empty() {
        ae_css::animation::EasingFunction::Ease
    } else {
        easings[index % easings.len()].clone()
    };
    Some(OpacityTransitionConfig {
        duration_ms: if duration_ms.is_finite() {
            duration_ms
        } else {
            0.0
        },
        delay_ms: if delay_ms.is_finite() { delay_ms } else { 0.0 },
        easing,
    })
}

/// The natural computed `opacity`, clamped to `[0, 1]`.
///
/// Spec: CSS Color Level 3 §3.2 (opacity is clamped to `[0, 1]`; initial `1`).
/// Computed values already clamp; the defensive clamp keeps untrusted token
/// streams (which compute to non-numeric forms) at the initial value.
fn computed_opacity(style: &ae_style::ComputedStyle) -> f64 {
    match style.get("opacity") {
        Some(PropertyValue::Number(value)) if value.is_finite() => value.clamp(0.0, 1.0),
        Some(PropertyValue::Percentage(value)) if value.is_finite() => {
            (value / 100.0).clamp(0.0, 1.0)
        }
        _ => 1.0,
    }
}

/// Spec: CSS Transitions 2 §§2.4–2.5 and §4. Diff the natural computed
/// opacities against per-element baselines on the document transition clock,
/// start or interrupt transitions, patch interpolated values into the
/// finished map, and queue one `transitionend` completion per finished
/// transition. Interrupted transitions queue nothing (`transitioncancel` is
/// deferred); a transition that already completed by the time its end value
/// changes again still queues its completion exactly once.
#[allow(clippy::too_many_lines)]
pub(crate) fn apply_opacity_transitions(document: &Document, map: &mut StyleMap) {
    let now = document.transition_time_ms();
    let nodes: Vec<NodeSlot> = map.style_nodes().collect();
    for node in nodes {
        let Some(style) = map.style(node) else {
            continue;
        };
        let after_display = computed_display(style);
        let natural = computed_opacity(style);
        let config = opacity_config(style);
        let update = document.with_transitions_mut(node, |state| {
            if after_display == "none" {
                if let Some(cancelled) = state.active_opacity.take() {
                    let elapsed_ms = (now - cancelled.start_ms - cancelled.delay_ms)
                        .clamp(0.0, cancelled.duration_ms);
                    state
                        .pending_transition_lifecycle
                        .push(PendingTransitionLifecycle {
                            kind: TransitionLifecycleKind::Cancel,
                            property: "opacity".to_owned(),
                            elapsed_seconds: elapsed_ms / 1000.0,
                            pseudo_element: String::new(),
                        });
                }
                state.natural_opacity = None;
                return None;
            }
            if let Some(previous) = state.natural_opacity
                && previous.to_bits() != natural.to_bits()
            {
                let completed = state
                    .active_opacity
                    .as_ref()
                    .filter(|active| opacity_input(active, now) >= 1.0)
                    .map(|active| active.duration_ms);
                if let Some(duration_ms) = completed {
                    state.pending_events.push(pending_end(duration_ms));
                } else if let Some(cancelled) = state.active_opacity.as_ref() {
                    let elapsed_ms = (now - cancelled.start_ms - cancelled.delay_ms)
                        .clamp(0.0, cancelled.duration_ms);
                    state
                        .pending_transition_lifecycle
                        .push(PendingTransitionLifecycle {
                            kind: TransitionLifecycleKind::Cancel,
                            property: "opacity".to_owned(),
                            elapsed_seconds: elapsed_ms / 1000.0,
                            pseudo_element: String::new(),
                        });
                }
                let start_value = state
                    .active_opacity
                    .as_ref()
                    .map_or(previous, |active| evaluate_opacity(active, now));
                state.active_opacity = None;
                if let Some(config) = &config
                    && config.duration_ms > 0.0
                    && start_value.to_bits() != natural.to_bits()
                {
                    let init_elapsed_s =
                        ((-config.delay_ms).clamp(0.0, config.duration_ms)) / 1000.0;
                    state
                        .pending_transition_lifecycle
                        .push(PendingTransitionLifecycle {
                            kind: TransitionLifecycleKind::Run,
                            property: "opacity".to_owned(),
                            elapsed_seconds: init_elapsed_s,
                            pseudo_element: String::new(),
                        });
                    if config.delay_ms <= 0.0 {
                        state
                            .pending_transition_lifecycle
                            .push(PendingTransitionLifecycle {
                                kind: TransitionLifecycleKind::Start,
                                property: "opacity".to_owned(),
                                elapsed_seconds: init_elapsed_s,
                                pseudo_element: String::new(),
                            });
                    }
                    state.active_opacity = Some(ActiveOpacityTransition {
                        from: start_value,
                        to: natural,
                        start_ms: now,
                        duration_ms: config.duration_ms,
                        delay_ms: config.delay_ms,
                        easing: ae_css::transition::serialize_easing_function(&config.easing),
                    });
                }
            }
            state.natural_opacity = Some(natural);
            // Clear before enqueueing so no later computation can queue the
            // same completion twice (exactly-once, CSS Transitions 2 §4).
            let active = state.active_opacity.take();
            let mut patched = None;
            if let Some(active) = active {
                if opacity_input(&active, now) >= 1.0 {
                    state.pending_events.push(pending_end(active.duration_ms));
                } else {
                    patched = Some(evaluate_opacity(&active, now));
                    state.active_opacity = Some(active);
                }
            }
            patched
        });
        let Ok(Some(value)) = update else {
            continue;
        };
        if let Some(slot) = map.styles.get_mut(&node) {
            let mut patched = (**slot).clone();
            patched
                .properties
                .insert("opacity".to_owned(), PropertyValue::Number(value));
            *slot = Arc::new(patched);
            map.transitions_active = true;
        }
    }
}

fn pending_end(duration_ms: f64) -> PendingTransitionEnd {
    PendingTransitionEnd {
        property: "opacity".to_owned(),
        // Spec: CSS Transitions 2 §4 — elapsedTime is the active-phase
        // duration in seconds, delay excluded.
        elapsed_seconds: duration_ms / 1000.0,
        pseudo_element: String::new(),
    }
}

/// Active-phase input progress: `0` at the end of the delay, `1` at the end
/// of the active phase (CSS Transitions 2 §2.3).
fn opacity_input(active: &ActiveOpacityTransition, now_ms: f64) -> f64 {
    (now_ms - active.start_ms - active.delay_ms) / active.duration_ms
}

/// Spec: CSS Transitions 2 §2.3 and CSS Color 3 §3.2. Before the active
/// phase the start value applies; inside, opacity interpolates linearly
/// along the eased progress (a `step-start` easing therefore shows the end
/// value throughout the active phase).
fn evaluate_opacity(active: &ActiveOpacityTransition, now_ms: f64) -> f64 {
    let input = opacity_input(active, now_ms);
    if input < 0.0 {
        return active.from;
    }
    if input >= 1.0 {
        return active.to;
    }
    let easing = ae_css::animation::parse_animation_timing_function(&parse_component_values_str(
        &active.easing,
    ))
    .ok()
    .and_then(|list| list.into_iter().next())
    .unwrap_or(ae_css::animation::EasingFunction::Ease);
    let mut progress = easing.evaluate(input);
    if !progress.is_finite() {
        progress = input;
    }
    let value = active.from + (active.to - active.from) * progress;
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        active.from
    }
}

fn is_non_transitionable_longhand(name: &str) -> bool {
    name == "opacity"
        || name == "display"
        || name.starts_with("transition")
        || name.starts_with("animation")
        || name.starts_with("--")
}

fn generic_transition_timing(
    properties: &[TransitionProperty],
    durations: &[ae_css::values::Time],
    delays: &[ae_css::values::Time],
    prop_name: &str,
) -> Option<(f64, f64)> {
    if properties.is_empty() {
        return None;
    }
    let mut covering = None;
    for (index, property) in properties.iter().enumerate() {
        let covers = match property {
            TransitionProperty::All => true,
            TransitionProperty::Name(name) => name == prop_name,
            TransitionProperty::None => false,
        };
        if covers {
            covering = Some(index);
        }
    }
    let index = covering?;
    let duration_ms = if durations.is_empty() {
        0.0
    } else {
        durations[index % durations.len()].to_millis()
    };
    let delay_ms = if delays.is_empty() {
        0.0
    } else {
        delays[index % delays.len()].to_millis()
    };
    let duration_ms = if duration_ms.is_finite() && duration_ms >= 0.0 {
        duration_ms
    } else {
        0.0
    };
    let delay_ms = if delay_ms.is_finite() { delay_ms } else { 0.0 };
    (duration_ms + delay_ms > 0.0).then_some((duration_ms, delay_ms))
}

/// Spec: CSS Transitions 2 §§2.4–2.5, §4. Track transitions for non-`opacity`,
/// non-`display` longhands on the document transition clock and queue one
/// `transitionend` completion per finished transition.
#[allow(clippy::too_many_lines)]
pub(crate) fn apply_property_transitions(document: &Document, map: &mut StyleMap) {
    let now = document.transition_time_ms();
    let nodes: Vec<NodeSlot> = map.style_nodes().collect();
    for node in nodes {
        let Some(style) = map.style(node) else {
            continue;
        };
        let after_display = computed_display(style);
        let prop_tokens = tokens_of(style, "transition-property");
        let properties = if prop_tokens.is_empty() {
            vec![TransitionProperty::All]
        } else {
            parse_transition_property(&prop_tokens).unwrap_or_default()
        };
        let dur_tokens = tokens_of(style, "transition-duration");
        let durations = if dur_tokens.is_empty() {
            Vec::new()
        } else {
            parse_transition_duration(&dur_tokens).unwrap_or_default()
        };
        let del_tokens = tokens_of(style, "transition-delay");
        let delays = if del_tokens.is_empty() {
            Vec::new()
        } else {
            parse_transition_delay(&del_tokens).unwrap_or_default()
        };
        let mut current_props = std::collections::HashMap::new();
        for (name, val) in &style.properties {
            if !is_non_transitionable_longhand(name) {
                current_props.insert(name.clone(), val.serialize());
            }
        }
        let any_running = document.with_transitions_mut(node, |state| {
            if after_display == "none" {
                let mut cancelled_keys: Vec<String> =
                    state.active_properties.keys().cloned().collect();
                cancelled_keys.sort();
                for key in cancelled_keys {
                    if let Some(cancelled) = state.active_properties.remove(&key) {
                        let elapsed_ms = (now - cancelled.start_ms - cancelled.delay_ms)
                            .clamp(0.0, cancelled.duration_ms);
                        state
                            .pending_transition_lifecycle
                            .push(PendingTransitionLifecycle {
                                kind: TransitionLifecycleKind::Cancel,
                                property: key,
                                elapsed_seconds: elapsed_ms / 1000.0,
                                pseudo_element: String::new(),
                            });
                    }
                }
                state.natural_properties.clear();
                return false;
            }
            if !state.natural_properties.is_empty() {
                let mut all_keys: Vec<String> = current_props.keys().cloned().collect();
                for old_k in state.natural_properties.keys() {
                    if !current_props.contains_key(old_k) {
                        all_keys.push(old_k.clone());
                    }
                }
                all_keys.sort();
                for key in all_keys {
                    let prev = state
                        .natural_properties
                        .get(&key)
                        .cloned()
                        .unwrap_or_default();
                    let next = current_props.get(&key).cloned().unwrap_or_default();
                    if prev != next {
                        if let Some(done) = state.active_properties.remove(&key) {
                            if now >= done.start_ms + done.delay_ms + done.duration_ms {
                                state.pending_events.push(PendingTransitionEnd {
                                    property: key.clone(),
                                    elapsed_seconds: done.duration_ms / 1000.0,
                                    pseudo_element: String::new(),
                                });
                            } else {
                                let elapsed_ms = (now - done.start_ms - done.delay_ms)
                                    .clamp(0.0, done.duration_ms);
                                state.pending_transition_lifecycle.push(
                                    PendingTransitionLifecycle {
                                        kind: TransitionLifecycleKind::Cancel,
                                        property: key.clone(),
                                        elapsed_seconds: elapsed_ms / 1000.0,
                                        pseudo_element: String::new(),
                                    },
                                );
                            }
                        }
                        if let Some((duration_ms, delay_ms)) =
                            generic_transition_timing(&properties, &durations, &delays, &key)
                        {
                            let init_elapsed_s = ((-delay_ms).clamp(0.0, duration_ms)) / 1000.0;
                            state
                                .pending_transition_lifecycle
                                .push(PendingTransitionLifecycle {
                                    kind: TransitionLifecycleKind::Run,
                                    property: key.clone(),
                                    elapsed_seconds: init_elapsed_s,
                                    pseudo_element: String::new(),
                                });
                            if delay_ms <= 0.0 {
                                state.pending_transition_lifecycle.push(
                                    PendingTransitionLifecycle {
                                        kind: TransitionLifecycleKind::Start,
                                        property: key.clone(),
                                        elapsed_seconds: init_elapsed_s,
                                        pseudo_element: String::new(),
                                    },
                                );
                            }
                            state.active_properties.insert(
                                key,
                                ActivePropertyTransition {
                                    from: prev,
                                    to: next,
                                    start_ms: now,
                                    duration_ms,
                                    delay_ms,
                                },
                            );
                        }
                    }
                }
            }
            state.natural_properties = current_props;
            let mut completed_keys = Vec::new();
            for (key, active) in &state.active_properties {
                if now >= active.start_ms + active.delay_ms + active.duration_ms {
                    completed_keys.push((key.clone(), active.duration_ms));
                }
            }
            completed_keys.sort_by(|a, b| a.0.cmp(&b.0));
            for (key, duration_ms) in completed_keys {
                state.active_properties.remove(&key);
                state.pending_events.push(PendingTransitionEnd {
                    property: key,
                    elapsed_seconds: duration_ms / 1000.0,
                    pseudo_element: String::new(),
                });
            }
            !state.active_properties.is_empty()
        });
        if any_running == Ok(true) {
            map.transitions_active = true;
        }
    }
}

/// Spec: CSS Animations 1 §4.2. Track `@keyframes` animation lifecycles per
/// element on the document transition clock and queue `animationstart`,
/// `animationiteration`, `animationend`, and `animationcancel` events.
#[allow(clippy::too_many_lines)]
pub(crate) fn apply_css_animation_events(document: &Document, map: &mut StyleMap) {
    let now = document.transition_time_ms();
    let nodes: Vec<NodeSlot> = map.style_nodes().collect();
    for node in nodes {
        let Some(style) = map.style(node) else {
            continue;
        };
        let active_names = if computed_display(style) == "none" {
            Vec::new()
        } else {
            style.active_animations.clone()
        };
        let timings = if active_names.is_empty() {
            Vec::new()
        } else {
            ae_style::resolved_animation_timings(style)
        };
        let still_running = document.with_transitions_mut(node, |state| {
            let removed: Vec<String> = state
                .active_animations
                .keys()
                .filter(|name| !active_names.contains(name))
                .cloned()
                .collect();
            for name in removed {
                if let Some(old) = state.active_animations.remove(&name)
                    && old.started
                    && !old.finished
                {
                    let elapsed_ms = (now - old.start_ms - old.delay_ms).max(0.0);
                    state.pending_animation_events.push(PendingAnimationEvent {
                        kind: AnimationEventKind::Cancel,
                        animation_name: name,
                        elapsed_seconds: elapsed_ms / 1000.0,
                        pseudo_element: String::new(),
                    });
                }
            }
            let mut running_any = false;
            for name in &active_names {
                let timing = timings.iter().rev().find(
                    |item| matches!(&item.name, AnimationName::Named(n) if n.as_str() == name),
                );
                let (duration_ms, delay_ms, iterations, paused) = match timing {
                    Some(t) => (
                        t.duration.to_millis().max(0.0),
                        t.delay.to_millis(),
                        t.iteration_count.finite().unwrap_or(f64::INFINITY),
                        t.play_state == AnimationPlayState::Paused,
                    ),
                    None => (0.0, 0.0, 1.0, false),
                };
                let anim =
                    state
                        .active_animations
                        .entry(name.clone())
                        .or_insert(ActiveCssAnimation {
                            start_ms: now,
                            duration_ms,
                            delay_ms,
                            iterations,
                            started: false,
                            last_iteration: 0,
                            finished: false,
                        });
                anim.duration_ms = duration_ms;
                anim.delay_ms = delay_ms;
                anim.iterations = iterations;
                if paused {
                    if !anim.finished {
                        running_any = true;
                    }
                    continue;
                }
                let elapsed = (now - anim.start_ms) - anim.delay_ms;
                let active_duration = if anim.duration_ms <= 0.0 || anim.iterations <= 0.0 {
                    0.0
                } else if anim.iterations.is_infinite() {
                    f64::INFINITY
                } else {
                    anim.duration_ms * anim.iterations
                };
                if elapsed >= 0.0 {
                    if !anim.started {
                        anim.started = true;
                        let start_elapsed_ms = (-anim.delay_ms).max(0.0).min(active_duration);
                        state.pending_animation_events.push(PendingAnimationEvent {
                            kind: AnimationEventKind::Start,
                            animation_name: name.clone(),
                            elapsed_seconds: if start_elapsed_ms.is_finite() {
                                start_elapsed_ms / 1000.0
                            } else {
                                0.0
                            },
                            pseudo_element: String::new(),
                        });
                        if anim.duration_ms > 0.0 && elapsed < active_duration {
                            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                            {
                                anim.last_iteration = (elapsed / anim.duration_ms).floor() as u64;
                            }
                        }
                    } else if !anim.finished && anim.duration_ms > 0.0 && elapsed < active_duration
                    {
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let current_iter = (elapsed / anim.duration_ms).floor() as u64;
                        if current_iter > anim.last_iteration {
                            anim.last_iteration = current_iter;
                            #[allow(clippy::cast_precision_loss)]
                            let iter_elapsed = (current_iter as f64 * anim.duration_ms) / 1000.0;
                            state.pending_animation_events.push(PendingAnimationEvent {
                                kind: AnimationEventKind::Iteration,
                                animation_name: name.clone(),
                                elapsed_seconds: iter_elapsed,
                                pseudo_element: String::new(),
                            });
                        }
                    }
                    if !anim.finished && elapsed >= active_duration {
                        anim.finished = true;
                        state.pending_animation_events.push(PendingAnimationEvent {
                            kind: AnimationEventKind::End,
                            animation_name: name.clone(),
                            elapsed_seconds: if active_duration.is_finite() {
                                active_duration / 1000.0
                            } else {
                                0.0
                            },
                            pseudo_element: String::new(),
                        });
                    }
                }
                if !anim.finished {
                    running_any = true;
                }
            }
            running_any
        });
        if still_running == Ok(true) {
            map.transitions_active = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use ae_base::NodeSlot;
    use ae_dom::{Document, PendingTransitionEnd};

    use crate::RenderTree;

    type TestResult = Result<(), Box<dyn Error>>;

    fn styled_document(style: &str) -> Result<(Document, NodeSlot), Box<dyn Error>> {
        let mut document = Document::new()?;
        let root = document.root();
        let node = document.create_element("div")?;
        document.append_child(root, node)?;
        document.set_attribute(node, "style", style)?;
        Ok((document, node))
    }

    fn set_opacity(
        document: &mut Document,
        node: NodeSlot,
        base_style: &str,
        opacity: &str,
    ) -> Result<(), Box<dyn Error>> {
        document.set_attribute(node, "style", &format!("{base_style} opacity: {opacity}"))?;
        Ok(())
    }

    fn computed_opacity(document: &Document, node: NodeSlot) -> Result<f64, Box<dyn Error>> {
        let styles = RenderTree::build(document);
        let style = styles.style(node).ok_or("missing style")?;
        match style.get("opacity") {
            Some(ae_style::PropertyValue::Number(value)) => Ok(*value),
            other => Err(format!("unexpected opacity value: {other:?}").into()),
        }
    }

    /// Spec: CSS Transitions 2 §§2.3–2.5, §4. On the document clock a linear
    /// opacity transition interpolates, finishes exactly at its duration, and
    /// queues one pending end whose elapsed time excludes delay.
    #[test]
    fn opacity_transition_interpolates_and_finishes_exactly_once() -> TestResult {
        let base = "transition-property: opacity; transition-duration: 100ms; \
                    transition-timing-function: linear;";
        let (mut document, node) = styled_document(&format!("{base} opacity: 1"))?;
        document.set_transition_time_ms(1000.0);
        assert_eq!(computed_opacity(&document, node)?, 1.0);

        set_opacity(&mut document, node, base, "0")?;
        // Start computation at t=1000: linear input 0 shows the start value.
        assert_eq!(computed_opacity(&document, node)?, 1.0);
        assert_eq!(document.drain_pending_transition_events().len(), 0);
        assert!(document.has_active_transitions());

        document.set_transition_time_ms(1050.0);
        assert_eq!(computed_opacity(&document, node)?, 0.5);
        assert_eq!(document.drain_pending_transition_events().len(), 0);

        document.set_transition_time_ms(1100.0);
        assert_eq!(computed_opacity(&document, node)?, 0.0);
        assert!(!document.has_active_transitions());
        assert_eq!(
            document.drain_pending_transition_events(),
            vec![(
                node,
                PendingTransitionEnd {
                    property: "opacity".to_owned(),
                    elapsed_seconds: 0.1,
                    pseudo_element: String::new(),
                },
            )]
        );
        // Exactly once: later computations queue nothing more.
        document.set_transition_time_ms(1200.0);
        assert_eq!(computed_opacity(&document, node)?, 0.0);
        assert_eq!(document.drain_pending_transition_events().len(), 0);
        Ok(())
    }

    /// Spec: CSS Transitions 2 §2.3. `step-start` jumps to the end value for
    /// the whole active phase, then completes once.
    #[test]
    fn opacity_step_start_jumps_to_end_value() -> TestResult {
        let base = "transition-property: opacity; transition-duration: 100ms; \
                    transition-timing-function: step-start;";
        let (mut document, node) = styled_document(&format!("{base} opacity: 1"))?;
        document.set_transition_time_ms(1000.0);
        assert_eq!(computed_opacity(&document, node)?, 1.0);
        set_opacity(&mut document, node, base, "0.2")?;
        let stepped = computed_opacity(&document, node)?;
        assert!(
            (stepped - 0.2).abs() < 1e-9,
            "step-start shows end value, got {stepped}"
        );
        assert_eq!(document.drain_pending_transition_events().len(), 0);
        document.set_transition_time_ms(1100.0);
        assert_eq!(computed_opacity(&document, node)?, 0.2);
        let drained = document.drain_pending_transition_events();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].1.elapsed_seconds, 0.1);
        Ok(())
    }

    /// Spec: CSS Transitions 2 §2.3, §4. During the delay the start value
    /// applies, and `elapsedTime` excludes the delay.
    #[test]
    fn opacity_delay_holds_start_value_and_excludes_elapsed() -> TestResult {
        let base = "transition-property: opacity; transition-duration: 100ms; \
                    transition-delay: 50ms; transition-timing-function: linear;";
        let (mut document, node) = styled_document(&format!("{base} opacity: 1"))?;
        document.set_transition_time_ms(1000.0);
        assert_eq!(computed_opacity(&document, node)?, 1.0);
        set_opacity(&mut document, node, base, "0")?;
        // Start computation at t=1000, still inside the 50ms delay.
        assert_eq!(computed_opacity(&document, node)?, 1.0);
        document.set_transition_time_ms(1025.0);
        assert_eq!(computed_opacity(&document, node)?, 1.0);
        document.set_transition_time_ms(1100.0);
        // 50ms delay + 50ms active = halfway through the active phase.
        assert_eq!(computed_opacity(&document, node)?, 0.5);
        document.set_transition_time_ms(1150.0);
        assert_eq!(computed_opacity(&document, node)?, 0.0);
        let drained = document.drain_pending_transition_events();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].1.elapsed_seconds, 0.1);
        Ok(())
    }

    /// Interruption retargets from the shown value and the interrupted
    /// transition queues no completion; only the retargeted one ends.
    #[test]
    fn opacity_interruption_retargets_without_event() -> TestResult {
        let base = "transition-property: opacity; transition-duration: 100ms; \
                    transition-timing-function: linear;";
        let (mut document, node) = styled_document(&format!("{base} opacity: 1"))?;
        document.set_transition_time_ms(1000.0);
        assert_eq!(computed_opacity(&document, node)?, 1.0);
        set_opacity(&mut document, node, base, "0")?;
        assert_eq!(computed_opacity(&document, node)?, 1.0);

        document.set_transition_time_ms(1050.0);
        set_opacity(&mut document, node, base, "0.4")?;
        // Shown value at interruption is 0.5; the new transition starts there.
        assert_eq!(computed_opacity(&document, node)?, 0.5);
        assert_eq!(document.drain_pending_transition_events().len(), 0);

        document.set_transition_time_ms(1100.0);
        assert_eq!(computed_opacity(&document, node)?, 0.45);
        document.set_transition_time_ms(1150.0);
        assert_eq!(computed_opacity(&document, node)?, 0.4);
        let drained = document.drain_pending_transition_events();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].1.elapsed_seconds, 0.1);
        Ok(())
    }
}
