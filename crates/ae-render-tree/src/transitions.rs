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
use ae_css::interpolate_display;
use ae_css::parser::parse_component_values_str;
use ae_css::transition::{
    TransitionBehavior, TransitionProperty, parse_transition_behavior, parse_transition_delay,
    parse_transition_duration, parse_transition_property, parse_transition_timing_function,
};
use ae_dom::{ActiveDisplayTransition, ActiveOpacityTransition, Document, PendingTransitionEnd};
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
pub(crate) fn apply_opacity_transitions(document: &Document, map: &mut StyleMap) {
    let now = document.transition_time_ms();
    let nodes: Vec<NodeSlot> = map.style_nodes().collect();
    for node in nodes {
        let Some(style) = map.style(node) else {
            continue;
        };
        let natural = computed_opacity(style);
        let config = opacity_config(style);
        let update = document.with_transitions_mut(node, |state| {
            if let Some(previous) = state.natural_opacity
                && previous.to_bits() != natural.to_bits()
            {
                // The end value moved: an already-completed transition still
                // queues its `transitionend`; a still-running one is
                // interrupted silently (CSS Transitions 2 §4; cancel events
                // are deferred work).
                let completed = state
                    .active_opacity
                    .as_ref()
                    .filter(|active| opacity_input(active, now) >= 1.0)
                    .map(|active| active.duration_ms);
                if let Some(duration_ms) = completed {
                    state.pending_events.push(pending_end(duration_ms));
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
