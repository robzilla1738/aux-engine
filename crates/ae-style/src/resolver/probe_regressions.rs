//! Regression tests mirroring the adversarial probe suite: each test names the exact
//! spec-derived behavior that must not regress.
use super::*;
use crate::element::TestTree;
use ae_css::parser::ComponentValue;
use ae_css::tokenizer::Token;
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

/// Used-value resolution for tests: live dynamics resolve against the
/// style's own computed `color`, matching the paint-time behavior.
fn used_color(
    style: &crate::computed::ComputedStyle,
    property: &str,
) -> Option<crate::computed::PropertyValue> {
    let current = style.current_color();
    match style.get(property) {
        Some(crate::computed::PropertyValue::Color(color)) => {
            Some(crate::computed::PropertyValue::Color(*color))
        }
        Some(crate::computed::PropertyValue::DynamicColor(dynamic)) => Some(
            crate::computed::PropertyValue::Color(dynamic.resolve(current, false)),
        ),
        _ => None,
    }
}

fn px(value: f64) -> crate::computed::PropertyValue {
    crate::computed::PropertyValue::LengthPercentage(ae_css::values::LengthPercentage::Length(
        value,
        ae_css::values::LengthUnit::Px,
    ))
}

fn resolve_single(css: &str) -> Arc<ComputedStyle> {
    let tree = Rc::new(TestTree::new());
    let idx = tree.add("div", None);
    let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
    resolver.resolve(&tree.element(idx))
}

#[test]
fn root_relative_font_sizes_use_the_initial_basis_once() {
    let tree = Rc::new(TestTree::new());
    let root = tree.add("html", None);
    let child = tree.add("div", Some(root));
    let nested = tree.add("span", Some(child));
    let mut resolver = StyleResolver::new(
        &[Stylesheet::parse(
            "html { font-size: 2rem; line-height: 1.5 } div { font-size: .5rem } span { font-size: calc(1rlh + 1em) }",
        )],
        media_env(),
    );
    assert_eq!(
        resolver.resolve(&tree.element(root)).font_size_px(),
        Some(32.0)
    );
    assert_eq!(
        resolver.resolve(&tree.element(child)).font_size_px(),
        Some(16.0)
    );
    assert_eq!(
        resolver.resolve(&tree.element(nested)).font_size_px(),
        Some(64.0)
    );
}

#[test]
fn logical_padding_uses_the_cascaded_flow_and_precedence() {
    for (css, side, expected) in [
        (
            "direction:rtl; padding-inline-start:9px",
            "padding-right",
            9.0,
        ),
        (
            "padding-inline-start:9px; padding-left:7px",
            "padding-left",
            7.0,
        ),
        (
            "padding-left:7px; padding-inline-start:9px",
            "padding-left",
            9.0,
        ),
        (
            "padding-inline-start:9px!important; padding:7px",
            "padding-left",
            9.0,
        ),
        (
            "writing-mode:vertical-rl; padding-inline-start:9px",
            "padding-top",
            9.0,
        ),
        (
            "writing-mode:vertical-lr; direction:rtl; padding-inline-start:9px",
            "padding-bottom",
            9.0,
        ),
    ] {
        let style = resolve_single(&format!("div {{ {css} }}"));
        assert_eq!(style.get(side), Some(&px(expected)), "{css}");
        assert_eq!(style.get("padding-inline-start"), style.get(side), "{css}");
    }
}

#[test]
fn cross_sheet_order_concatenates_document_order() {
    let sheet1 =
        Stylesheet::parse(".dummy-before { color: rgb(9, 9, 9); } div { color: rgb(1, 1, 1); }");
    let sheet2 = Stylesheet::parse("div { color: rgb(2, 2, 2); }");
    let mut resolver = StyleResolver::new(&[sheet1, sheet2], media_env());
    let tree = Rc::new(TestTree::new());
    let idx = tree.add("div", None);
    let style = resolver.resolve(&tree.element(idx));
    assert_eq!(style.properties.get("color"), Some(&color_rgb(2, 2, 2)));
}

#[test]
fn scoped_finite_proximity_beats_unscoped_infinite_on_tie() {
    let css = "@scope (.card) { div { color: rgb(1, 1, 1); } } div { color: rgb(2, 2, 2); }";
    let tree = Rc::new(TestTree::new());
    let main = tree.add("main", None);
    let card = tree.add("section", Some(main));
    let target = tree.add("div", Some(card));
    tree.element(card).add_class("card");
    let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
    let style = resolver.resolve(&tree.element(target));
    assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));
}

#[test]
fn nested_scope_proximity_uses_innermost_root_only() {
    let css = "
          @scope (.outer) { @scope (.mid) { div { color: rgb(1, 1, 1); } } }
          @scope (.outer) { div { color: rgb(2, 2, 2); } }
        ";
    let tree = Rc::new(TestTree::new());
    let outer = tree.add("section", None);
    let a = tree.add("article", Some(outer));
    let b = tree.add("article", Some(a));
    let mid = tree.add("section", Some(b));
    let target = tree.add("div", Some(mid));
    tree.element(outer).add_class("outer");
    tree.element(mid).add_class("mid");
    let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
    let style = resolver.resolve(&tree.element(target));
    assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));
}

#[test]
fn scope_limit_element_itself_is_excluded() {
    let css = "@scope (.outer) to (.limit) { .limit { color: rgb(1, 1, 1); } }";
    let tree = Rc::new(TestTree::new());
    let outer = tree.add("section", None);
    let limit = tree.add("div", Some(outer));
    tree.element(outer).add_class("outer");
    tree.element(limit).add_class("limit");
    let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
    let style = resolver.resolve(&tree.element(limit));
    assert!(!style.properties.contains_key("color"));
}

#[test]
fn scope_pseudo_denotes_scoping_root_and_relative_selectors_work() {
    let tree = Rc::new(TestTree::new());
    let main = tree.add("main", None);
    let card = tree.add("section", Some(main));
    let target = tree.add("div", Some(card));
    tree.element(card).add_class("card");

    let css = "@scope (.card) { :scope { color: rgb(1, 1, 1); } }";
    let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
    let style = resolver.resolve(&tree.element(card));
    assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));

    let css = "@scope (.card) { > div { color: rgb(1, 1, 1); } }";
    let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
    let style = resolver.resolve(&tree.element(target));
    assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));

    let css = "@scope (.card) { :scope > div { color: rgb(1, 1, 1); } }";
    let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
    let style = resolver.resolve(&tree.element(target));
    assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));
}

#[test]
fn false_conditional_does_not_establish_layer_order() {
    let css = "
          @media (width: 1px) { @layer a { } }
          @layer b { div { color: rgb(1, 1, 1); } }
          @layer a { div { color: rgb(2, 2, 2); } }
        ";
    let style = resolve_single(css);
    assert_eq!(style.properties.get("color"), Some(&color_rgb(2, 2, 2)));
}

#[test]
fn namespaces_are_lexical_per_stylesheet() {
    let sheet1 = Stylesheet::parse(
        "@namespace x \"http://www.w3.org/1999/xhtml\"; x|div { color: rgb(1, 1, 1); }",
    );
    let sheet2 = Stylesheet::parse("@namespace x \"http://www.w3.org/2000/svg\";");
    let tree = Rc::new(TestTree::new());
    let idx = tree.add("div", None);
    let mut resolver = StyleResolver::new(&[sheet1, sheet2], media_env());
    let style = resolver.resolve(&tree.element(idx));
    assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));
}

#[test]
fn namespaced_attribute_never_matches_no_namespace_attribute() {
    let css = "@namespace x \"urn:example\"; [x|data-v] { color: rgb(1, 1, 1); }";
    let tree = Rc::new(TestTree::new());
    let idx = tree.add("div", None);
    tree.element(idx).set_attr("data-v", "yes");
    let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
    let style = resolver.resolve(&tree.element(idx));
    assert!(!style.properties.contains_key("color"));
}

#[test]
fn invalid_shorthand_component_invalidates_whole_shorthand() {
    let style = resolve_single("div { margin: 1px nonsense; }");
    assert!(!style.properties.contains_key("margin-top"));
    let style = resolve_single("div { margin: 1px 2px 3px 4px 5px; }");
    assert!(!style.properties.contains_key("margin"));
    assert!(!style.properties.contains_key("margin-top"));
}

#[test]
fn all_shorthand_resets_longhands_with_currentcolor_resolution() {
    let style = resolve_single(
        "div { color: rgb(1, 1, 1); border-top-color: rgb(2, 2, 2); all: initial; }",
    );
    assert_eq!(style.properties.get("color"), Some(&color_rgb(0, 0, 0)));
    // Used-value model: the `currentcolor` initial value stays live and
    // resolves against the element's own (initial black) color at use.
    assert!(matches!(
        style.properties.get("border-top-color"),
        Some(crate::computed::PropertyValue::DynamicColor(_))
    ));
    assert_eq!(
        used_color(&style, "border-top-color"),
        Some(color_rgb(0, 0, 0))
    );
}

#[test]
fn post_var_substitution_is_revalidated_and_keywords_honored() {
    // nonsense substituted into color is invalid at computed-value time, not a keyword.
    let style = resolve_single("div { --x: nonsense; color: var(--x); }");
    assert!(!matches!(
        style.properties.get("color"),
        Some(crate::computed::PropertyValue::Keyword(k)) if k == "nonsense"
    ));
    // CSS-wide keyword arriving through var() fallback is honored.
    let style = resolve_single("div { color: var(--missing, initial); }");
    assert_eq!(style.properties.get("color"), Some(&color_rgb(0, 0, 0)));
}

#[test]
fn custom_property_wide_keywords_at_cascaded_value_time() {
    // revert rolls the custom property back; nothing remains → fallback applies.
    let style =
        resolve_single("div { --x: rgb(1, 1, 1); --x: revert; color: var(--x, rgb(2, 2, 2)); }");
    assert_eq!(style.properties.get("color"), Some(&color_rgb(2, 2, 2)));
    // initial on a custom property is the guaranteed-invalid value → fallback applies.
    let style =
        resolve_single("div { --x: rgb(1, 1, 1); --x: initial; color: var(--x, rgb(2, 2, 2)); }");
    assert_eq!(style.properties.get("color"), Some(&color_rgb(2, 2, 2)));
}

#[test]
fn empty_custom_property_is_valid_empty_stream() {
    let style = resolve_single("div { --x:; color: var(--x, rgb(2, 2, 2)); }");
    assert!(style.custom_properties.contains_key("--x"));
}

#[test]
fn custom_property_inherit_keyword_inherits_computed_value() {
    let tree = Rc::new(TestTree::new());
    let div = tree.add("div", None);
    let span = tree.add("span", Some(div));
    let css = "div { --x: rgb(5, 5, 5); } span { --x: inherit; color: var(--x); }";
    let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
    let style = resolver.resolve(&tree.element(span));
    assert_eq!(style.properties.get("color"), Some(&color_rgb(5, 5, 5)));
}

#[test]
fn property_registration_initial_participates() {
    let css = "@property --brand { syntax: '<color>'; inherits: false; initial-value: rgb(1, 1, 1); } div { color: var(--brand, rgb(2, 2, 2)); }";
    let style = resolve_single(css);
    assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));
}

#[test]
fn property_length_zero_canonicalizes_to_px_for_calc() {
    // Spec: CSS Properties & Values API 1 §2.4 — unitless `0` in a registered
    // `<length>` computes to `0px` so `calc(8px + var(--x) / 4)` remains a valid length.
    let css = r#"
            @property --overscroll { syntax: "<length>"; inherits: false; initial-value: 0; }
            @property --corner { syntax: "<length>"; inherits: false; initial-value: 0; }
            div {
                --inset: 8px;
                --radius: 12px;
                --gutter: calc(var(--inset) + var(--overscroll) / 4);
                --corner: calc(var(--radius) + var(--overscroll) / 4);
                margin-left: var(--gutter);
                margin-right: var(--corner);
            }
        "#;
    let style = resolve_single(css);
    let resolve_px = |prop: &str| match style.properties.get(prop) {
        Some(crate::PropertyValue::LengthPercentage(lp)) => {
            lp.resolve(&ae_css::ValueContext::default())
        }
        _ => None,
    };
    assert_eq!(resolve_px("margin-left"), Some(8.0));
    assert_eq!(resolve_px("margin-right"), Some(12.0));
}

#[test]
fn uppercase_html_type_selectors_index_and_bloom_correctly() {
    let style = resolve_single("DIV { color: rgb(1, 1, 1); }");
    assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));

    let css = "DIV SECTION span { color: rgb(1, 1, 1); }";
    let tree = Rc::new(TestTree::new());
    let div = tree.add("div", None);
    let section = tree.add("section", Some(div));
    let span = tree.add("span", Some(section));
    let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
    let style = resolver.resolve(&tree.element(span));
    assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));
}

#[test]
fn styles_no_recent_cascade_used_are_released() {
    let tree = Rc::new(TestTree::new());
    let steady = tree.add("main", None);
    let changing = tree.add("p", None);
    let mut resolver = StyleResolver::new(
        &[Stylesheet::parse("main { color: rgb(1, 1, 1) }")],
        media_env(),
    );
    let first = resolver.resolve(&tree.element(steady));
    let mut kept = Vec::new();
    for pass in 0..20 {
        tree.element(changing)
            .set_attr("style", &format!("width: {pass}px"));
        assert!(Arc::ptr_eq(
            &first,
            &resolver.resolve(&tree.element(steady))
        ));
        let _changed = resolver.resolve(&tree.element(changing));
        resolver.finish_pass();
        kept.push(resolver.sharing_cache.values().map(Vec::len).sum::<usize>());
    }
    assert_eq!(kept[5], kept[19], "a changing page adds up: {kept:?}");
}

#[test]
fn sharing_does_not_merge_different_specificity_matches() {
    let css = "#x, .low { color: rgb(1, 1, 1); } .mid { color: rgb(2, 2, 2); }";
    let tree = Rc::new(TestTree::new());
    let parent = tree.add("main", None);
    let high = tree.add("span", Some(parent));
    let low = tree.add("span", Some(parent));
    tree.element(high).set_id("x");
    tree.element(high).add_class("mid");
    tree.element(low).add_class("low");
    tree.element(low).add_class("mid");
    let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
    let high_style = resolver.resolve(&tree.element(high));
    let low_style = resolver.resolve(&tree.element(low));
    assert_eq!(
        high_style.properties.get("color"),
        Some(&color_rgb(1, 1, 1))
    );
    assert_eq!(low_style.properties.get("color"), Some(&color_rgb(2, 2, 2)));
    assert!(!Arc::ptr_eq(&high_style, &low_style));
}

#[test]
fn rolled_back_lower_layer_keywords_keep_meaning() {
    let css = "
          main { color: rgb(9, 9, 9); }
          @layer low { span { color: initial; } }
          @layer high { span { color: revert-layer; } }
        ";
    let tree = Rc::new(TestTree::new());
    let main = tree.add("main", None);
    let span = tree.add("span", Some(main));
    let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
    let style = resolver.resolve(&tree.element(span));
    assert_eq!(style.properties.get("color"), Some(&color_rgb(0, 0, 0)));
}

#[test]
fn supports_structural_and_display_validation() {
    let style = resolve_single(
        "@supports (grid-template-columns: nonsense) { div { color: rgb(1, 1, 1); } }",
    );
    assert!(!style.properties.contains_key("color"));
    let style =
        resolve_single("@supports (display: block inline) { div { color: rgb(1, 1, 1); } }");
    assert!(!style.properties.contains_key("color"));
    // Valid display combinations still support.
    let style = resolve_single("@supports (display: block flow) { div { color: rgb(1, 1, 1); } }");
    assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));
}

#[test]
fn top_level_nesting_selector_behaves_as_scope() {
    let style = resolve_single("& { color: rgb(1, 1, 1); }");
    assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));
}

#[test]
fn unregistered_custom_element_is_not_defined() {
    let tree = Rc::new(TestTree::new());
    let idx = tree.add("x-never-registered", None);
    let el = tree.element(idx);
    let namespaces = HashMap::new();
    let parsed = ae_css::selector::parse_selector_list_str("x-never-registered:defined");
    assert!(parsed.is_ok());
    if let Ok(list) = parsed {
        assert!(!crate::matcher::matches_selector_list(
            &list,
            &el,
            &crate::matcher::MatchingContext::unscoped(&namespaces)
        ));
    }
}

#[derive(Clone)]
struct SvgNode {
    id: usize,
    tag: String,
    parent: Option<Rc<SvgNode>>,
}

impl PartialEq for SvgNode {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Element for SvgNode {
    fn tag_name(&self) -> String {
        self.tag.clone()
    }
    fn namespace(&self) -> String {
        "http://www.w3.org/2000/svg".to_owned()
    }
    fn id(&self) -> Option<String> {
        None
    }
    fn has_class(&self, _: &str) -> bool {
        false
    }
    fn class_attr(&self) -> Option<String> {
        None
    }
    fn attribute(&self, _: &str) -> Option<String> {
        None
    }
    fn parent_element(&self) -> Option<Self> {
        self.parent.as_deref().cloned()
    }
    fn prev_sibling_element(&self) -> Option<Self> {
        None
    }
    fn next_sibling_element(&self) -> Option<Self> {
        None
    }
    fn first_child_element(&self) -> Option<Self> {
        None
    }
    fn is_empty_element(&self) -> bool {
        true
    }
    fn is_root(&self) -> bool {
        self.parent.is_none()
    }
    fn state(&self) -> crate::element::ElementState {
        crate::element::ElementState::default()
    }
}

#[test]
fn has_with_bloom_descendants_siblings_and_mixed_case_svg_ancestor() {
    // P0-1a: `div:has(.a .b)` and `div:has(> .a .b)` through StyleResolver (Bloom active).
    for css in [
        "div:has(.a .b) { color: rgb(1, 2, 3); }",
        "div:has(> .a .b) { color: rgb(1, 2, 3); }",
    ] {
        let tree = Rc::new(TestTree::new());
        let div = tree.add("div", None);
        let sec = tree.add("section", Some(div));
        let span = tree.add("span", Some(sec));
        tree.element(sec).add_class("a");
        tree.element(span).add_class("b");
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
        let style = resolver.resolve(&tree.element(div));
        assert_eq!(style.get("color"), Some(&color_rgb(1, 2, 3)), "{css}");
    }

    // P0-1c: `div:has(+ .a .b)` and `div:has(~ .a > .b)` and `div:has(+ .a + .b)`.
    {
        let tree = Rc::new(TestTree::new());
        let root = tree.add("main", None);
        let div = tree.add("div", Some(root));
        let sec = tree.add("section", Some(root));
        let span = tree.add("span", Some(sec));
        let tail = tree.add("aside", Some(root));
        tree.element(sec).add_class("a");
        tree.element(span).add_class("b");
        tree.element(tail).add_class("c");

        let mut r1 = StyleResolver::new(
            &[Stylesheet::parse(
                "div:has(+ .a .b) { color: rgb(1, 2, 3); }",
            )],
            media_env(),
        );
        assert_eq!(
            r1.resolve(&tree.element(div)).get("color"),
            Some(&color_rgb(1, 2, 3))
        );

        let mut r2 = StyleResolver::new(
            &[Stylesheet::parse(
                "div:has(+ .a + .c) { color: rgb(4, 5, 6); }",
            )],
            media_env(),
        );
        assert_eq!(
            r2.resolve(&tree.element(div)).get("color"),
            Some(&color_rgb(4, 5, 6))
        );
    }
    {
        let tree = Rc::new(TestTree::new());
        let root = tree.add("main", None);
        let div = tree.add("div", Some(root));
        let _mid = tree.add("p", Some(root));
        let sec = tree.add("section", Some(root));
        let span = tree.add("span", Some(sec));
        tree.element(sec).add_class("a");
        tree.element(span).add_class("b");
        let mut resolver = StyleResolver::new(
            &[Stylesheet::parse(
                "div:has(~ .a > .b) { color: rgb(7, 8, 9); }",
            )],
            media_env(),
        );
        assert_eq!(
            resolver.resolve(&tree.element(div)).get("color"),
            Some(&color_rgb(7, 8, 9))
        );
    }

    // P0-1b: Bloom filter handles mixed-case SVG ancestor `<linearGradient>`.
    let svg = Rc::new(SvgNode {
        id: 1,
        tag: "svg".to_owned(),
        parent: None,
    });
    let grad = Rc::new(SvgNode {
        id: 2,
        tag: "linearGradient".to_owned(),
        parent: Some(Rc::clone(&svg)),
    });
    let stop = SvgNode {
        id: 3,
        tag: "stop".to_owned(),
        parent: Some(Rc::clone(&grad)),
    };
    let mut resolver = StyleResolver::new(
        &[Stylesheet::parse(
            "svg linearGradient stop { color: rgb(1, 2, 3); }",
        )],
        media_env(),
    );
    assert_eq!(
        resolver.resolve(&stop).get("color"),
        Some(&color_rgb(1, 2, 3))
    );
}

#[test]
fn conditional_layer_ordering_user_sheet_and_invalid_layer_block() {
    // P0-2: False @media @layer a must not claim early order against @layer b (#x) then @layer a (div).
    let css = "
            @media (width: 1px) { @layer a { } }
            @layer b { #x { color: rgb(1, 1, 1); } }
            @layer a { div { color: rgb(2, 2, 2); } }
        ";
    let tree = Rc::new(TestTree::new());
    let idx = tree.add("div", None);
    tree.element(idx).set_id("x");
    let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
    assert_eq!(
        resolver.resolve(&tree.element(idx)).get("color"),
        Some(&color_rgb(2, 2, 2))
    );

    // False @media @layer a followed by `@layer b, a;` -> a beats b even when b's rule is later.
    let style = resolve_single(
        "@media (width: 1px) { @layer a {} } @layer b, a; @layer a { div { color: rgb(2, 2, 2); } } @layer b { div { color: rgb(1, 1, 1); } }",
    );
    assert_eq!(style.get("color"), Some(&color_rgb(2, 2, 2)));

    // add_user_sheet also respects conditional @layer gating.
    let user_sheet = Stylesheet::parse(
        "@media (width: 1px) { @layer u1 { } } @layer u2 { #x { color: rgb(1, 1, 1); } } @layer u1 { div { color: rgb(2, 2, 2); } }",
    );
    let mut resolver = StyleResolver::new(&[], media_env());
    resolver.add_user_sheet(user_sheet);
    assert_eq!(
        resolver.resolve(&tree.element(idx)).get("color"),
        Some(&color_rgb(2, 2, 2))
    );

    // Invalid `@layer a, b { ... }` is discarded.
    let style = resolve_single("@layer a, b { div { color: rgb(1, 1, 1); } }");
    assert!(style.get("color").is_none());
}

#[test]
fn shorthand_atomicity_all_and_core_property_grammars() {
    let style = resolve_single("div { all: red; }");
    assert!(style.get("color").is_none());
    let style = resolve_single("@supports (all: red) { div { color: rgb(1, 1, 1); } }");
    assert!(style.get("color").is_none());
    let style = resolve_single("div { overflow: hidden bogus; }");
    assert!(style.get("overflow-x").is_none() && style.get("overflow-y").is_none());
    let style = resolve_single("div { overflow: hidden auto scroll; }");
    assert!(style.get("overflow").is_none() && style.get("overflow-x").is_none());
    let style = resolve_single(
        "div { gap: 10px 20px; overscroll-behavior: contain; font-size: medium; line-height: 20px; }",
    );
    assert!(style.get("row-gap").is_some());
    assert!(style.get("column-gap").is_some());
    assert_eq!(
        style.get("overscroll-behavior-x"),
        Some(&crate::computed::PropertyValue::Keyword(
            "contain".to_owned()
        ))
    );
    assert_eq!(
        style.get("font-size"),
        Some(&crate::computed::PropertyValue::Keyword(
            "medium".to_owned()
        ))
    );
    assert!(style.get("line-height").is_some());
}

#[test]
fn revert_and_revert_layer_inline_chained_user_important_and_custom() {
    // Inline `color: revert-layer` rolls back only inline, preserving unlayered author rule.
    {
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let el = tree.element(idx);
        el.set_attr("style", "color: revert-layer");
        let mut resolver = StyleResolver::new(
            &[Stylesheet::parse("div { color: rgb(1, 1, 1); }")],
            media_env(),
        );
        assert_eq!(
            resolver.resolve(&el).get("color"),
            Some(&color_rgb(1, 1, 1))
        );
    }

    // Chained 3-layer `revert-layer` resolves all the way down to layer a.
    {
        let style = resolve_single(
            "@layer a { div { color: rgb(1, 1, 1); } }
                 @layer b { div { color: revert-layer; } }
                 @layer c { div { color: revert-layer; } }",
        );
        assert_eq!(style.get("color"), Some(&color_rgb(1, 1, 1)));
    }

    // User !important `revert` excludes BOTH User and Author (including Author !important).
    {
        let author = Stylesheet::parse("div { color: rgb(255, 0, 0) !important; }");
        let user = Stylesheet::parse("div { color: revert !important; }");
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let mut resolver = StyleResolver::new(&[author], media_env());
        resolver.add_user_sheet(user);
        assert_ne!(
            resolver.resolve(&tree.element(idx)).get("color"),
            Some(&color_rgb(255, 0, 0))
        );
    }

    // Custom property `revert-layer` with no lower layer inherits from parent (unset semantics).
    {
        let css = "
                main { --x: rgb(7, 8, 9); }
                @layer a { div { --x: revert-layer; color: var(--x, rgb(2, 2, 2)); } }
            ";
        let tree = Rc::new(TestTree::new());
        let main = tree.add("main", None);
        let div = tree.add("div", Some(main));
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
        assert_eq!(
            resolver.resolve(&tree.element(div)).get("color"),
            Some(&color_rgb(7, 8, 9))
        );
    }
}

#[test]
fn currentcolor_and_at_property_validation_last_wins_and_gating() {
    // Explicit `border-top-color: currentcolor` stays live and resolves
    // to the element's computed `color` at used-value time.
    let style = resolve_single("div { color: rgb(200, 10, 20); border-top-color: currentcolor; }");
    assert!(matches!(
        style.get("border-top-color"),
        Some(crate::computed::PropertyValue::DynamicColor(_))
    ));
    assert_eq!(
        used_color(&style, "border-top-color"),
        Some(color_rgb(200, 10, 20))
    );

    // `color: currentcolor` inherits parent's `color` (CSS Color 4 §4.4).
    {
        let tree = Rc::new(TestTree::new());
        let main = tree.add("main", None);
        let div = tree.add("div", Some(main));
        let mut resolver = StyleResolver::new(
            &[Stylesheet::parse(
                "main { color: rgb(200, 10, 20); } div { color: currentcolor; }",
            )],
            media_env(),
        );
        assert_eq!(
            resolver.resolve(&tree.element(div)).get("color"),
            Some(&color_rgb(200, 10, 20))
        );
    }

    // `@property` rejects invalid direct and post-var() values, falling back to initial-value.
    let style = resolve_single(
        "@property --accent { syntax: '<color>'; inherits: false; initial-value: rgb(1, 2, 3); }
             div { --accent: not-a-color; color: var(--accent, rgb(9, 9, 9)); }",
    );
    assert_eq!(style.get("color"), Some(&color_rgb(1, 2, 3)));

    let style = resolve_single(
        "@property --accent { syntax: '<color>'; inherits: false; initial-value: rgb(1, 2, 3); }
             div { --raw: not-a-color; --accent: var(--raw); color: var(--accent, rgb(9, 9, 9)); }",
    );
    assert_eq!(style.get("color"), Some(&color_rgb(1, 2, 3)));

    // `@property` with `inherits: true` falls back to parent's valid value when child is invalid.
    {
        let tree = Rc::new(TestTree::new());
        let main = tree.add("main", None);
        let div = tree.add("div", Some(main));
        let css = "
                @property --accent { syntax: '<color>'; inherits: true; initial-value: rgb(1, 2, 3); }
                main { --accent: rgb(4, 5, 6); }
                div { --accent: not-a-color; color: var(--accent, rgb(9, 9, 9)); }
            ";
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
        assert_eq!(
            resolver.resolve(&tree.element(div)).get("color"),
            Some(&color_rgb(4, 5, 6))
        );
    }

    // Last-wins across stylesheets.
    {
        let s1 = Stylesheet::parse(
            "@property --p { syntax: '<color>'; inherits: false; initial-value: rgb(1, 1, 1); }",
        );
        let s2 = Stylesheet::parse(
            "@property --p { syntax: '<color>'; inherits: false; initial-value: rgb(2, 2, 2); } div { color: var(--p); }",
        );
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let mut resolver = StyleResolver::new(&[s1, s2], media_env());
        assert_eq!(
            resolver.resolve(&tree.element(idx)).get("color"),
            Some(&color_rgb(2, 2, 2))
        );
    }

    // `@property` inside false `@media` is inactive.
    let style = resolve_single(
        "@media (width: 1px) { @property --g { syntax: '<color>'; inherits: false; initial-value: rgb(1, 1, 1); } }
             div { color: var(--g, rgb(2, 2, 2)); }",
    );
    assert_eq!(style.get("color"), Some(&color_rgb(2, 2, 2)));
}

#[test]
fn scope_comma_relative_scope_limit_and_nested_not_ampersand() {
    // P0-6a: `@scope (.card) { > div, > span { ... } }`
    {
        let tree = Rc::new(TestTree::new());
        let card = tree.add("section", None);
        let div = tree.add("div", Some(card));
        let span = tree.add("span", Some(card));
        tree.element(card).add_class("card");
        let mut resolver = StyleResolver::new(
            &[Stylesheet::parse(
                "@scope (.card) { > div, > span { color: rgb(1, 2, 3); } }",
            )],
            media_env(),
        );
        assert_eq!(
            resolver.resolve(&tree.element(div)).get("color"),
            Some(&color_rgb(1, 2, 3))
        );
        assert_eq!(
            resolver.resolve(&tree.element(span)).get("color"),
            Some(&color_rgb(1, 2, 3))
        );
    }

    // P0-6b: `@scope (.card) to (:scope > .limit)`
    {
        let tree = Rc::new(TestTree::new());
        let card = tree.add("section", None);
        let lim = tree.add("div", Some(card));
        let p_in_lim = tree.add("p", Some(lim));
        let p_direct = tree.add("p", Some(card));
        tree.element(card).add_class("card");
        tree.element(lim).add_class("limit");
        let mut resolver = StyleResolver::new(
            &[Stylesheet::parse(
                "@scope (.card) to (:scope > .limit) { p { color: rgb(1, 2, 3); } }",
            )],
            media_env(),
        );
        assert_eq!(
            resolver.resolve(&tree.element(p_direct)).get("color"),
            Some(&color_rgb(1, 2, 3))
        );
        assert!(
            resolver
                .resolve(&tree.element(p_in_lim))
                .get("color")
                .is_none()
        );
    }

    // P0-6c: CSS Nesting `.card { :not(&) { ... } }`
    {
        let tree = Rc::new(TestTree::new());
        let card = tree.add("div", None);
        let child_not_card = tree.add("span", Some(card));
        let child_also_card = tree.add("div", Some(card));
        tree.element(card).add_class("card");
        tree.element(child_also_card).add_class("card");
        let mut resolver = StyleResolver::new(
            &[Stylesheet::parse(
                ".card { :not(&) { color: rgb(1, 2, 3); } }",
            )],
            media_env(),
        );
        assert_eq!(
            resolver.resolve(&tree.element(child_not_card)).get("color"),
            Some(&color_rgb(1, 2, 3))
        );
        assert!(
            resolver
                .resolve(&tree.element(child_also_card))
                .get("color")
                .is_none()
        );
    }
}

#[test]
fn all_var_substitution_stays_a_css_wide_keyword() {
    // Spec: CSS Cascade Level 5 §3.3 — `all: var(--x)` that substitutes to a non-keyword
    // is invalid at computed-value time for every longhand. It must not paint `color`
    // red just because `color` accepts that token.
    let style = resolve_single(
        "div { color: rgb(1, 2, 3); background-color: rgb(4, 5, 6); --x: red; all: var(--x); }",
    );
    assert_eq!(style.get("color"), Some(&color_rgb(0, 0, 0)));
    assert_eq!(
        style.get("background-color"),
        Some(&crate::computed::PropertyValue::Color(
            ae_css::color::Rgba::from_u8(0, 0, 0, 0)
        ))
    );

    // A keyword arriving through var() still applies to every longhand.
    let tree = Rc::new(TestTree::new());
    let main = tree.add("main", None);
    let div = tree.add("div", Some(main));
    let mut resolver = StyleResolver::new(
        &[Stylesheet::parse(
            "main { color: rgb(4, 5, 6); } div { --x: inherit; all: var(--x); }",
        )],
        media_env(),
    );
    assert_eq!(
        resolver.resolve(&tree.element(div)).get("color"),
        Some(&color_rgb(4, 5, 6))
    );
}

#[test]
fn property_syntax_multipliers_idents_and_unknown_types() {
    // `<color>+` checks every item. A non-color invalidates the value back to initial.
    let style = resolve_single(
        "@property --accent { syntax: \"<color>+\"; inherits: false; initial-value: rgb(1, 2, 3); }
             div { --accent: red not-a-color; }",
    );
    let accent = style
        .custom_properties
        .get("--accent")
        .cloned()
        .unwrap_or_default();
    assert!(
        ae_css::color::parse_color_from_values(&accent).is_ok(),
        "invalid <color>+ must fall back to the initial color"
    );

    // Keyword literals are case-sensitive (Properties and Values API §5.1).
    let style = resolve_single(
        "@property --k { syntax: \"Red\"; inherits: false; initial-value: Red; }
             div { --k: red; }",
    );
    assert_eq!(
        custom_ident(&style, "--k").as_deref(),
        Some("Red"),
        "red must not match the literal syntax Red"
    );
    let style = resolve_single(
        "@property --k { syntax: \"Red\"; inherits: false; initial-value: Red; }
             div { --k: Red; }",
    );
    assert_eq!(custom_ident(&style, "--k").as_deref(), Some("Red"));

    // `<integer>` rejects `1.5` and the non-integer token `1.0`.
    let style = resolve_single(
        "@property --i { syntax: \"<integer>\"; inherits: false; initial-value: 2; }
             div { --i: 1.5; }",
    );
    assert_eq!(custom_number(&style, "--i"), Some(2.0));

    // Unknown syntax and a multiplier separated by whitespace invalidate the registration.
    let style = resolve_single(
        "@property --img { syntax: \"<image>\"; inherits: false; initial-value: none; }
             div { color: var(--img, rgb(2, 2, 2)); }",
    );
    assert_eq!(style.get("color"), Some(&color_rgb(2, 2, 2)));
    let style = resolve_single(
        "@property --g { syntax: \"<length> +\"; inherits: false; initial-value: 1px; }
             div { color: var(--g, rgb(3, 3, 3)); }",
    );
    assert_eq!(style.get("color"), Some(&color_rgb(3, 3, 3)));

    // A real comma-separated length list is kept (whitespace tokens included).
    let style = resolve_single(
        "@property --g { syntax: \"<length>#\"; inherits: false; initial-value: 1px; }
             div { --g: 2px, 3px; }",
    );
    let dimensions = style.custom_properties.get("--g").map_or(0, |tokens| {
        tokens
            .iter()
            .filter(|token| {
                matches!(
                    token,
                    ComponentValue::PreservedToken(Token::Dimension { .. })
                )
            })
            .count()
    });
    assert_eq!(dimensions, 2);
}

#[test]
fn inline_comment_does_not_share_a_serialized_style() {
    let tree = Rc::new(TestTree::new());
    let parent = tree.add("div", None);
    let first_idx = tree.add("span", Some(parent));
    let second_idx = tree.add("span", Some(parent));
    tree.element(first_idx).set_attr("style", "color:red");
    tree.element(second_idx).set_attr("style", "color:re/**/d");
    let mut resolver = StyleResolver::new(
        &[Stylesheet::parse("span { color: rgb(0, 0, 255); }")],
        media_env(),
    );
    let first = resolver.resolve(&tree.element(first_idx));
    let second = resolver.resolve(&tree.element(second_idx));
    assert_eq!(first.get("color"), Some(&color_rgb(255, 0, 0)));
    assert_eq!(second.get("color"), Some(&color_rgb(0, 0, 255)));
    assert!(!Arc::ptr_eq(&first, &second));
}

#[test]
fn cyclic_custom_property_fallback_stays_invalid() {
    let style = resolve_single("div { --a: var(--a, red); color: var(--a, rgb(0, 0, 255)); }");
    assert_eq!(style.get("color"), Some(&color_rgb(0, 0, 255)));
    assert!(style.custom("--a").is_none());
}

#[test]
fn var_shorthand_expands_after_substitution() {
    let style = resolve_single("div { --gap: 10px 20px; gap: var(--gap); }");
    assert_eq!(style.get("row-gap"), Some(&px(10.0)));
    assert_eq!(style.get("column-gap"), Some(&px(20.0)));
    let style = resolve_single("div { --m: 1px 2px 3px 4px; margin: var(--m); }");
    assert_eq!(style.get("margin-top"), Some(&px(1.0)));
    assert_eq!(style.get("margin-right"), Some(&px(2.0)));
    assert_eq!(style.get("margin-bottom"), Some(&px(3.0)));
    assert_eq!(style.get("margin-left"), Some(&px(4.0)));
    let style = resolve_single("div { row-gap: 5px; --gap: bogus; gap: var(--gap); }");
    assert!(style.get("row-gap").is_none());
}

#[test]
fn important_revert_layer_skips_the_interval_to_the_earlier_layer() {
    let style = resolve_single(
        "@layer a { div { color: rgb(0, 128, 0); } }
             @layer b { div { color: revert-layer !important; } }
             div { color: rgb(255, 0, 0); }",
    );
    assert_eq!(style.get("color"), Some(&color_rgb(0, 128, 0)));
    let style = resolve_single(
        "@layer a { div { --x: rgb(0, 128, 0); } }
             @layer b { div { --x: revert-layer !important; } }
             div { --x: rgb(255, 0, 0); color: var(--x); }",
    );
    assert_eq!(style.get("color"), Some(&color_rgb(0, 128, 0)));
}

#[test]
fn container_layer_order_survives_and_media_rebuilds_the_cache() {
    let style = resolve_single(
        "@container (400px < width < 800px) { @layer a; }
             @layer b { div { color: rgb(1, 1, 1); } }
             @layer a { div { color: rgb(2, 2, 2); } }",
    );
    assert_eq!(style.get("color"), Some(&color_rgb(1, 1, 1)));

    let tree = Rc::new(TestTree::new());
    let idx = tree.add("div", None);
    let mut resolver = StyleResolver::new(
        &[Stylesheet::parse(
            "@media (min-width: 2000px) { @layer early {} }
                 @layer late { div { color: rgb(1, 1, 1); } }
                 @layer early { div { color: rgb(2, 2, 2); } }",
        )],
        media_env(),
    );
    assert_eq!(
        resolver.resolve(&tree.element(idx)).get("color"),
        Some(&color_rgb(2, 2, 2))
    );
    let mut wide = media_env();
    wide.width = 3000.0;
    resolver.set_media(wide);
    assert_eq!(
        resolver.resolve(&tree.element(idx)).get("color"),
        Some(&color_rgb(1, 1, 1))
    );

    let narrow = resolve_single(
        "@media (min-width: 2000px) {
                @property --accent { syntax: '<color>'; inherits: false; initial-value: rgb(9, 0, 0); }
             }
             div { color: var(--accent, rgb(0, 0, 255)); }",
    );
    assert_eq!(narrow.get("color"), Some(&color_rgb(0, 0, 255)));
    let mut resolver = StyleResolver::new(
        &[Stylesheet::parse(
            "@media (min-width: 2000px) {
                    @property --accent { syntax: '<color>'; inherits: false; initial-value: rgb(9, 0, 0); }
                 }
                 div { color: var(--accent, rgb(0, 0, 255)); }",
        )],
        media_env(),
    );
    let mut wide = media_env();
    wide.width = 3000.0;
    resolver.set_media(wide);
    assert_eq!(
        resolver.resolve(&tree.element(idx)).get("color"),
        Some(&color_rgb(9, 0, 0))
    );

    let hidden = resolve_single(
        "@container (400px < width < 800px) {
                @property --accent { syntax: '<color>'; inherits: false; initial-value: rgb(9, 0, 0); }
             }
             div { color: var(--accent, rgb(0, 0, 255)); }",
    );
    assert_eq!(hidden.get("color"), Some(&color_rgb(0, 0, 255)));
}

#[test]
fn scope_keeps_the_closest_root_that_matches() {
    let tree = Rc::new(TestTree::new());
    let outer = tree.add("section", None);
    let middle = tree.add("div", Some(outer));
    let inner = tree.add("section", Some(middle));
    let target = tree.add("p", Some(inner));
    tree.element(outer).add_class("root");
    tree.element(inner).add_class("root");
    let mut resolver = StyleResolver::new(
        &[Stylesheet::parse(
            "@scope (.root) { :scope > div p { color: rgb(255, 0, 0); } }",
        )],
        media_env(),
    );
    assert_eq!(
        resolver.resolve(&tree.element(target)).get("color"),
        Some(&color_rgb(255, 0, 0))
    );

    let tree = Rc::new(TestTree::new());
    let outer = tree.add("section", None);
    let inner_a = tree.add("div", Some(outer));
    let stop = tree.add("div", Some(inner_a));
    let blocked = tree.add("p", Some(stop));
    let inner_b = tree.add("div", Some(outer));
    let open = tree.add("p", Some(inner_b));
    tree.element(outer).add_class("outer");
    tree.element(inner_a).add_class("inner");
    tree.element(inner_b).add_class("inner");
    tree.element(stop).add_class("stop");
    let mut resolver = StyleResolver::new(
        &[Stylesheet::parse(
            "@scope (.outer) to (.stop) { @scope (:scope > .inner) { p { color: rgb(255, 0, 0); } } }",
        )],
        media_env(),
    );
    assert!(
        resolver
            .resolve(&tree.element(blocked))
            .get("color")
            .is_none()
    );
    assert_eq!(
        resolver.resolve(&tree.element(open)).get("color"),
        Some(&color_rgb(255, 0, 0))
    );

    let tree = Rc::new(TestTree::new());
    let outer = tree.add("section", None);
    let inner_el = tree.add("div", Some(outer));
    let closer = tree.add("section", Some(inner_el));
    let target = tree.add("p", Some(closer));
    tree.element(outer).add_class("outer");
    tree.element(closer).add_class("outer");
    tree.element(inner_el).add_class("inner");
    let mut resolver = StyleResolver::new(
        &[Stylesheet::parse(
            "@scope (.outer) { @scope (:scope > .inner) { p { color: rgb(4, 0, 0); } } }",
        )],
        media_env(),
    );
    assert_eq!(
        resolver.resolve(&tree.element(target)).get("color"),
        Some(&color_rgb(4, 0, 0))
    );
}

#[test]
fn empty_var_fallback_and_ill_formed_var_at_computed_value_time() {
    let style = resolve_single("div { color: var(--missing,) red; }");
    assert_eq!(style.get("color"), Some(&color_rgb(255, 0, 0)));
    let style = resolve_single("div { --x: red; color: rgb(0, 0, 255); color: var(--x junk); }");
    assert_eq!(style.get("color"), Some(&color_rgb(0, 0, 255)));
    let style =
        resolve_single("div { --x: red; --y: var(--x junk); color: var(--y, rgb(0, 0, 255)); }");
    assert_eq!(style.get("color"), Some(&color_rgb(0, 0, 255)));
}

#[test]
fn all_resets_transform_and_background_resets_omitted_longhands() {
    let style = resolve_single("div { transform: rotate(15deg); all: initial; }");
    assert_eq!(
        style.get("transform"),
        Some(&crate::computed::PropertyValue::Keyword("none".to_owned()))
    );
    let style = resolve_single("div { background-color: red; background: blue; }");
    assert_eq!(style.get("background-color"), Some(&color_rgb(0, 0, 255)));
    assert_eq!(
        style.get("background-image"),
        Some(&crate::computed::PropertyValue::Keyword("none".to_owned()))
    );
}

#[test]
fn env_safe_area_and_fallbacks_substitute_in_calc_and_shorthands() {
    // Spec: CSS Environment Variables 1 §2 — known safe-area insets resolve to 0px;
    // unknown env() variables use their fallback or invalidate the declaration.
    let style = resolve_single(
        "div { --frame: 12px; padding: calc(var(--frame) + 12px + env(safe-area-inset-top)) 14px 0; margin-top: env(unknown-inset, 18px); margin-bottom: 10px; margin-bottom: env(unknown-no-fallback); }",
    );
    let ctx = ae_css::values::ValueContext::default();
    let pad_top = match style.get("padding-top") {
        Some(crate::computed::PropertyValue::LengthPercentage(lp)) => lp.resolve(&ctx),
        _ => None,
    };
    assert_eq!(pad_top, Some(24.0));
    let margin_top = match style.get("margin-top") {
        Some(crate::computed::PropertyValue::LengthPercentage(lp)) => lp.resolve(&ctx),
        _ => None,
    };
    assert_eq!(margin_top, Some(18.0));
    // Unknown env() without fallback is invalid at computed-value time (resets to initial 0px).
    assert_ne!(
        style.get("margin-bottom"),
        Some(&crate::computed::PropertyValue::LengthPercentage(
            ae_css::values::LengthPercentage::Length(10.0, ae_css::values::LengthUnit::Px)
        ))
    );
}

#[test]
fn viewport_units_in_font_size_resolve_against_media_environment() {
    // Spec: CSS Values 4 §5.1.2 — vw/vh/svh in font-size and clamp() resolve
    // against the active MediaEnvironment viewport dimensions.
    let tree = Rc::new(TestTree::new());
    let root = tree.add("html", None);
    let h1 = tree.add("h1", Some(root));
    let h2 = tree.add("h2", Some(root));
    let sheet =
        Stylesheet::parse("h1 { font-size: clamp(44px, 5.4vw, 96px); } h2 { font-size: 8.9vw; }");
    let env = MediaEnvironment {
        width: 1280.0,
        height: 800.0,
        ..MediaEnvironment::default()
    };
    let mut resolver = StyleResolver::new(&[sheet], env);
    let h1_style = resolver.resolve(&tree.element(h1));
    let h2_style = resolver.resolve(&tree.element(h2));
    assert!((h1_style.font_size_px().unwrap_or(0.0) - 69.12).abs() < 0.01);
    assert!((h2_style.font_size_px().unwrap_or(0.0) - 113.92).abs() < 0.01);
    assert_eq!(h1_style.viewport_width, Some(1280.0));
    assert_eq!(h1_style.viewport_height, Some(800.0));
}

#[test]
fn content_attr_resolves_per_element_without_poisoning_style_sharing() {
    // Spec: CSS Values 4 §4.3 & CSS Generated Content 3 §2.1 — `content: attr(...)`
    // resolves against each originating element's attribute (defaulting to "" or
    // explicit fallback when absent) without breaking shared pseudo styles.
    let tree = Rc::new(TestTree::new());
    let root = tree.add("div", None);
    let btn_a = tree.add("button", Some(root));
    tree.element(btn_a).set_attr("text", "Get Started");
    let btn_b = tree.add("button", Some(root));
    tree.element(btn_b).set_attr("text", "Learn More");
    let btn_c = tree.add("button", Some(root));

    let sheet = Stylesheet::parse(
        "button::before { content: attr(text); } \
             button::after { content: \"[\" attr(text, \"default\") \"]\"; }",
    );
    let mut resolver = StyleResolver::new(&[sheet], MediaEnvironment::default());

    let a_el = tree.element(btn_a);
    let b_el = tree.element(btn_b);
    let c_el = tree.element(btn_c);
    let a_style = resolver.resolve(&a_el);
    let b_style = resolver.resolve(&b_el);
    let c_style = resolver.resolve(&c_el);

    let a_before = resolver.resolve_before(&a_el, &a_style);
    let b_before = resolver.resolve_before(&b_el, &b_style);
    let c_before = resolver.resolve_before(&c_el, &c_style);
    assert_eq!(
        a_before
            .as_deref()
            .and_then(crate::computed::generated_string_content)
            .as_deref(),
        Some("Get Started")
    );
    assert_eq!(
        b_before
            .as_deref()
            .and_then(crate::computed::generated_string_content)
            .as_deref(),
        Some("Learn More")
    );
    assert_eq!(
        c_before
            .as_deref()
            .and_then(crate::computed::generated_string_content)
            .as_deref(),
        Some("")
    );

    let a_after = resolver.resolve_after(&a_el, &a_style);
    let c_after = resolver.resolve_after(&c_el, &c_style);
    assert_eq!(
        a_after
            .as_deref()
            .and_then(crate::computed::generated_string_content)
            .as_deref(),
        Some("[Get Started]")
    );
    assert_eq!(
        c_after
            .as_deref()
            .and_then(crate::computed::generated_string_content)
            .as_deref(),
        Some("[default]")
    );
}

#[test]
fn cached_scope_matching_preserves_proximity_limits_and_scope_pseudo() {
    // Spec: CSS Cascade Level 6 §3.5 — verifies per-element scope caching,
    // selector-first short-circuiting, Bloom pruning, `:scope` roots, and
    // `to (...)` limits across mixed scoped rules sharing one scope group.
    let css = r"
            @scope (.outer) {
                .leaf { --a: outer; color: rgb(255, 0, 0); }
                :scope > .leaf { --direct: outer; }
            }
            @scope (.inner) to (.hole) {
                .leaf { --a: inner; color: rgb(0, 128, 0); }
                :scope > .leaf { --direct: inner; }
                .unmatched { --never: 1; }
            }
            @scope (.absent-ancestor) {
                .leaf { --absent: bad; }
                :scope .leaf { --absent-scoped: bad; }
            }
        ";
    let tree = Rc::new(TestTree::new());
    let root = tree.add("div", None);
    tree.element(root).add_class("outer");
    let inner = tree.add("div", Some(root));
    tree.element(inner).add_class("inner");
    let leaf_in_inner = tree.add("span", Some(inner));
    tree.element(leaf_in_inner).add_class("leaf");
    let hole = tree.add("div", Some(inner));
    tree.element(hole).add_class("hole");
    let leaf_in_hole = tree.add("span", Some(hole));
    tree.element(leaf_in_hole).add_class("leaf");

    let sheet = Stylesheet::parse(css);
    let mut resolver = StyleResolver::new(&[sheet], MediaEnvironment::default());

    let s_inner = resolver.resolve(&tree.element(leaf_in_inner));
    assert_eq!(custom_ident(&s_inner, "--a").as_deref(), Some("inner"));
    assert_eq!(custom_ident(&s_inner, "--direct").as_deref(), Some("inner"));
    assert_eq!(custom_ident(&s_inner, "--absent"), None);
    assert_eq!(custom_ident(&s_inner, "--absent-scoped"), None);

    // Inside `.hole`, `.inner`'s scope limit blocks `.inner` so `.outer` wins.
    let s_hole = resolver.resolve(&tree.element(leaf_in_hole));
    assert_eq!(custom_ident(&s_hole, "--a").as_deref(), Some("outer"));
    assert_eq!(custom_ident(&s_hole, "--direct"), None);
    assert_eq!(custom_ident(&s_hole, "--absent"), None);
}

fn custom_ident(style: &ComputedStyle, name: &str) -> Option<String> {
    match style.custom_properties.get(name).map(Vec::as_slice) {
        Some([ComponentValue::PreservedToken(Token::Ident(ident))]) => Some(ident.clone()),
        _ => None,
    }
}

fn custom_number(style: &ComputedStyle, name: &str) -> Option<f64> {
    match style.custom_properties.get(name).map(Vec::as_slice) {
        Some([ComponentValue::PreservedToken(Token::Number { value, .. })]) => Some(*value),
        _ => None,
    }
}

#[test]
fn math_depth_and_font_size_math_scale_by_the_script_level() {
    let tree = Rc::new(TestTree::new());
    let html = tree.add("html", None);
    let compact = tree.add("div", Some(html));
    let inline = tree.add("span", Some(compact));
    let outer = tree.add("div", Some(html));
    let normal = tree.add("div", Some(outer));
    let display = tree.add("span", Some(normal));
    let sheet = Stylesheet::parse(
        "html { font-size: 500px } \
         div { math-style: compact } \
         div > div { math-style: normal } \
         span { font-size: math; math-depth: auto-add; math-depth: add(1) }",
    );
    // `math-depth: add(1)` comes later, so the computed depth is still 1 on
    // both spans; only `math-style: compact` changes whether auto-add applies.
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    let html_style = resolver.resolve(&tree.element(html));
    assert_eq!(html_style.font_size_px(), Some(500.0));
    assert_eq!(
        html_style
            .get("math-depth")
            .map(crate::PropertyValue::serialize)
            .as_deref(),
        Some("0")
    );
    let compact_style = resolver.resolve(&tree.element(compact));
    assert_eq!(
        compact_style
            .get("math-style")
            .map(crate::PropertyValue::serialize)
            .as_deref(),
        Some("compact")
    );
    let inline_style = resolver.resolve(&tree.element(inline));
    assert_eq!(
        inline_style
            .get("math-depth")
            .map(crate::PropertyValue::serialize)
            .as_deref(),
        Some("1")
    );
    assert!((inline_style.font_size_px().unwrap_or(0.0) - 355.0).abs() < 0.01);

    // Without the explicit add, auto-add depends on compact math-style.
    let tree = Rc::new(TestTree::new());
    let html = tree.add("html", None);
    let compact = tree.add("div", Some(html));
    let inline = tree.add("span", Some(compact));
    let outer = tree.add("div", Some(html));
    let normal = tree.add("div", Some(outer));
    let display = tree.add("span", Some(normal));
    let sheet = Stylesheet::parse(
        "html { font-size: 500px } \
         div { math-style: compact } \
         div > div { math-style: normal } \
         span { font-size: math; math-depth: auto-add }",
    );
    let mut resolver = StyleResolver::new(&[sheet], media_env());
    let inline_style = resolver.resolve(&tree.element(inline));
    let display_style = resolver.resolve(&tree.element(display));
    assert_eq!(
        display_style
            .get("math-style")
            .map(crate::PropertyValue::serialize)
            .as_deref(),
        Some("normal")
    );
    assert_eq!(
        display_style
            .get("math-depth")
            .map(crate::PropertyValue::serialize)
            .as_deref(),
        Some("0")
    );
    assert_eq!(display_style.font_size_px(), Some(500.0));
    assert!((inline_style.font_size_px().unwrap_or(0.0) - 355.0).abs() < 0.01);
}
