use super::*;
use crate::element::TestTree;
use ae_css::parser::parse_component_values_str;
use std::rc::Rc;

fn media_env() -> MediaEnvironment {
    MediaEnvironment {
        width: 1024.0,
        height: 768.0,
        ..MediaEnvironment::default()
    }
}

fn color_rgb(r: u8, g: u8, b: u8) -> crate::computed::PropertyValue {
    crate::computed::PropertyValue::Color(ae_css::color::Rgba::from_u8(r, g, b, 255))
}

#[test]
fn style_query_compares_registered_colors_and_preserves_untyped_tokens() {
    let sheet = Stylesheet::parse(
        r"
            @property --ink { syntax: '<color>'; inherits: false; initial-value: red }
            :root { --ink: contrast-color(black); --plain: white; --alias: #fff }
            body { background: red }
            @container style(--ink: var(--alias)) { body { background: green } }
            @container style(--plain: #fff) { body { background: black } }
            @container style(--ink: initial) { body { background: blue } }
            @container style(--ink: rgba(255,255,255,0.5)) { body { background: yellow } }
        ",
    );
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    let tree = Rc::new(TestTree::new());
    let root = tree.add("html", None);
    let body = tree.element(tree.add("body", Some(root)));
    assert_eq!(
        resolver.resolve(&body).get("background-color"),
        Some(&color_rgb(0, 128, 0))
    );
}

#[test]
fn style_query_uses_nearest_eligible_container_even_when_it_does_not_match() {
    let sheet = Stylesheet::parse(
        r"
            html { --mode: compact; container-name: outer Theme }
            body { --mode: roomy }
            @container style(--mode: compact) { span { color: red } }
            @container Theme style(--mode: compact) { span { background-color: green } }
            @container theme style(--mode: compact) { span { background-color: red } }
            @container style(--mode: roomy) { span { contain: layout paint } }
        ",
    );
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    let tree = Rc::new(TestTree::new());
    let html = tree.add("html", None);
    let body = tree.add("body", Some(html));
    let span = tree.element(tree.add("span", Some(body)));
    let style = resolver.resolve(&span);
    assert_ne!(style.get("color"), Some(&color_rgb(255, 0, 0)));
    assert_eq!(style.get("background-color"), Some(&color_rgb(0, 128, 0)));
    assert_eq!(
        style
            .get("contain")
            .map(crate::PropertyValue::serialize)
            .as_deref(),
        Some("layout paint")
    );
}

#[test]
fn named_marker_rules_respect_layers_conditions_and_case() {
    let sheet = Stylesheet::parse(
        r"
            @layer first, last;
            @layer last { @counter-style Stamp { system: cyclic; symbols: 'X' } }
            @layer first { @counter-style Stamp { system: cyclic; symbols: 'Y' } }
            @counter-style stamp { system: cyclic; symbols: 'Z' }
            @media (max-width: 500px) {
                @counter-style Stamp { system: cyclic; symbols: 'M' }
            }
            ul { list-style-type: Stamp }
            .lower { list-style-type: stamp }
        ",
    );
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    let tree = Rc::new(TestTree::new());
    let parent = tree.add("ul", None);
    let first = tree.element(tree.add("li", Some(parent)));
    let second = tree.element(tree.add("li", Some(parent)));
    second.add_class("lower");
    assert_eq!(
        resolver.resolve(&first).marker_text(1).as_deref(),
        Some("X. ")
    );
    assert_eq!(
        resolver.resolve(&second).marker_text(1).as_deref(),
        Some("Z. ")
    );
    resolver.set_media(MediaEnvironment {
        width: 400.0,
        ..media_env()
    });
    assert_eq!(
        resolver.resolve(&first).marker_text(2).as_deref(),
        Some("M. ")
    );
}

/// Computed `opacity` of `.a` after resolving at `time_ms` on the document
/// timeline.
fn animated_opacity(css: &str, time_ms: f64) -> Option<f64> {
    let sheet = Stylesheet::parse(css);
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    resolver.set_animation_time_ms(time_ms);
    let tree = Rc::new(TestTree::new());
    let node = tree.add("div", None);
    let element = tree.element(node);
    element.add_class("a");
    match resolver.resolve(&element).get("opacity") {
        Some(crate::computed::PropertyValue::Number(value)) => Some(*value),
        _ => None,
    }
}

/// Spec: CSS Animations 1 §4.9. A running animation advances on the
/// document timeline instead of freezing at its first keyframe.
#[test]
fn css_animation_samples_the_document_timeline() {
    let forwards = "@keyframes fade { from { opacity: 0 } to { opacity: 1 } }
            .a { animation: fade 1000ms linear forwards }";
    assert_eq!(animated_opacity(forwards, 0.0), Some(0.0));
    assert_eq!(animated_opacity(forwards, 250.0), Some(0.25));
    assert_eq!(animated_opacity(forwards, 500.0), Some(0.5));
    assert_eq!(animated_opacity(forwards, 1000.0), Some(1.0));
    // `forwards` keeps the end frame past the active interval.
    assert_eq!(animated_opacity(forwards, 4000.0), Some(1.0));
}

#[test]
fn animation_without_forwards_reverts_to_the_base_style() {
    let css = "@keyframes fade { from { opacity: 0 } to { opacity: 1 } }
            .a { opacity: 0.25; animation: fade 1000ms linear }";
    assert_eq!(animated_opacity(css, 500.0), Some(0.5));
    assert_eq!(animated_opacity(css, 1500.0), Some(0.25));
}

#[test]
fn backwards_fill_paints_the_from_value_before_a_positive_delay() {
    let css = "@keyframes fade { from { opacity: 0 } to { opacity: 1 } }
            .a { opacity: 0.25; animation: fade 1000ms 500ms linear backwards }";
    assert_eq!(animated_opacity(css, 100.0), Some(0.0));
    assert_eq!(animated_opacity(css, 1000.0), Some(0.5));
}

#[test]
fn infinite_iteration_wraps_and_differs_between_quarters() {
    let css = "@keyframes pulse { from { opacity: 0.2 } to { opacity: 1 } }
            .a { animation: pulse 1000ms linear infinite }";
    assert_eq!(animated_opacity(css, 250.0), Some(0.4));
    assert_eq!(animated_opacity(css, 750.0), Some(0.8));
    assert_eq!(animated_opacity(css, 1250.0), Some(0.4));
}

#[test]
fn paused_animation_holds_its_pause_offset_across_document_time() {
    let paused = "@keyframes fade { from { opacity: 0 } to { opacity: 1 } }
            .a { opacity: 0.25; animation: fade 1000ms -400ms linear paused }";
    assert_eq!(animated_opacity(paused, 0.0), Some(0.4));
    assert_eq!(animated_opacity(paused, 2000.0), Some(0.4));
    let running = "@keyframes fade { from { opacity: 0 } to { opacity: 1 } }
            .a { opacity: 0.25; animation: fade 1000ms -400ms linear }";
    assert_eq!(animated_opacity(running, 0.0), Some(0.4));
    assert_eq!(animated_opacity(running, 2000.0), Some(0.25));
}

#[test]
fn important_declaration_beats_paused_marker() {
    let sheet = Stylesheet::parse(
        r"
            @keyframes switch { from { list-style-type: decimal } to { list-style-type: lower-alpha } }
            ol { animation: switch 2s -1s paused linear; list-style-type: upper-roman !important }
        ",
    );
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    let tree = Rc::new(TestTree::new());
    let list = tree.element(tree.add("ol", None));
    assert_eq!(
        resolver.resolve(&list).marker_text(4).as_deref(),
        Some("IV. ")
    );
}

#[test]
fn resolves_cascade_specificity_inheritance_and_var() {
    let css = "
            div { color: blue; --brand: rgb(1, 2, 3); }
            .a { color: red; }
            #x { border-top-width: 5px; }
            span { color: var(--brand); margin: 1px 2px 3px 4px; }
        ";
    let sheet = Stylesheet::parse(css);
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    let tree = Rc::new(TestTree::new());
    let div_idx = tree.add("div", None);
    let span_idx = tree.add("span", Some(div_idx));
    let div = tree.element(div_idx);
    div.add_class("a");
    div.set_id("x");
    let div_style = resolver.resolve(&div);
    assert_eq!(
        div_style.properties.get("color"),
        Some(&color_rgb(255, 0, 0))
    );
    let span = tree.element(span_idx);
    let span_style = resolver.resolve(&span);
    assert!(matches!(
        span_style.properties.get("color"),
        Some(crate::computed::PropertyValue::Color(_))
    ));
    assert!(matches!(
        span_style.properties.get("margin-left"),
        Some(crate::computed::PropertyValue::LengthPercentage(_))
    ));
}

#[test]
fn first_line_color_comes_from_the_pseudo_not_the_element() {
    let sheet =
        Stylesheet::parse("div { color: red } div::first-line { display: none; color: green }");
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    let tree = Rc::new(TestTree::new());
    let div_idx = tree.add("div", None);
    let plain_idx = tree.add("span", Some(div_idx));
    let blue_idx = tree.add("span", Some(div_idx));
    let inherit_idx = tree.add("span", Some(div_idx));
    let current_idx = tree.add("span", Some(div_idx));
    let div = tree.element(div_idx);
    let div_style = resolver.resolve(&div);
    assert_eq!(div_style.get("color"), Some(&color_rgb(255, 0, 0)));
    assert!(div_style.specifies_concrete_color());

    let first = resolver.resolve_first_line(&div, &div_style);
    assert!(first.as_ref().is_some_and(|style| {
        style.get("color") == Some(&color_rgb(0, 128, 0))
            && style.specifies_concrete_color()
            && !style.properties.contains_key("display")
    }));

    let plain = tree.element(plain_idx);
    let plain_style = resolver.resolve(&plain);
    assert!(!plain_style.specifies_concrete_color());
    assert!(!plain_style.specified.contains("color"));

    let blue = tree.element(blue_idx);
    blue.set_attr("style", "color: blue");
    let blue_style = resolver.resolve(&blue);
    assert_eq!(blue_style.get("color"), Some(&color_rgb(0, 0, 255)));
    assert!(blue_style.specifies_concrete_color());

    let inherited = tree.element(inherit_idx);
    inherited.set_attr("style", "color: inherit");
    let inherited_style = resolver.resolve(&inherited);
    assert_eq!(inherited_style.get("color"), Some(&color_rgb(255, 0, 0)));
    assert!(inherited_style.specified.contains("color"));
    assert!(!inherited_style.specifies_concrete_color());

    let current = tree.element(current_idx);
    current.set_attr("style", "color: currentcolor");
    let current_style = resolver.resolve(&current);
    assert_eq!(current_style.get("color"), Some(&color_rgb(255, 0, 0)));
    assert!(current_style.specified.contains("color"));
    assert!(!current_style.specifies_concrete_color());
}

#[test]
fn invalid_declarations_never_enter_computed_style() {
    let sheet = Stylesheet::parse(
        "div { color: not-a-real-color; width: nonsense; made-up-property: x; margin-top: 4px; }",
    );
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    let tree = Rc::new(TestTree::new());
    let idx = tree.add("div", None);
    let el = tree.element(idx);
    let style = resolver.resolve(&el);
    // The invalid color declaration is dropped before the cascade. Computed styles are
    // sparse: undeclared properties materialize their initial values through
    // `initial_value()` at consumption time, so `color` is absent here rather than
    // carrying the invalid token stream — critically, it is never the invalid value.
    assert!(!style.properties.contains_key("color"));
    assert_eq!(
        crate::computed::initial_value("color"),
        Some(crate::computed::PropertyValue::Color(
            ae_css::color::Rgba::from_u8(0, 0, 0, 255)
        ))
    );
    assert!(!style.properties.contains_key("width"));
    assert!(!style.properties.contains_key("made-up-property"));
    assert!(matches!(
        style.properties.get("margin-top"),
        Some(crate::computed::PropertyValue::LengthPercentage(_))
    ));
}

#[test]
fn inline_style_is_element_attached_and_parent_inline_inherits() {
    let tree = Rc::new(TestTree::new());
    let div_idx = tree.add("div", None);
    let span_idx = tree.add("span", Some(div_idx));
    let div = tree.element(div_idx);
    div.set_attr("style", "color: rgb(9, 9, 9); --brand: rgb(7, 7, 7)");
    let sheet = Stylesheet::parse(
        "@layer a { div { color: rgb(1, 1, 1) !important; } } span { color: var(--brand); }",
    );
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    let div_style = resolver.resolve(&div);
    // Important beats element-attached normal (importance first).
    assert_eq!(div_style.properties.get("color"), Some(&color_rgb(1, 1, 1)));
    // Parent inline custom property inherits into the child's var() substitution.
    let span = tree.element(span_idx);
    let span_style = resolver.resolve(&span);
    assert!(matches!(
        span_style.properties.get("color"),
        Some(crate::computed::PropertyValue::Color(_))
    ));
}

#[test]
fn inline_important_beats_layered_author_important() {
    let tree = Rc::new(TestTree::new());
    let idx = tree.add("div", None);
    let el = tree.element(idx);
    el.set_attr("style", "color: rgb(4, 4, 4) !important");
    let sheet = Stylesheet::parse("@layer a { div { color: rgb(1, 1, 1) !important; } }");
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    let style = resolver.resolve(&el);
    assert_eq!(style.properties.get("color"), Some(&color_rgb(4, 4, 4)));
}

#[test]
fn nested_layer_direct_rules_beat_nested_sublayer_normal() {
    // Probe regression: direct normal rules in @layer a must beat rules in nested a.b.
    let sheet = Stylesheet::parse(
        "@layer a { @layer b { div { color: rgb(1, 1, 1); } } div { color: rgb(2, 2, 2); } }",
    );
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    let tree = Rc::new(TestTree::new());
    let idx = tree.add("div", None);
    let el = tree.element(idx);
    let style = resolver.resolve(&el);
    assert_eq!(style.properties.get("color"), Some(&color_rgb(2, 2, 2)));
}

#[test]
fn cross_sheet_layers_merge_by_name_in_document_order() {
    let sheet1 = Stylesheet::parse("@layer x { div { color: rgb(1, 1, 1); } }");
    let sheet2 = Stylesheet::parse("@layer x { div { color: rgb(2, 2, 2); } }");
    let mut resolver = StyleResolver::new(&[sheet1, sheet2], media_env());
    let tree = Rc::new(TestTree::new());
    let idx = tree.add("div", None);
    let el = tree.element(idx);
    let style = resolver.resolve(&el);
    // Same layer: later document order wins.
    assert_eq!(style.properties.get("color"), Some(&color_rgb(2, 2, 2)));
}

#[test]
fn var_cycle_uses_fallback_and_custom_case_preserved() {
    let sheet = Stylesheet::parse(
        "div { --x: var(--y); --y: var(--x); --A: rgb(5, 5, 5); color: var(--x, rgb(3, 3, 3)); }
             span { color: var(--A); border-top-color: var(--a, rgb(6, 6, 6)); }",
    );
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    let tree = Rc::new(TestTree::new());
    let div_idx = tree.add("div", None);
    let span_idx = tree.add("span", Some(div_idx));
    let div = tree.element(div_idx);
    let div_style = resolver.resolve(&div);
    // Cyclic --x is guaranteed-invalid → fallback rgb(3,3,3) applies.
    assert_eq!(div_style.properties.get("color"), Some(&color_rgb(3, 3, 3)));
    let span = tree.element(span_idx);
    let span_style = resolver.resolve(&span);
    // --A (uppercase) is distinct from --a: var(--A) resolves, var(--a) misses → fallback.
    assert!(matches!(
        span_style.properties.get("color"),
        Some(crate::computed::PropertyValue::Color(_))
    ));
    assert_eq!(
        span_style.properties.get("border-top-color"),
        Some(&color_rgb(6, 6, 6))
    );
}

#[test]
fn custom_properties_compute_with_substitution() {
    let sheet = Stylesheet::parse("div { --a: rgb(1, 1, 1); --b: var(--a); }");
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    let tree = Rc::new(TestTree::new());
    let idx = tree.add("div", None);
    let el = tree.element(idx);
    let style = resolver.resolve(&el);
    // Computed --b must be the substituted stream, not raw var(--a) tokens.
    let b = style.custom_properties.get("--b");
    assert!(b.is_some());
    if let Some(b) = b {
        assert!(!b.iter().any(|v| matches!(
            v,
            ComponentValue::Function { name, .. } if name.eq_ignore_ascii_case("var")
        )));
    }
}

#[test]
fn media_and_supports_conditions_gate_rules() {
    let sheet = Stylesheet::parse(
        "@media (width > 5000px) { div { color: rgb(9, 9, 9); } }
             @media (width > 500px) { div { border-top-width: 3px; } }
             @supports (display: grid) { div { margin-top: 7px; } }
             @supports (color: not-a-real-color) { div { margin-left: 9px; } }",
    );
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    let tree = Rc::new(TestTree::new());
    let idx = tree.add("div", None);
    let el = tree.element(idx);
    let style = resolver.resolve(&el);
    assert!(!matches!(
        style.properties.get("color"),
        Some(crate::computed::PropertyValue::Color(c)) if c.to_u8_rgba() == [9, 9, 9, 255]
    ));
    assert!(matches!(
        style.properties.get("border-top-width"),
        Some(crate::computed::PropertyValue::LengthPercentage(_))
    ));
    assert!(matches!(
        style.properties.get("margin-top"),
        Some(crate::computed::PropertyValue::LengthPercentage(_))
    ));
    assert!(!style.properties.contains_key("margin-left"));
}

#[test]
fn revert_rolls_back_to_lower_origin_and_unset_fallback() {
    let tree = Rc::new(TestTree::new());
    let idx = tree.add("div", None);
    let el = tree.element(idx);
    // The second declaration wins the author cascade, but `revert` rolls the property
    // back to lower origins. The UA stylesheet carries no border-top-width for div, so
    // nothing survives the rollback and the property must not be 1px.
    let sheet = Stylesheet::parse("div { border-top-width: 1px; border-top-width: revert; }");
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    let style = resolver.resolve(&el);
    assert!(!matches!(
        style.properties.get("border-top-width"),
        Some(crate::computed::PropertyValue::LengthPercentage(
            ae_css::values::LengthPercentage::Length(_, _)
        ))
    ));
}

#[test]
fn important_inline_and_layer_precedence() {
    let sheet = Stylesheet::parse(
        "@layer a, b; @layer a { div { color: rgb(1, 1, 1); } } @layer b { div { color: rgb(2, 2, 2); } } div { color: rgb(3, 3, 3); }",
    );
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    let tree = Rc::new(TestTree::new());
    let idx = tree.add("div", None);
    let el = tree.element(idx);
    let style = resolver.resolve(&el);
    // Unlayered beats layered for normal declarations.
    assert_eq!(style.properties.get("color"), Some(&color_rgb(3, 3, 3)));
    // Element-attached inline beats unlayered rule-mapped author normal.
    el.set_attr("style", "color: rgb(4, 4, 4)");
    let style = resolver.resolve(&el);
    assert_eq!(style.properties.get("color"), Some(&color_rgb(4, 4, 4)));
}

#[test]
fn identical_elements_share_computed_style_instances() {
    let sheet = Stylesheet::parse("div span { color: rgb(1, 2, 3); }");
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    let tree = Rc::new(TestTree::new());
    let div_idx = tree.add("div", None);
    let s1 = tree.add("span", Some(div_idx));
    let s2 = tree.add("span", Some(div_idx));
    let first = resolver.resolve(&tree.element(s1));
    let second = resolver.resolve(&tree.element(s2));
    // Same parent, same matched rules, no inline: sharing cache must dedupe.
    assert!(Arc::ptr_eq(&first, &second));
}

#[test]
fn list_images_select_the_scheme_before_inheritance() {
    let css = "ul { color-scheme: light dark; list-style-image: light-dark(image(blue), none); }
                   li { color-scheme: only light; list-style-image: light-dark(image(red), bogus); }";
    let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
    let tree = Rc::new(TestTree::new());
    let parent = tree.add("ul", None);
    let item = tree.element(tree.add("li", Some(parent)));
    assert_eq!(
        resolver.resolve(&item).list_image_css_text(),
        "image(rgb(0, 0, 255))"
    );
    resolver.set_media(MediaEnvironment {
        prefers_color_scheme: "dark".to_owned(),
        ..media_env()
    });
    assert_eq!(
        resolver.resolve(&item).list_image_css_text(),
        "image(rgba(0, 0, 0, 0))"
    );
}

#[test]
fn parse_component_values_str_smoke() {
    assert_eq!(parse_component_values_str("1px").len(), 1);
}
