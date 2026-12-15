//! `@starting-style` cascade for transition-start computed values.
//!
//! Spec: CSS Transitions Level 2 §3.3 (defining before-change style: the `@starting-style`
//! rule). The starting style for an element is the after-change style with `@starting-style`
//! rules applied *in addition*. Rules inside the grouping rule cascade like any other
//! grouped style rule and introduce no new ordering, so a matching starting declaration can
//! still lose to an outside declaration. Starting rules never contribute to the after-change
//! style, and the starting style inherits from the parent's after-change style just like the
//! after-change style does.
//!
//! The cascade machinery itself lives in [`crate::cascade`]; this module identifies the
//! declarations that belong to `@starting-style`, orders them against the ordinary
//! declarations that produced the after-change style, and overlays the winners on that style.

// The starting-style pass mirrors the resolver's custom-property / cascade-wide / rollback
// pipeline in spec order; splitting it further would scatter that order.
#![allow(clippy::too_many_lines)]

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};

use ae_css::color::Rgba;
use ae_css::parser::{ComponentValue, RawDeclaration, trim_whitespace_slice};
use ae_css::stylesheet::{CompiledStyleRule, RuleCondition, Stylesheet};
use ae_css::tokenizer::Token;

use crate::cascade::{
    CascadeInput, CascadeOrigin, cascade_property_key, deferred_shorthand, expand_shorthands,
};
use crate::computed::{
    ComputedStyle, CustomProperties, PropertyValue, compute_value, initial_value,
    is_inherited_property, substitute_var,
};
use crate::properties::validate_declaration_value;
use crate::resolver::compute_custom_properties;

type CustomMap = HashMap<String, Vec<ComponentValue>>;

/// Transition-start computed values for one element.
///
/// Spec: CSS Transitions Level 2 §3.3. The [`style`](Self::style) is compared with the
/// after-change style to start transitions when the element has no before-change style
/// (it was newly rendered, or its `display` changed from `none`).
#[derive(Debug, Clone, PartialEq)]
pub struct StartingStyle {
    /// Computed style to use as the before-change style for the first style change event.
    pub style: ComputedStyle,
    /// Longhand and custom-property names whose starting value differs from the
    /// after-change style. Only these properties can produce a transition; the
    /// `transition-property` filter is applied later by the transitions engine.
    pub changed_properties: BTreeSet<String>,
}

impl StartingStyle {
    /// Whether the starting style differs from the after-change style on any property.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        !self.changed_properties.is_empty()
    }
}

/// Whether a compiled style rule was written inside `@starting-style`.
///
/// Spec: CSS Transitions Level 2 §3.3 — the rule's declarations only establish values to
/// transition from; they never participate in the after-change style.
#[must_use]
pub fn rule_is_starting_style(rule: &CompiledStyleRule) -> bool {
    rule.conditions
        .iter()
        .any(|condition| matches!(condition, RuleCondition::StartingStyle))
}

/// Compiled style rules originating inside `@starting-style`, in document order.
///
/// Media/supports/container conditions wrapping the grouping rule are preserved on each
/// rule's `conditions`, so callers must still evaluate them (and match the selectors)
/// before using the declarations.
#[must_use]
pub fn starting_style_rules(sheet: &Stylesheet) -> Vec<&CompiledStyleRule> {
    sheet
        .style_rules
        .iter()
        .filter(|rule| rule_is_starting_style(rule))
        .collect()
}

/// Computes the starting style for an element without a before-change style.
///
/// `after_change` is the element's computed style from the ordinary cascade (the resolver
/// already excludes `@starting-style` declarations from it). `ordinary` must be the same
/// declarations that produced `after_change`, including the style attribute: starting
/// declarations introduce no new cascade ordering, so they are ordered against those
/// declarations exactly as any other grouped rule would be. `starting` holds the matching
/// declarations from [`starting_style_rules`], carrying the normal cascade metadata
/// (origin, layer position, specificity, proximity, order).
///
/// Spec: CSS Transitions Level 2 §3.3, CSS Cascade Level 5 §6.1 (ordering) and §4
/// (shorthand expansion), CSS Custom Properties Level 1 §3 (substitution).
#[must_use]
pub fn compute_starting_style(
    after_change: &ComputedStyle,
    parent_after_change: Option<&ComputedStyle>,
    ordinary: &[CascadeInput],
    starting: &[CascadeInput],
) -> StartingStyle {
    let mut entries = Vec::new();
    expand_inputs(ordinary, false, &mut entries);
    expand_inputs(starting, true, &mut entries);

    if entries.is_empty() {
        return StartingStyle {
            style: after_change.clone(),
            changed_properties: BTreeSet::new(),
        };
    }

    let after_custom = after_change.custom_properties.clone();

    // Pass 1: custom properties. Starting declarations may reference them with `var()`, so
    // they are resolved before any longhand value is computed (§3.3 + Custom Properties 1 §3).
    let custom_resolution = resolve_custom_winners(&entries, parent_after_change, &after_custom);
    let mut custom_base = after_custom.clone();
    for name in &custom_resolution.removals {
        custom_base.remove(name);
    }
    let custom = compute_custom_properties(&custom_base, &custom_resolution.overrides);

    // Pass 2: pending `var()` shorthands gain their longhand shape only now.
    let mut had_invalid_var = false;
    let entries = expand_deferred_shorthands(entries, &after_custom, &custom, &mut had_invalid_var);

    // Pass 3: final cascade across ordinary and starting declarations. Only a winning
    // starting declaration overrides the after-change value; the after-change style already
    // contains every ordinary winner (CSS Transitions 2 §3.3).
    let winners = cascade_winners(&entries);
    let mut style = after_change.clone();
    style.custom_properties.clone_from(&custom);
    let mut changed_properties = BTreeSet::new();

    for winner in &winners {
        if !winner.starting {
            continue;
        }
        let raw_name = &winner.input.declaration.name;
        if raw_name.starts_with("--") {
            continue;
        }
        let name = raw_name.to_ascii_lowercase();
        let outcome = resolve_standard(
            &name,
            &winner.input,
            &entries,
            parent_after_change,
            after_change,
            &after_custom,
            &custom,
            &mut had_invalid_var,
        );
        match outcome {
            ValueOutcome::Keep => {}
            ValueOutcome::Remove => {
                style.properties.remove(&name);
            }
            ValueOutcome::Set(value) => {
                style.properties.insert(name.clone(), value);
            }
        }
        if style.properties.get(&name) != after_change.properties.get(&name) {
            changed_properties.insert(name);
        }
    }

    for name in custom_resolution.changed_keys {
        if custom.get(&name) != after_custom.get(&name) {
            changed_properties.insert(name);
        }
    }

    // Spec: CSS Color Level 4 §4.4 — `color: currentcolor` behaves as `color: inherit`, and
    // `currentcolor` in any other property computes to the element's own `color`.
    if matches!(
        style.get("color"),
        Some(PropertyValue::Keyword(keyword)) if keyword == "currentcolor"
    ) {
        let color = parent_after_change
            .and_then(|parent| match parent.get("color") {
                Some(PropertyValue::Color(color)) => Some(*color),
                _ => None,
            })
            .unwrap_or_else(|| Rgba::from_u8(0, 0, 0, 255));
        style
            .properties
            .insert("color".to_owned(), PropertyValue::Color(color));
    } else if let Some(PropertyValue::DynamicColor(dynamic)) = style.get("color").cloned() {
        // A dynamic `color` property itself resolves against the inherited
        // color (CSS Color 4 §4.4 treats `currentcolor` there as `inherit`).
        let inherited = parent_after_change
            .and_then(|parent| match parent.get("color") {
                Some(PropertyValue::Color(color)) => Some(*color),
                _ => None,
            })
            .unwrap_or_else(|| Rgba::from_u8(0, 0, 0, 255));
        style.properties.insert(
            "color".to_owned(),
            PropertyValue::Color(dynamic.resolve(inherited, false)),
        );
    }
    // Used-value model (see resolver Pass 4): only the `color` property
    // itself freezes here; other dynamics stay live for the paint-time
    // resolution against each element's own color. A bare `currentcolor`
    // keyword becomes an explicit dynamic for uniform handling downstream.
    for (name, value) in &mut style.properties {
        if name != "color"
            && matches!(value, PropertyValue::Keyword(keyword) if keyword == "currentcolor")
        {
            *value = PropertyValue::DynamicColor(ae_css::color::CssColor::CurrentColor);
        }
    }

    style.had_invalid_var = after_change.had_invalid_var || had_invalid_var;

    StartingStyle {
        style,
        changed_properties,
    }
}

/// One matched declaration tagged with whether it came from `@starting-style`.
#[derive(Debug, Clone)]
struct TaggedInput {
    input: CascadeInput,
    starting: bool,
}

/// Monotonic candidate pool for one `revert`/`revert-layer` chain.
type RollbackPool<'a> = Option<Vec<&'a TaggedInput>>;

/// Expands shorthands and validates every declaration in one input set.
///
/// Spec: CSS Cascade Level 5 §4 — expansion happens before the cascade, and an invalid
/// component drops the whole shorthand. Values containing `var()` stay deferred until the
/// substituted shape is known (CSS Custom Properties Level 1 §3.2).
fn expand_inputs(inputs: &[CascadeInput], starting: bool, out: &mut Vec<TaggedInput>) {
    for input in inputs {
        let from_all = input.declaration.name.eq_ignore_ascii_case("all");
        for declaration in expand_shorthands(std::slice::from_ref(&input.declaration)) {
            if !validate_declaration_value(&declaration.name, &declaration.value) {
                continue;
            }
            let deferred = input.deferred_shorthand.or_else(|| {
                if crate::properties::contains_var_reference_pub(&declaration.value) {
                    deferred_shorthand(&declaration.name)
                } else {
                    None
                }
            });
            let mut next = input.clone();
            next.declaration = declaration;
            next.css_wide_only |= from_all;
            next.deferred_shorthand = deferred;
            out.push(TaggedInput {
                input: next,
                starting,
            });
        }
    }
}

/// Highest-precedence entry per cascade property key, preserving either tag.
///
/// Spec: CSS Cascade Level 5 §6.1 — origin/importance, element-attached, layer position,
/// specificity, scope proximity, then order of appearance. `order` is unique per
/// declaration run, so `>=` replacement cannot depend on unstable input ordering.
fn cascade_winners(entries: &[TaggedInput]) -> Vec<&TaggedInput> {
    let mut winners: Vec<&TaggedInput> = Vec::new();
    for entry in entries {
        let key = cascade_property_key(&entry.input.declaration.name);
        if let Some(index) = winners
            .iter()
            .position(|winner| cascade_property_key(&winner.input.declaration.name) == key)
        {
            if entry.input.compare_precedence(&winners[index].input) != Ordering::Less {
                winners[index] = entry;
            }
        } else {
            winners.push(entry);
        }
    }
    winners
}

/// Highest-precedence entry for one cascade key among `entries`.
fn cascade_winner_for<'a>(entries: &'a [TaggedInput], key: &str) -> Option<&'a TaggedInput> {
    let mut best: Option<&TaggedInput> = None;
    for entry in entries {
        if cascade_property_key(&entry.input.declaration.name) != key {
            continue;
        }
        if best
            .is_none_or(|current| entry.input.compare_precedence(&current.input) != Ordering::Less)
        {
            best = Some(entry);
        }
    }
    best
}

/// A resolved custom-property value.
enum CustomValue {
    /// The after-change value already has the correct computed value.
    Keep,
    /// The property is guaranteed-invalid in the starting style.
    Remove,
    /// Specified tokens to substitute against the merged custom map.
    Tokens(Vec<ComponentValue>),
}

/// Custom-property overrides produced by winning starting declarations.
struct CustomResolution {
    overrides: CustomMap,
    removals: Vec<String>,
    changed_keys: Vec<String>,
}

/// Resolves every custom property whose combined-cascade winner is a starting declaration.
///
/// Spec: CSS Transitions Level 2 §3.3 (starting rules cascade with ordinary rules);
/// CSS Custom Properties Level 1 §2–§3 (inheritance, guaranteed-invalid, rollback).
fn resolve_custom_winners(
    entries: &[TaggedInput],
    parent: Option<&ComputedStyle>,
    after_custom: &CustomProperties,
) -> CustomResolution {
    let mut resolution = CustomResolution {
        overrides: HashMap::new(),
        removals: Vec::new(),
        changed_keys: Vec::new(),
    };
    for entry in entries {
        let name = &entry.input.declaration.name;
        if !entry.starting || !name.starts_with("--") {
            continue;
        }
        let Some(winner) = cascade_winner_for(entries, name) else {
            continue;
        };
        if !std::ptr::eq(winner, entry) {
            continue;
        }
        match resolve_custom(name, &winner.input, entries, parent, after_custom) {
            CustomValue::Keep => {}
            CustomValue::Remove => resolution.removals.push(name.clone()),
            CustomValue::Tokens(tokens) => {
                resolution.overrides.insert(name.clone(), tokens);
            }
        }
        resolution.changed_keys.push(name.clone());
    }
    resolution
}

/// Resolves one winning starting custom property, following `revert`/`revert-layer` chains.
fn resolve_custom(
    name: &str,
    winner: &CascadeInput,
    entries: &[TaggedInput],
    parent: Option<&ComputedStyle>,
    after_custom: &CustomProperties,
) -> CustomValue {
    let mut current = TaggedInput {
        input: winner.clone(),
        starting: true,
    };
    let mut rollback_pool: RollbackPool<'_> = None;
    for _ in 0..=entries.len() {
        let Some(keyword) = css_wide_keyword(&current.input.declaration.value) else {
            return if current.starting {
                CustomValue::Tokens(current.input.declaration.value.clone())
            } else {
                match substitute_var(&current.input.declaration.value, after_custom) {
                    Ok(tokens) => CustomValue::Tokens(tokens),
                    Err(_) => CustomValue::Remove,
                }
            };
        };
        match keyword.as_str() {
            // Unregistered custom properties inherit; the parent's after-change style is the
            // inheritance base for the starting style (CSS Transitions 2 §3.3).
            "inherit" | "unset" => {
                return parent
                    .and_then(|style| style.custom(name).cloned())
                    .map_or(CustomValue::Remove, CustomValue::Tokens);
            }
            "revert" | "revert-layer" => {
                let layer = keyword == "revert-layer";
                let Some(next) =
                    rollback_step(entries, name, &current.input, layer, &mut rollback_pool)
                else {
                    return CustomValue::Remove;
                };
                current = TaggedInput {
                    input: next.input.clone(),
                    starting: next.starting,
                };
            }
            // The initial value of an unregistered custom property is guaranteed-invalid;
            // any other CSS-wide keyword that reaches here has the same outcome.
            _ => return CustomValue::Remove,
        }
    }
    CustomValue::Keep
}

/// A resolved standard longhand value.
enum ValueOutcome {
    /// Keep the after-change value.
    Keep,
    /// The property computes to its initial value, which this engine represents by absence.
    Remove,
    /// Override the after-change value.
    Set(PropertyValue),
}

/// Resolves one winning starting longhand, following `revert`/`revert-layer` chains.
///
/// Starting declarations may land on an ordinary declaration after a rollback; that value is
/// recomputed from the ordinary cascade's custom-property map, because the starting style's
/// own custom properties must not affect it.
#[allow(clippy::too_many_arguments)]
fn resolve_standard(
    name: &str,
    winner: &CascadeInput,
    entries: &[TaggedInput],
    parent: Option<&ComputedStyle>,
    after_change: &ComputedStyle,
    after_custom: &CustomProperties,
    starting_custom: &CustomProperties,
    had_invalid_var: &mut bool,
) -> ValueOutcome {
    let mut current = TaggedInput {
        input: winner.clone(),
        starting: true,
    };
    let mut rollback_pool: RollbackPool<'_> = None;
    for _ in 0..=entries.len() {
        let resolved = if css_wide_keyword(&current.input.declaration.value).is_some() {
            current.input.declaration.value.clone()
        } else {
            let custom = if current.starting {
                starting_custom
            } else {
                after_custom
            };
            if let Ok(tokens) = substitute_var(&current.input.declaration.value, custom) {
                tokens
            } else {
                *had_invalid_var = true;
                return inherited_or_initial(name, parent, is_inherited_property(name));
            }
        };

        if let Some(keyword) = css_wide_keyword(&resolved) {
            match keyword.as_str() {
                "inherit" => return inherited_or_initial(name, parent, true),
                "initial" => {
                    return initial_value(name).map_or(ValueOutcome::Remove, ValueOutcome::Set);
                }
                "revert" | "revert-layer" => {
                    let layer = keyword == "revert-layer";
                    let Some(next) =
                        rollback_step(entries, name, &current.input, layer, &mut rollback_pool)
                    else {
                        return inherited_or_initial(name, parent, is_inherited_property(name));
                    };
                    current = TaggedInput {
                        input: next.input.clone(),
                        starting: next.starting,
                    };
                    continue;
                }
                // `unset` (CSS Cascade 5 §7.3.2).
                _ => {
                    return inherited_or_initial(name, parent, is_inherited_property(name));
                }
            }
        }

        // Spec: CSS Cascade Level 5 §3.3 — `all`-expanded longhands accept only a CSS-wide
        // keyword; any other substituted value is invalid at computed-value time.
        if current.input.css_wide_only || !validate_declaration_value(name, &resolved) {
            *had_invalid_var = true;
            return inherited_or_initial(name, parent, is_inherited_property(name));
        }
        let value = compute_value(name, &resolved);
        return ValueOutcome::Set(if current.starting {
            value
        } else {
            resolve_currentcolor(value, after_change.current_color())
        });
    }
    // A malformed precedence graph could only loop; keeping the after-change value is a
    // safe fallback that never fabricates a value.
    ValueOutcome::Keep
}

/// Applies `inherit`/`unset`/rollback defaulting.
///
/// Spec: CSS Cascade Level 5 §7.3.2–§7.3.3 — `inherit` takes the parent's after-change
/// value, inherited properties that are unset inherit, and everything else becomes initial.
/// This engine represents properties without an explicit initial token by absence.
fn inherited_or_initial(name: &str, parent: Option<&ComputedStyle>, inherit: bool) -> ValueOutcome {
    if inherit && let Some(value) = parent.and_then(|style| style.get(name)) {
        return ValueOutcome::Set(value.clone());
    }
    initial_value(name).map_or(ValueOutcome::Remove, ValueOutcome::Set)
}

/// Replaces an unresolvable `currentcolor` with the supplied color.
fn resolve_currentcolor(value: PropertyValue, current: Rgba) -> PropertyValue {
    match value {
        PropertyValue::Keyword(keyword) if keyword == "currentcolor" => {
            PropertyValue::Color(current)
        }
        PropertyValue::DynamicColor(dynamic) => {
            PropertyValue::Color(dynamic.resolve(current, false))
        }
        other => other,
    }
}

/// Substitutes a pending shorthand's value and expands it into longhands.
///
/// Spec: CSS Custom Properties Level 1 §3.2 — the shorthand is substituted as one value and
/// only then split, so a `var()` cannot leak onto individual longhands.
fn expand_deferred_shorthands(
    entries: Vec<TaggedInput>,
    after_custom: &CustomProperties,
    starting_custom: &CustomProperties,
    had_invalid_var: &mut bool,
) -> Vec<TaggedInput> {
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(kind) = entry.input.deferred_shorthand else {
            out.push(entry);
            continue;
        };
        let custom = if entry.starting {
            starting_custom
        } else {
            after_custom
        };
        let expanded = substitute_shorthand(&entry.input, custom)
            .map(|declaration| expand_shorthands(std::slice::from_ref(&declaration)));
        let atomic = expanded.as_ref().is_some_and(|declarations| {
            !declarations.is_empty()
                && declarations.iter().all(|declaration| {
                    deferred_shorthand(&declaration.name).is_none()
                        && validate_declaration_value(&declaration.name, &declaration.value)
                })
        });
        if atomic {
            if let Some(declarations) = expanded {
                for declaration in declarations {
                    let mut input = entry.input.clone();
                    input.declaration = declaration;
                    input.deferred_shorthand = None;
                    input.css_wide_only = false;
                    out.push(TaggedInput {
                        input,
                        starting: entry.starting,
                    });
                }
            }
            continue;
        }
        *had_invalid_var = true;
        for name in kind.longhands() {
            out.push(TaggedInput {
                input: unset_input(&entry.input, name),
                starting: entry.starting,
            });
        }
    }
    out
}

/// Substitutes a pending shorthand's whole value against the relevant custom map.
fn substitute_shorthand(input: &CascadeInput, custom: &CustomProperties) -> Option<RawDeclaration> {
    let value = if css_wide_keyword(&input.declaration.value).is_some() {
        input.declaration.value.clone()
    } else {
        substitute_var(&input.declaration.value, custom).ok()?
    };
    Some(RawDeclaration {
        name: input.declaration.name.clone(),
        value,
        important: input.declaration.important,
    })
}

/// A longhand with `unset`, keeping the shorthand's cascade metadata.
fn unset_input(input: &CascadeInput, name: &str) -> CascadeInput {
    let mut next = input.clone();
    next.declaration = RawDeclaration {
        name: name.to_owned(),
        value: vec![ComponentValue::PreservedToken(Token::Ident(
            "unset".to_owned(),
        ))],
        important: input.declaration.important,
    };
    next.deferred_shorthand = None;
    next.css_wide_only = false;
    next.precomputed = None;
    next
}

/// The CSS-wide keyword of a single-ident value, lowercased.
fn css_wide_keyword(values: &[ComponentValue]) -> Option<String> {
    match trim_whitespace_slice(values) {
        [ComponentValue::PreservedToken(Token::Ident(ident))] => {
            let keyword = ident.to_ascii_lowercase();
            matches!(
                keyword.as_str(),
                "initial" | "inherit" | "unset" | "revert" | "revert-layer"
            )
            .then_some(keyword)
        }
        _ => None,
    }
}

/// One step of a `revert`/`revert-layer` rollback.
///
/// The candidate pool is reduced monotonically, mirroring the cascade's "roll back layer by
/// layer" semantics, so a chain of rollback declarations cannot revisit an earlier slot.
fn rollback_step<'a>(
    entries: &'a [TaggedInput],
    key: &str,
    current: &CascadeInput,
    layer: bool,
    pool: &mut RollbackPool<'a>,
) -> Option<&'a TaggedInput> {
    let candidates = pool.get_or_insert_with(|| {
        entries
            .iter()
            .filter(|entry| cascade_property_key(&entry.input.declaration.name) == key)
            .collect()
    });
    candidates.retain(|entry| {
        if layer {
            keep_for_revert_layer(&entry.input, current)
        } else {
            keep_for_revert(&entry.input, current.origin)
        }
    });
    let mut best: Option<&'a TaggedInput> = None;
    for entry in candidates.iter().copied() {
        if best.is_none_or(|chosen| entry.input.compare_precedence(&chosen.input) != Ordering::Less)
        {
            best = Some(entry);
        }
    }
    best
}

/// Whether `input` survives rolling back a `revert` declaration in `winner_origin`.
///
/// Spec: CSS Cascade Level 5 §7.3.4 — `Author` revert drops every author declaration;
/// `User` revert drops user and author declarations; `UserAgent` revert drops everything.
fn keep_for_revert(input: &CascadeInput, winner_origin: CascadeOrigin) -> bool {
    match winner_origin {
        CascadeOrigin::Author => {
            matches!(input.origin, CascadeOrigin::User | CascadeOrigin::UserAgent)
        }
        CascadeOrigin::User => matches!(input.origin, CascadeOrigin::UserAgent),
        CascadeOrigin::UserAgent => false,
    }
}

/// Whether `input` survives rolling back a `revert-layer` declaration at `winner`.
///
/// Spec: CSS Cascade Level 5 §7.3.5 — an inline rollback drops only inline declarations in
/// that origin; a normal layer drops its own slot; an important layer drops the open
/// interval between its important slot and its normal slot.
fn keep_for_revert_layer(input: &CascadeInput, winner: &CascadeInput) -> bool {
    if input.origin != winner.origin {
        return true;
    }
    if winner.element_attached {
        return !input.element_attached;
    }
    if !winner.declaration.important {
        return input.element_attached || input.layer_position != winner.layer_position;
    }
    if !input.element_attached
        && input.declaration.important
        && input.layer_position == winner.layer_position
    {
        return false;
    }
    let mut important_slot = winner.clone();
    important_slot.element_attached = false;
    important_slot.declaration.important = true;
    let mut normal_slot = winner.clone();
    normal_slot.element_attached = false;
    normal_slot.declaration.important = false;
    let below = input.compare_layer_slot(&important_slot) == Ordering::Less;
    let above = input.compare_layer_slot(&normal_slot) == Ordering::Greater;
    !(below && above)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ae_css::parser::parse_component_values_str;
    use ae_css::selector::Specificity;
    use ae_css::stylesheet::Stylesheet;

    const IMPLICIT: u32 = crate::cascade::LAYER_IMPLICIT;

    fn input(name: &str, value: &str, order: u64) -> CascadeInput {
        CascadeInput {
            declaration: RawDeclaration {
                name: name.to_owned(),
                value: parse_component_values_str(value),
                important: false,
            },
            origin: CascadeOrigin::Author,
            context_depth: 0,
            declaration_index: 0,
            element_attached: false,
            layer_position: vec![IMPLICIT],
            specificity: Specificity::ZERO,
            proximity: None,
            order,
            css_wide_only: false,
            deferred_shorthand: None,
            precomputed: None,
        }
    }

    fn with_specificity(mut input: CascadeInput, ids: u32, classes: u32) -> CascadeInput {
        input.specificity = Specificity::new(ids, classes, 0);
        input
    }

    fn with_layer(mut input: CascadeInput, layer: u32) -> CascadeInput {
        input.layer_position = vec![layer, IMPLICIT];
        input
    }

    fn important(mut input: CascadeInput) -> CascadeInput {
        input.declaration.important = true;
        input
    }

    fn element_attached(mut input: CascadeInput) -> CascadeInput {
        input.element_attached = true;
        input
    }

    fn style_of(pairs: &[(&str, &str)]) -> ComputedStyle {
        let mut style = ComputedStyle::default();
        for (name, value) in pairs {
            let tokens = parse_component_values_str(value);
            if name.starts_with("--") {
                style.custom_properties.insert((*name).to_owned(), tokens);
            } else {
                style
                    .properties
                    .insert((*name).to_owned(), compute_value(name, &tokens));
            }
        }
        style
    }

    fn computed(name: &str, value: &str) -> PropertyValue {
        compute_value(name, &parse_component_values_str(value))
    }

    #[test]
    fn starting_style_overrides_only_declared_properties() {
        // Spec: CSS Transitions 2 §3.3 — starting style = after-change style with
        // @starting-style applied in addition.
        let after = style_of(&[
            ("background-color", "rgb(0, 255, 0)"),
            ("opacity", "0.5"),
            ("color", "rgb(255, 0, 0)"),
        ]);
        let ordinary = vec![input("background-color", "rgb(0, 255, 0)", 0)];
        let starting = vec![input("background-color", "transparent", 10)];

        let result = compute_starting_style(&after, None, &ordinary, &starting);

        assert_eq!(
            result.style.get("background-color"),
            Some(&computed("background-color", "transparent"))
        );
        assert_eq!(result.style.get("opacity"), after.get("opacity"));
        assert_eq!(result.style.get("color"), after.get("color"));
        assert!(result.has_changes());
        assert!(result.changed_properties.contains("background-color"));
        assert!(!result.changed_properties.contains("opacity"));
    }

    #[test]
    fn starting_rule_loses_to_higher_precedence_outside_rule() {
        // Spec: CSS Transitions 2 §3.3 — rules inside @starting-style introduce no new
        // ordering, so an outside declaration can still win.
        let after = style_of(&[("opacity", "1")]);
        let ordinary = vec![with_specificity(input("opacity", "1", 0), 1, 0)];
        let starting = vec![with_specificity(input("opacity", "0", 10), 0, 1)];

        let result = compute_starting_style(&after, None, &ordinary, &starting);

        assert_eq!(result.style.get("opacity"), after.get("opacity"));
        assert!(!result.has_changes());
    }

    #[test]
    fn important_starting_rule_beats_normal_outside_rule() {
        let after = style_of(&[("opacity", "1")]);
        let ordinary = vec![input("opacity", "1", 0)];
        let starting = vec![important(input("opacity", "0", 10))];

        let result = compute_starting_style(&after, None, &ordinary, &starting);

        assert_eq!(result.style.get("opacity"), Some(&computed("opacity", "0")));
        assert!(result.changed_properties.contains("opacity"));
    }

    #[test]
    fn element_attached_outside_rule_wins_before_layers() {
        // Spec: CSS Cascade 5 §6.1 criterion 3 — the style attribute outranks rule-mapped
        // declarations, including starting rules.
        let after = style_of(&[("opacity", "1")]);
        let ordinary = vec![element_attached(input("opacity", "1", 0))];
        let starting = vec![with_specificity(input("opacity", "0", 10), 1, 0)];

        let result = compute_starting_style(&after, None, &ordinary, &starting);

        assert_eq!(result.style.get("opacity"), after.get("opacity"));
        assert!(!result.has_changes());
    }

    #[test]
    fn later_starting_declaration_wins_by_source_order() {
        let after = style_of(&[("opacity", "1")]);
        let starting = vec![input("opacity", "0", 10), input("opacity", "0.25", 11)];

        let result = compute_starting_style(&after, None, &[], &starting);

        assert_eq!(
            result.style.get("opacity"),
            Some(&computed("opacity", "0.25"))
        );
        assert_eq!(
            result.changed_properties.iter().collect::<Vec<_>>(),
            vec!["opacity"]
        );
    }

    #[test]
    fn starting_style_uses_parent_after_change_for_inherit_and_unset() {
        // Spec: CSS Transitions 2 §3.3 — starting style inherits from the parent's
        // after-change style just like after-change style does.
        let parent = style_of(&[("color", "rgb(0, 0, 255)")]);
        let after = style_of(&[("color", "rgb(0, 255, 0)"), ("opacity", "0.5")]);
        let ordinary = vec![input("color", "rgb(0, 255, 0)", 0)];
        let starting = vec![input("color", "inherit", 10), input("opacity", "unset", 11)];

        let result = compute_starting_style(&after, Some(&parent), &ordinary, &starting);

        assert_eq!(
            result.style.get("color"),
            Some(&PropertyValue::Color(Rgba::from_u8(0, 0, 255, 255)))
        );
        // `unset` on a non-inherited property is initial, not the after-change 0.5.
        assert_eq!(
            result.style.get("opacity"),
            Some(&PropertyValue::Number(1.0))
        );
        assert!(result.changed_properties.contains("color"));
        assert!(result.changed_properties.contains("opacity"));
    }

    #[test]
    fn shorthand_declaration_expands_into_longhands() {
        let after = style_of(&[
            ("margin-top", "0px"),
            ("margin-right", "0px"),
            ("margin-bottom", "0px"),
            ("margin-left", "0px"),
        ]);
        let starting = vec![input("margin", "1px 2px", 10)];

        let result = compute_starting_style(&after, None, &[], &starting);

        assert_eq!(
            result.style.get("margin-top"),
            Some(&computed("margin-top", "1px"))
        );
        assert_eq!(
            result.style.get("margin-right"),
            Some(&computed("margin-right", "2px"))
        );
        assert_eq!(
            result.style.get("margin-bottom"),
            Some(&computed("margin-bottom", "1px"))
        );
        assert_eq!(
            result.style.get("margin-left"),
            Some(&computed("margin-left", "2px"))
        );
        for name in ["margin-top", "margin-right", "margin-bottom", "margin-left"] {
            assert!(result.changed_properties.contains(name));
        }
    }

    #[test]
    fn starting_custom_properties_feed_var_references() {
        // Spec: CSS Custom Properties 1 §3.1 — substitution uses the starting style's own
        // computed custom properties.
        let after = style_of(&[("--c", "rgb(255, 0, 0)"), ("color", "rgb(255, 0, 0)")]);
        let starting = vec![
            input("--c", "rgb(0, 0, 255)", 10),
            input("color", "var(--c)", 11),
        ];

        let result = compute_starting_style(&after, None, &[], &starting);

        assert_eq!(
            result.style.custom("--c"),
            Some(&parse_component_values_str("rgb(0, 0, 255)"))
        );
        assert_eq!(
            result.style.get("color"),
            Some(&PropertyValue::Color(Rgba::from_u8(0, 0, 255, 255)))
        );
        assert!(result.changed_properties.contains("--c"));
        assert!(result.changed_properties.contains("color"));
    }

    #[test]
    fn invalid_var_is_invalid_at_computed_value_time() {
        // Spec: CSS Custom Properties 1 §3.1 — an unresolved var() makes the declaration
        // invalid at computed-value time, so the property computes as unset.
        let after = style_of(&[("color", "rgb(0, 255, 0)")]);
        let starting = vec![input("color", "var(--missing)", 10)];

        let result = compute_starting_style(&after, None, &[], &starting);

        assert_eq!(
            result.style.get("color"),
            Some(&PropertyValue::Color(Rgba::from_u8(0, 0, 0, 255)))
        );
        assert!(result.style.had_invalid_var);
        assert!(result.changed_properties.contains("color"));
    }

    #[test]
    fn revert_rolls_back_to_lower_origin_before_using_initial() {
        // Spec: CSS Cascade 5 §7.3.4 — author `revert` drops every author declaration, so
        // with no user/UA declarations the non-inherited property falls back to initial.
        let after = style_of(&[("background-color", "rgb(0, 255, 0)")]);
        let ordinary = vec![input("background-color", "rgb(0, 255, 0)", 0)];
        let starting = vec![input("background-color", "revert", 10)];

        let result = compute_starting_style(&after, None, &ordinary, &starting);

        assert_eq!(
            result.style.get("background-color"),
            Some(&computed("background-color", "transparent"))
        );
        assert!(result.changed_properties.contains("background-color"));
    }

    #[test]
    fn revert_layer_reveals_lower_layer_ordinary_value() {
        // Spec: CSS Cascade 5 §7.3.5 — revert-layer drops the starting declaration's layer,
        // exposing the next layer of the ordinary cascade rather than the after-change value.
        let after = style_of(&[("color", "rgb(0, 255, 0)")]);
        let ordinary = vec![
            with_layer(input("color", "rgb(0, 255, 0)", 0), 1),
            with_layer(input("color", "rgb(0, 0, 255)", 1), 0),
        ];
        let starting = vec![with_layer(input("color", "revert-layer", 10), 1)];

        let result = compute_starting_style(&after, None, &ordinary, &starting);

        assert_eq!(
            result.style.get("color"),
            Some(&PropertyValue::Color(Rgba::from_u8(0, 0, 255, 255)))
        );
        assert!(result.changed_properties.contains("color"));
    }

    #[test]
    fn starting_custom_initial_is_guaranteed_invalid() {
        let after = style_of(&[("--c", "rgb(255, 0, 0)")]);
        let starting = vec![input("--c", "initial", 10)];

        let result = compute_starting_style(&after, None, &[], &starting);

        assert_eq!(result.style.custom("--c"), None);
        assert!(result.changed_properties.contains("--c"));
    }

    #[test]
    fn invalid_starting_declaration_is_dropped_before_the_cascade() {
        let after = style_of(&[("opacity", "1")]);
        let starting = vec![
            input("opacity", "not-a-number", 10),
            input("color", "not-a-color", 11),
        ];

        let result = compute_starting_style(&after, None, &[], &starting);

        assert_eq!(result.style, after);
        assert!(!result.has_changes());
    }

    #[test]
    fn no_starting_declarations_returns_the_after_change_style() {
        let after = style_of(&[("opacity", "0.5")]);

        let result = compute_starting_style(&after, None, &[], &[]);

        assert_eq!(result.style, after);
        assert!(!result.has_changes());
    }

    #[test]
    fn starting_style_rules_are_identified_in_a_parsed_stylesheet() {
        let sheet = Stylesheet::parse("@starting-style { h1 { opacity: 0; } } h1 { opacity: 1; }");

        let starting = starting_style_rules(&sheet);
        assert_eq!(starting.len(), 1);
        assert!(rule_is_starting_style(starting[0]));
        let ordinary = sheet
            .style_rules
            .iter()
            .filter(|rule| !rule_is_starting_style(rule))
            .count();
        assert_eq!(ordinary, 1);

        let nested =
            Stylesheet::parse("@media (min-width: 1px) { @starting-style { h1 { opacity: 0; } } }");
        let nested_rules = starting_style_rules(&nested);
        assert_eq!(nested_rules.len(), 1);
        assert!(
            nested_rules[0]
                .conditions
                .iter()
                .any(|condition| { matches!(condition, RuleCondition::Media(_)) })
        );
    }
}
