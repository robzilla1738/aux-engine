//! Size-container query evaluation.
//!
//! Spec: CSS Containment 3 §2 (size query containers) and §4 (container query
//! conditions). A size feature is false until layout has recorded the query
//! container's content box. Style and scroll-state features are not evaluated.

use ae_css::conditional::{ContainerCondition, ContainerQuery};
use ae_css::media::{MediaEnvironment, MediaFeature, evaluate_media_feature};

use crate::element::Element;

/// Content box of a size query container, measured by layout.
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerBox {
    /// `container-name` values. Matched as ASCII-lowercase, the same folding the
    /// container-query parser applies to the prelude name.
    pub names: Vec<String>,
    /// Content-box inline size in CSS pixels (`width` in `horizontal-tb`).
    pub inline_size: f64,
    /// Content-box block size. `None` for `container-type: inline-size`, where
    /// block-axis features stay unknown.
    pub block_size: Option<f64>,
}

/// Whether `query` matches an ancestor query container of `element`.
///
/// No recorded box means the container has not been laid out yet, so the query
/// is false. The nearest ancestor whose name matches is the only one consulted.
#[must_use]
pub fn query_matches(element: &impl Element, query: &ContainerQuery) -> bool {
    let mut ancestor = element.parent_element();
    while let Some(current) = ancestor {
        if let Some(size) = current.query_container_box() {
            let name_ok = query
                .name
                .as_ref()
                .is_none_or(|name| size.names.iter().any(|candidate| candidate == name));
            if name_ok {
                return size_condition_matches(&query.condition, &size);
            }
        }
        ancestor = current.parent_element();
    }
    false
}

fn size_condition_matches(condition: &ContainerCondition, size: &ContainerBox) -> bool {
    match condition {
        ContainerCondition::Not(inner) => !size_condition_matches(inner, size),
        ContainerCondition::And(parts) => {
            parts.iter().all(|part| size_condition_matches(part, size))
        }
        ContainerCondition::Or(parts) => {
            parts.iter().any(|part| size_condition_matches(part, size))
        }
        ContainerCondition::Size(feature) => size_feature_matches(feature, size),
        ContainerCondition::Style(_)
        | ContainerCondition::ScrollState(_)
        | ContainerCondition::GeneralEnclosed => false,
    }
}

fn size_feature_matches(feature: &MediaFeature, size: &ContainerBox) -> bool {
    let name = feature_name(feature);
    let (prefix, base) = split_prefix(name);
    if block_axis(base) && size.block_size.is_none() {
        return false;
    }
    let mapped = match base {
        "inline-size" => "width",
        "block-size" => "height",
        other => other,
    };
    let feature = rename(feature, format!("{prefix}{mapped}"));
    let env = MediaEnvironment {
        width: size.inline_size,
        height: size.block_size.unwrap_or(0.0),
        ..MediaEnvironment::default()
    };
    evaluate_media_feature(&feature, &env).to_bool()
}

fn block_axis(base: &str) -> bool {
    matches!(
        base,
        "height" | "block-size" | "aspect-ratio" | "orientation"
    )
}

fn split_prefix(name: &str) -> (&str, &str) {
    if let Some(base) = name.strip_prefix("min-") {
        ("min-", base)
    } else if let Some(base) = name.strip_prefix("max-") {
        ("max-", base)
    } else {
        ("", name)
    }
}

fn feature_name(feature: &MediaFeature) -> &str {
    match feature {
        MediaFeature::Boolean { name }
        | MediaFeature::Plain { name, .. }
        | MediaFeature::Range { name, .. } => name,
    }
}

fn rename(feature: &MediaFeature, name: String) -> MediaFeature {
    match feature {
        MediaFeature::Boolean { .. } => MediaFeature::Boolean { name },
        MediaFeature::Plain { value, .. } => MediaFeature::Plain {
            name,
            value: value.clone(),
        },
        MediaFeature::Range {
            value_before,
            comparison,
            value_after,
            second,
            ..
        } => MediaFeature::Range {
            name,
            value_before: value_before.clone(),
            comparison: *comparison,
            value_after: value_after.clone(),
            second: second.clone(),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::sync::Arc;

    use ae_css::MediaEnvironment;
    use ae_css::stylesheet::Stylesheet;
    use ae_css::values::{LengthPercentage, LengthUnit};

    use crate::computed::{ComputedStyle, PropertyValue};
    use crate::element::TestTree;
    use crate::resolver::StyleResolver;

    use super::ContainerBox;

    fn env() -> MediaEnvironment {
        MediaEnvironment {
            width: 1280.0,
            height: 720.0,
            ..MediaEnvironment::default()
        }
    }

    fn width_px(style: &ComputedStyle) -> Option<f64> {
        match style.get("width") {
            Some(PropertyValue::LengthPercentage(LengthPercentage::Length(px, LengthUnit::Px))) => {
                Some(*px)
            }
            _ => None,
        }
    }

    fn resolve_child(css: &str, size: Option<ContainerBox>) -> Arc<ComputedStyle> {
        let tree = Rc::new(TestTree::new());
        let parent = tree.add("div", None);
        let child = tree.add("div", Some(parent));
        tree.element(parent).set_id("box");
        tree.element(child).set_id("child");
        tree.element(parent).set_query_container(size);
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], env());
        resolver.resolve(&tree.element(child))
    }

    const CSS: &str = "
        #child { width: 10px; }
        @container (min-width: 200px) { #child { width: 80px; } }
        @container (min-height: 40px) { #child { height: 5px; } }
        @container wide (min-width: 200px) { #child { width: 7px; } }
    ";

    #[test]
    fn size_query_is_false_until_a_container_box_exists() {
        let before = resolve_child(CSS, None);
        assert_eq!(width_px(&before), Some(10.0));
        assert!(before.get("height").is_none());

        let narrow = resolve_child(
            CSS,
            Some(ContainerBox {
                names: vec!["wide".to_owned()],
                inline_size: 100.0,
                block_size: Some(80.0),
            }),
        );
        assert_eq!(width_px(&narrow), Some(10.0));

        let wide = resolve_child(
            CSS,
            Some(ContainerBox {
                names: Vec::new(),
                inline_size: 250.0,
                block_size: None,
            }),
        );
        assert_eq!(width_px(&wide), Some(80.0));
        assert!(wide.get("height").is_none());
    }

    #[test]
    fn named_container_and_block_axis_use_the_recorded_box() {
        let named = resolve_child(
            CSS,
            Some(ContainerBox {
                names: vec!["wide".to_owned()],
                inline_size: 250.0,
                block_size: Some(80.0),
            }),
        );
        assert_eq!(width_px(&named), Some(7.0));

        let height = resolve_child(
            CSS,
            Some(ContainerBox {
                names: Vec::new(),
                inline_size: 10.0,
                block_size: Some(80.0),
            }),
        );
        assert_eq!(
            height.get("height"),
            Some(&PropertyValue::LengthPercentage(LengthPercentage::Length(
                5.0,
                LengthUnit::Px,
            )))
        );
    }
}
