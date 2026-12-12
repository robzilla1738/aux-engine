//! Spec: CSS Shadow 1, "Shadow DOM and CSS Names". Resolve names relative
//! to their declaring sheets, including references made inside keyframes.

use std::collections::HashMap;
use std::sync::Arc;

use ae_css::CounterStyleRule;
use ae_css::stylesheet::NamedDefinition;

use super::{
    CascadeOrigin, CascadedProperty, ComputedStyle, Element, StyleResolver, conditions_active,
};
use crate::marker_animation::{self, MarkerAnimation};
use crate::marker_counter;
use crate::{PropertyValue, computed::compute_value};

#[derive(Default, Debug, Clone)]
pub(super) struct MarkerScope {
    parent: Option<Arc<Self>>,
    counters: HashMap<String, Arc<CounterStyleRule>>,
    animations: HashMap<String, MarkerAnimation>,
}

impl MarkerScope {
    /// CSS Cascade 5 §6.4. Name collisions use origin, layer, then source order.
    pub(super) fn collect(resolver: &StyleResolver) -> Self {
        let mut active = Vec::new();
        for entry in &resolver.indices {
            let origin = match entry.origin {
                CascadeOrigin::UserAgent => 0,
                CascadeOrigin::User => 1,
                CascadeOrigin::Author => 2,
            };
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
            ..Self::default()
        };
        for (_, definition) in active {
            match definition {
                NamedDefinition::Counter(rule) => {
                    scope
                        .counters
                        .insert(marker_counter::canonical_name(&rule.name), Arc::clone(rule));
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

    fn ancestors(&self) -> impl Iterator<Item = &Self> {
        std::iter::successors(Some(self), |scope| scope.parent.as_deref())
    }

    fn animation(&self, name: &str) -> Option<(&Self, &MarkerAnimation)> {
        self.ancestors()
            .find_map(|scope| Some((scope, scope.animations.get(name)?)))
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

    /// Spec: CSS Animations 1 §§2–4. Animated values take precedence over
    /// normal declarations but stay below important declarations.
    pub(super) fn animate(
        &self,
        style: &mut ComputedStyle,
        winners: &[CascadedProperty],
        inner: &[&Self],
    ) {
        if style.get("animation").is_none() && style.get("animation-name").is_none() {
            return;
        }
        let mut shorthand_depth = 0;
        let mut name_depth = None;
        for winner in winners {
            let input = &winner.input;
            match input.declaration.name.as_str() {
                "list-style-type" if input.declaration.important => return,
                "animation" => shorthand_depth = input.context_depth,
                "animation-name" => name_depth = Some(input.context_depth),
                _ => {}
            }
        }
        let scope = self.at_depth(inner, name_depth.unwrap_or(shorthand_depth));
        if let Some((name, value)) =
            marker_animation::sample(style, |key| scope.animation(key).map(|(_, frame)| frame))
            && let Some((source, _)) = scope.animation(&name)
        {
            let tokens = ae_css::parser::parse_component_values_str(&value);
            let marker = compute_value("list-style-type", &tokens);
            style
                .properties
                .insert("list-style-type".to_owned(), marker);
            source.bind(style);
        }
    }

    pub(super) fn at_depth<'a>(&'a self, inner: &[&'a Self], depth: usize) -> &'a Self {
        depth
            .checked_sub(1)
            .and_then(|index| inner.get(index).copied())
            .unwrap_or(self)
    }
}

impl StyleResolver {
    /// Retain the outer name scope for references unresolved in the shadow root.
    /// Spec: CSS Shadow 1, "Shadow DOM and CSS Names".
    pub fn inherit_names_from(&mut self, outer: &Self) {
        self.sharing_cache.clear();
        // A resolver is private to its tree and published only after setup.
        let parent = &outer.markers;
        let inherited = if parent.counters.is_empty() && parent.animations.is_empty() {
            parent.parent.clone()
        } else {
            Some(Arc::clone(parent))
        };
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
