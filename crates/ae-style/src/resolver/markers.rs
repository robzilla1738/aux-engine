//! Spec: CSS Shadow 1, "Shadow DOM and CSS Names". Resolve names relative
//! to their declaring sheets, including `@counter-style`, `@keyframes`, and
//! `@font-face` family references across shadow boundaries.

use std::collections::HashMap;
use std::sync::Arc;

use ae_css::parser::{ComponentValue, split_top_level_commas, trim_whitespace_slice};
use ae_css::stylesheet::NamedDefinition;
use ae_css::tokenizer::Token;
use ae_css::{CounterStyleRule, FontFeatureValuesRule};

use super::{
    CascadeOrigin, CascadedProperty, ComputedStyle, Element, StyleResolver, conditions_active,
    expand_shorthands,
};
use crate::marker_animation::{self, MarkerAnimation};
use crate::marker_counter;
use crate::{PropertyValue, computed::compute_value};

#[derive(Default, Debug, Clone)]
pub(super) struct MarkerScope {
    parent: Option<Arc<Self>>,
    counters: HashMap<String, Arc<CounterStyleRule>>,
    animations: HashMap<String, MarkerAnimation>,
    font_families: HashMap<String, String>,
    /// Active `@font-feature-values` rules, lowest precedence first.
    feature_values: Vec<Arc<FontFeatureValuesRule>>,
}

impl MarkerScope {
    /// CSS Cascade 5 §6.4. Name collisions use origin, layer, then source order.
    pub(super) fn collect(resolver: &StyleResolver) -> Self {
        let mut active = Vec::new();
        let mut font_families = HashMap::new();
        for entry in &resolver.indices {
            let origin = match entry.origin {
                CascadeOrigin::UserAgent => 0,
                CascadeOrigin::User => 1,
                CascadeOrigin::Author => 2,
            };
            if entry.origin == CascadeOrigin::Author
                && let Some(prefix) = resolver.font_scope.as_deref()
            {
                for rule in &entry.sheet.font_faces {
                    let descriptors = rule.parse_descriptors();
                    if descriptors.is_valid()
                        && let Some(family) = descriptors.family
                    {
                        font_families
                            .insert(family.to_ascii_lowercase(), format!("{prefix}{family}"));
                    }
                }
            }
            let layers = resolver.layer_orderings.get(entry.origin);
            let sheet = u32::try_from(entry.sheet_ord).unwrap_or(u32::MAX);
            for definition in &entry.sheet.scoped_definitions {
                if conditions_active(&definition.conditions, &resolver.media) {
                    let order = (origin, layers.position(&definition.layer_path, sheet));
                    active.push((order, &definition.definition));
                }
            }
        }
        active.sort_by(|a, b| a.0.cmp(&b.0));
        let mut scope = Self {
            parent: resolver.markers.parent.clone(),
            font_families,
            ..Self::default()
        };
        for (_, definition) in active {
            match definition {
                NamedDefinition::Counter(rule) => {
                    scope
                        .counters
                        .insert(marker_counter::canonical_name(&rule.name), Arc::clone(rule));
                }
                NamedDefinition::FeatureValues(rule) => {
                    scope.feature_values.push(Arc::clone(rule));
                }
                NamedDefinition::Animation(rule) => {
                    if let Some((name, animation)) = MarkerAnimation::parse(rule) {
                        scope.animations.insert(name, animation);
                    }
                }
            }
        }
        scope
    }

    pub(super) fn feature_values(&self) -> &[Arc<FontFeatureValuesRule>] {
        &self.feature_values
    }

    fn ancestors(&self) -> impl Iterator<Item = &Self> {
        std::iter::successors(Some(self), |scope| scope.parent.as_deref())
    }

    fn animation(&self, name: &str) -> Option<(&Self, &MarkerAnimation)> {
        self.ancestors()
            .find_map(|scope| Some((scope, scope.animations.get(name)?)))
    }

    fn resolve_font_family(&self, lower_name: &str) -> Option<&str> {
        self.ancestors()
            .find_map(|scope| scope.font_families.get(lower_name).map(String::as_str))
    }

    pub(super) fn bind(&self, style: &mut ComputedStyle) {
        style.marker_binding.0 = match style.get("list-style-type") {
            Some(PropertyValue::Keyword(name)) => marker_counter::resolve(name, &|depth, key| {
                self.ancestors()
                    .enumerate()
                    .skip(depth)
                    .find_map(|(index, scope)| {
                        scope.counters.get(key).map(|rule| (index, rule.as_ref()))
                    })
            }),
            _ => None,
        };
    }

    /// Binds tree-scoped `@font-face` family names declared in shadow stylesheets,
    /// prepending the shadow scope's internal face key while keeping the authored
    /// family name as fallback for outer/document `@font-face` rules.
    pub(super) fn bind_font_family(&self, style: &mut ComputedStyle) {
        if let Some(PropertyValue::Keyword(kw)) = style.properties.get("font-family").cloned() {
            if let Some(scoped) = self.resolve_font_family(&kw.to_ascii_lowercase()) {
                style.properties.insert(
                    "font-family",
                    PropertyValue::Tokens(vec![
                        ComponentValue::PreservedToken(Token::String(scoped.to_owned())),
                        ComponentValue::PreservedToken(Token::Comma),
                        ComponentValue::PreservedToken(Token::Whitespace),
                        ComponentValue::PreservedToken(Token::Ident(kw)),
                    ]),
                );
            }
            return;
        }
        let Some(PropertyValue::Tokens(tokens)) = style.properties.get("font-family") else {
            return;
        };
        let parts = split_top_level_commas(tokens);
        let mut changed = false;
        let mut out: Vec<ComponentValue> = Vec::new();
        for part in parts {
            let trimmed = trim_whitespace_slice(part);
            let family_name = if let [ComponentValue::PreservedToken(Token::String(s))] = trimmed {
                Some(s.clone())
            } else {
                let mut idents = Vec::new();
                let mut all_idents = true;
                for cv in trimmed {
                    match cv {
                        ComponentValue::PreservedToken(Token::Whitespace) => {}
                        ComponentValue::PreservedToken(Token::Ident(id)) => {
                            idents.push(id.as_str());
                        }
                        _ => {
                            all_idents = false;
                            break;
                        }
                    }
                }
                (all_idents && !idents.is_empty()).then(|| idents.join(" "))
            };
            if !out.is_empty() {
                out.push(ComponentValue::PreservedToken(Token::Comma));
                out.push(ComponentValue::PreservedToken(Token::Whitespace));
            }
            if let Some(fam) = family_name
                && let Some(scoped) = self.resolve_font_family(&fam.to_ascii_lowercase())
            {
                changed = true;
                out.push(ComponentValue::PreservedToken(Token::String(
                    scoped.to_owned(),
                )));
                out.push(ComponentValue::PreservedToken(Token::Comma));
                out.push(ComponentValue::PreservedToken(Token::Whitespace));
            }
            out.extend(trimmed.iter().cloned());
        }
        if changed {
            style
                .properties
                .insert("font-family", PropertyValue::Tokens(out));
        }
    }

    /// Spec: CSS Animations 1 §§2–4. Animated values take precedence over
    /// normal declarations but stay below important declarations. `time_ms` is
    /// the document timeline time; `0.0` samples every running animation at the
    /// time origin.
    pub(super) fn animate(
        &self,
        style: &mut ComputedStyle,
        winners: &[CascadedProperty],
        inner: &[&Self],
        outer: &[Option<&Self>],
        animation_time_ms: f64,
    ) {
        if style.get("animation").is_none() && style.get("animation-name").is_none() {
            return;
        }
        let mut shorthand_depth = 0;
        let mut name_depth = None;
        let mut important_props = std::collections::HashSet::new();
        for winner in winners {
            let input = &winner.input;
            if input.declaration.important {
                important_props.insert(input.declaration.name.as_str());
            }
            match input.declaration.name.as_str() {
                "animation" => shorthand_depth = input.context_depth,
                "animation-name" => name_depth = Some(input.context_depth),
                _ => {}
            }
        }
        let scope = self.at_depth(inner, outer, name_depth.unwrap_or(shorthand_depth));
        if !important_props.contains("list-style-type")
            && let Some((name, value)) =
                marker_animation::sample(style, |key| scope.animation(key).map(|(_, frame)| frame))
            && let Some((source, _)) = scope.animation(&name)
        {
            let tokens = ae_css::parser::parse_component_values_str(&value);
            let marker = compute_value("list-style-type", &tokens);
            style.properties.insert("list-style-type", marker);
            source.bind(style);
        }

        let is_display_none = matches!(
            style.get("display"),
            Some(PropertyValue::Keyword(kw)) if kw == "none"
        );
        let (active_names, sampled_decls) =
            marker_animation::evaluate_active(style, animation_time_ms, |key| {
                scope.animation(key).map(|(_, frame)| frame)
            });
        if !is_display_none {
            style.active_animations = active_names;
            if !style.active_animations.is_empty() {
                style.fast_animations =
                    marker_animation::capture_fast_animations(style, &important_props, |key| {
                        scope.animation(key).map(|(_, frame)| frame)
                    })
                    .map(std::sync::Arc::new);
            }
        }
        for raw in sampled_decls {
            for decl in expand_shorthands(std::slice::from_ref(&raw)) {
                let name = decl.name.as_str();
                if name == "list-style-type" || important_props.contains(name) {
                    continue;
                }
                let Ok(resolved_tokens) =
                    crate::substitute_var(&decl.value, &style.custom_properties)
                else {
                    continue;
                };
                if !crate::properties::validate_declaration_value(name, &resolved_tokens) {
                    continue;
                }
                let value = compute_value(name, &resolved_tokens);
                style.properties.insert(name, value);
                if crate::computed::is_color_property(name) {
                    style.cssom_color_tokens.insert(name, resolved_tokens);
                }
                if name == "font-family" {
                    scope.bind_font_family(style);
                }
            }
        }
    }

    pub(super) fn at_depth<'a>(
        &'a self,
        inner: &[&'a Self],
        outer: &[Option<&'a Self>],
        depth: isize,
    ) -> &'a Self {
        if depth == 0 {
            return self;
        }
        if depth.is_positive() {
            return usize::try_from(depth)
                .ok()
                .and_then(|depth| depth.checked_sub(1))
                .and_then(|index| inner.get(index).copied())
                .unwrap_or(self);
        }
        depth
            .checked_abs()
            .and_then(|depth| usize::try_from(depth).ok())
            .and_then(|depth| depth.checked_sub(1))
            .and_then(|index| outer.get(index).copied().flatten())
            .unwrap_or(self)
    }
}

impl StyleResolver {
    /// Sets the tree-scoped `@font-face` prefix for a shadow root's stylesheets
    /// and rebuilds scoped definitions.
    pub fn set_font_scope(&mut self, prefix: impl Into<String>) {
        let prefix = prefix.into();
        if self.font_scope.as_ref() == Some(&prefix) {
            return;
        }
        self.font_scope = Some(prefix);
        self.markers = Arc::new(MarkerScope::collect(self));
        self.sharing_cache.clear();
    }

    /// Retain the outer name scope for references unresolved in the shadow root.
    /// Spec: CSS Shadow 1, "Shadow DOM and CSS Names".
    pub fn inherit_names_from(&mut self, outer: &Self) {
        // A resolver is private to its tree and published only after setup.
        let parent = &outer.markers;
        let inherited = if parent.counters.is_empty()
            && parent.animations.is_empty()
            && parent.font_families.is_empty()
        {
            parent.parent.clone()
        } else {
            Some(Arc::clone(parent))
        };
        let unchanged = match (&self.markers.parent, &inherited) {
            (None, None) => true,
            (Some(current), Some(next)) => Arc::ptr_eq(current, next),
            _ => false,
        };
        if unchanged {
            return;
        }
        self.sharing_cache.clear();
        Arc::make_mut(&mut self.markers).parent = inherited;
    }
}

/// Spec: HTML §§2.3.4.2, 4.4.5, 4.4.8. Read list hints after style
/// sharing so equal CSS never shares an element's explicit ordinal.
pub(super) fn list_hints(style: &mut Arc<ComputedStyle>, element: &impl Element) {
    let tag = element.tag_name();
    if !matches!(tag.as_str(), "ol" | "li") || element.namespace() != "http://www.w3.org/1999/xhtml"
    {
        return;
    }
    let ordered = tag == "ol";
    let reversed = ordered && element.attribute("reversed").is_some();
    let ordinal = element
        .attribute(if ordered { "start" } else { "value" })
        .and_then(|raw| {
            let text = raw.trim_start_matches([' ', '\t', '\n', '\r', '\x0c']);
            let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
            let count = digits.bytes().take_while(u8::is_ascii_digit).count();
            text.get(..text.len() - digits.len() + count)?
                .parse::<i32>()
                .ok()
        });
    if reversed || ordinal.is_some() {
        let style = Arc::make_mut(style);
        style.list_ordinal = ordinal;
        style.reversed_list = reversed;
    }
}
