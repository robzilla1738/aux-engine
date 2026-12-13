//! Render-tree behavior over documents built through `ae_dom`.
//!
//! Every document here is a real [`ae_dom::Document`]: elements are created with
//! `create_element`, attached with `append_child`, and styled with `set_attribute`. No
//! synthetic node structs are involved, so the tests exercise the same projection the
//! renderer will use.

use std::error::Error;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::media::MediaEnvironment;
use ae_css::stylesheet::Stylesheet;
use ae_css::values::{LengthPercentage, LengthUnit};
use ae_dom::{Document, DomError, ShadowOptions, ShadowRootMode, SlotAssignmentMode};
use ae_render_tree::{RenderTree, StyleMap};
use ae_style::ComputedStyle;
use ae_style::computed::PropertyValue;

type TestResult = Result<(), Box<dyn Error>>;

/// `html` + `body` scaffold inside a fresh document.
fn page() -> Result<(Document, NodeSlot, NodeSlot), DomError> {
    let mut document = Document::new()?;
    let root = document.root();
    let html = append(&mut document, root, "html")?;
    let body = append(&mut document, html, "body")?;
    Ok((document, html, body))
}

fn append(document: &mut Document, parent: NodeSlot, tag: &str) -> Result<NodeSlot, DomError> {
    let node = document.create_element(tag)?;
    document.append_child(parent, node)
}

fn append_text(
    document: &mut Document,
    parent: NodeSlot,
    data: &str,
) -> Result<NodeSlot, DomError> {
    let node = document.create_text(data)?;
    document.append_child(parent, node)
}

fn set(
    document: &mut Document,
    element: NodeSlot,
    name: &str,
    value: &str,
) -> Result<(), DomError> {
    document.set_attribute(element, name, value)
}

fn sheet(css: &str) -> Arc<Stylesheet> {
    Stylesheet::parse(css)
}

fn style(map: &StyleMap, node: NodeSlot) -> Result<&ComputedStyle, String> {
    map.style(node)
        .map(Arc::as_ref)
        .ok_or_else(|| format!("no computed style for {node:?}"))
}

fn color(style: &ComputedStyle, property: &str) -> Option<[u8; 4]> {
    match style.get(property) {
        Some(PropertyValue::Color(value)) => Some(value.to_u8_rgba()),
        _ => None,
    }
}

fn keyword<'a>(style: &'a ComputedStyle, property: &str) -> Option<&'a str> {
    match style.get(property) {
        Some(PropertyValue::Keyword(value)) => Some(value.as_str()),
        _ => None,
    }
}

fn px(style: &ComputedStyle, property: &str) -> Option<f64> {
    match style.get(property) {
        Some(PropertyValue::LengthPercentage(LengthPercentage::Length(value, LengthUnit::Px))) => {
            Some(*value)
        }
        _ => None,
    }
}

#[test]
fn empty_document_produces_empty_map() -> TestResult {
    let document = Document::new()?;
    let map = RenderTree::build(&document);
    assert!(map.is_empty());
    assert_eq!(map.len(), 0);
    assert!(map.map().is_empty());
    assert_eq!(map.traversal_errors(), 0);
    assert_eq!(map.shadow_roots_skipped(), 0);
    Ok(())
}

#[test]
fn map_has_one_entry_per_element_and_none_for_text() -> TestResult {
    let (mut document, html, body) = page()?;
    let div = append(&mut document, body, "div")?;
    let text = append_text(&mut document, div, "hello")?;

    let map = RenderTree::build(&document);
    assert_eq!(map.len(), 3);
    assert_eq!(map.map().len(), 3);
    assert!(map.style(html).is_some());
    assert!(map.style(body).is_some());
    assert!(map.style(div).is_some());
    // A text node is not an element: the cascade never produces a style for it.
    assert!(map.style(text).is_none());
    assert!(!map.map().contains_key(&text));
    Ok(())
}

#[test]
fn ua_sheet_supplies_display_defaults() -> TestResult {
    let (mut document, html, body) = page()?;
    let div = append(&mut document, body, "div")?;
    let span = append(&mut document, body, "span")?;
    let script = append(&mut document, body, "script")?;
    let hidden = append(&mut document, body, "div")?;
    set(&mut document, hidden, "hidden", "")?;

    let map = RenderTree::build(&document);
    assert_eq!(keyword(style(&map, html)?, "display"), Some("block"));
    assert_eq!(keyword(style(&map, body)?, "display"), Some("block"));
    assert_eq!(keyword(style(&map, div)?, "display"), Some("block"));
    assert_eq!(keyword(style(&map, script)?, "display"), Some("none"));
    // The UA sheet's `[hidden]` rule goes through the attribute projection, not a special
    // case in the traversal.
    assert_eq!(keyword(style(&map, hidden)?, "display"), Some("none"));
    // `span` has no UA rule. The computed style stays sparse and `display` keeps its CSS
    // initial value (`inline`), which is exactly the browser default for phrasing content.
    assert_eq!(style(&map, span)?.get("display"), None);
    Ok(())
}

#[test]
fn ua_sheet_expands_body_margin_shorthand() -> TestResult {
    let (document, _, body) = page()?;
    let map = RenderTree::build(&document);
    let body_style = style(&map, body)?;
    // Spec: WHATWG HTML §15.3.2 `body { margin: 8px }`, expanded through the cascade's
    // shorthand machinery rather than special-cased by this crate.
    assert_eq!(px(body_style, "margin-top"), Some(8.0));
    assert_eq!(px(body_style, "margin-right"), Some(8.0));
    assert_eq!(px(body_style, "margin-bottom"), Some(8.0));
    assert_eq!(px(body_style, "margin-left"), Some(8.0));
    Ok(())
}

#[test]
fn inline_style_outranks_author_specificity() -> TestResult {
    let (mut document, _, body) = page()?;
    let div = append(&mut document, body, "div")?;
    set(&mut document, div, "id", "target")?;
    set(&mut document, div, "style", "color: rgb(0, 1, 2)")?;

    let author = sheet("#target { color: rgb(0, 0, 255); }");
    let map = RenderTree::build_with_sheets(&document, &[author]);

    // CSS Cascade 5 §6.1: element-attached declarations outrank every selector, so the
    // inline color wins even against an `#id` rule.
    assert_eq!(color(style(&map, div)?, "color"), Some([0, 1, 2, 255]));
    Ok(())
}

#[test]
fn author_specificity_selects_the_winner() -> TestResult {
    let (mut document, _, body) = page()?;
    let plain = append(&mut document, body, "div")?;
    let classed = append(&mut document, body, "div")?;
    set(&mut document, classed, "class", "box")?;
    let identified = append(&mut document, body, "div")?;
    set(&mut document, identified, "class", "box")?;
    set(&mut document, identified, "id", "hit")?;

    let author = sheet(
        "div { color: rgb(0, 0, 255); }
         .box { color: rgb(0, 128, 0); }
         div.box { color: rgb(1, 2, 3); }
         #hit { color: rgb(9, 9, 9); }",
    );
    let map = RenderTree::build_with_sheets(&document, &[author]);

    assert_eq!(color(style(&map, plain)?, "color"), Some([0, 0, 255, 255]));
    // `div.box` (0,1,1) beats `.box` (0,1,0) even though `.box` comes later.
    assert_eq!(color(style(&map, classed)?, "color"), Some([1, 2, 3, 255]));
    assert_eq!(
        color(style(&map, identified)?, "color"),
        Some([9, 9, 9, 255])
    );
    Ok(())
}

#[test]
fn equal_specificity_later_sheet_wins() -> TestResult {
    let (mut document, _, body) = page()?;
    let div = append(&mut document, body, "div")?;
    set(&mut document, div, "class", "x")?;

    let first = sheet(".x { color: rgb(255, 0, 0); }");
    let second = sheet(".x { color: rgb(0, 255, 0); }");
    let map = RenderTree::build_with_sheets(&document, &[first, second]);

    // CSS Cascade 5 §6.4.4: author sheets cascade in document order, so the second sheet
    // wins at equal specificity and importance.
    assert_eq!(color(style(&map, div)?, "color"), Some([0, 255, 0, 255]));
    Ok(())
}

#[test]
fn color_inherits_to_descendants() -> TestResult {
    let (mut document, html, body) = page()?;
    let div = append(&mut document, body, "div")?;
    let span = append(&mut document, div, "span")?;

    let author = sheet("html { color: rgb(10, 20, 30); }");
    let map = RenderTree::build_with_sheets(&document, &[author]);

    assert_eq!(color(style(&map, html)?, "color"), Some([10, 20, 30, 255]));
    assert_eq!(color(style(&map, body)?, "color"), Some([10, 20, 30, 255]));
    assert_eq!(color(style(&map, div)?, "color"), Some([10, 20, 30, 255]));
    assert_eq!(color(style(&map, span)?, "color"), Some([10, 20, 30, 255]));
    Ok(())
}

#[test]
fn font_size_inherits_to_descendants() -> TestResult {
    let (mut document, _, body) = page()?;
    let div = append(&mut document, body, "div")?;
    let span = append(&mut document, div, "span")?;

    let author = sheet("html { font-size: 20px; }");
    let map = RenderTree::build_with_sheets(&document, &[author]);

    // `font-size` is inherited (CSS Fonts 4 §2.4); the UA `h2` rule is not involved here.
    assert_eq!(px(style(&map, body)?, "font-size"), Some(20.0));
    assert_eq!(px(style(&map, div)?, "font-size"), Some(20.0));
    assert_eq!(px(style(&map, span)?, "font-size"), Some(20.0));
    Ok(())
}

#[test]
fn unknown_properties_are_ignored() -> TestResult {
    let (mut document, _, body) = page()?;
    let div = append(&mut document, body, "div")?;
    set(
        &mut document,
        div,
        "style",
        "not-a-real-property: 3; color: rgb(0, 100, 0)",
    )?;

    let author = sheet("div { made-up-property: 12px; background-color: rgb(0, 0, 7); }");
    let map = RenderTree::build_with_sheets(&document, &[author]);
    let div_style = style(&map, div)?;

    // Unknown declarations are dropped at the cascade boundary; they never materialize as
    // computed keys and never disturb the declarations around them.
    assert!(div_style.get("made-up-property").is_none());
    assert!(div_style.get("not-a-real-property").is_none());
    assert_eq!(color(div_style, "color"), Some([0, 100, 0, 255]));
    assert_eq!(color(div_style, "background-color"), Some([0, 0, 7, 255]));
    Ok(())
}

#[test]
fn nested_tree_resolves_every_element() -> TestResult {
    let (mut document, html, body) = page()?;
    let main = append(&mut document, body, "main")?;
    let section = append(&mut document, main, "section")?;
    let div = append(&mut document, section, "div")?;
    set(&mut document, div, "class", "card")?;
    set(&mut document, div, "style", "color: rgb(200, 0, 0)")?;
    let text = append_text(&mut document, div, "content")?;

    let author = sheet(
        "main div { background-color: rgb(1, 2, 3); }
         section > div { padding-top: 5px; }
         .card { color: rgb(0, 0, 200); }",
    );
    let map = RenderTree::build_with_sheets(&document, &[author]);

    for node in [html, body, main, section, div] {
        assert!(map.style(node).is_some(), "missing style for {node:?}");
    }
    assert!(map.style(text).is_none());

    let div_style = style(&map, div)?;
    // Descendant combinator, child combinator, and the inline element-attached winner all
    // resolve in one pass over the same real tree.
    assert_eq!(color(div_style, "background-color"), Some([1, 2, 3, 255]));
    assert_eq!(px(div_style, "padding-top"), Some(5.0));
    assert_eq!(color(div_style, "color"), Some([200, 0, 0, 255]));
    Ok(())
}

#[test]
fn ancestor_inline_custom_property_feeds_descendant_rule() -> TestResult {
    let (mut document, _, body) = page()?;
    let outer = append(&mut document, body, "div")?;
    set(&mut document, outer, "style", "--brand: rgb(255, 0, 0)")?;
    let inner = append(&mut document, outer, "span")?;

    let author = sheet("span { color: var(--brand); }");
    let map = RenderTree::build_with_sheets(&document, &[author]);

    // CSS Cascade 5 §6.1 criterion 3 and CSS Custom Properties 1 §2.3: ancestor inline
    // declarations are cascade participants whose custom properties inherit.
    assert_eq!(color(style(&map, inner)?, "color"), Some([255, 0, 0, 255]));
    Ok(())
}

#[test]
fn root_selector_matches_only_the_document_element() -> TestResult {
    let (mut document, html, body) = page()?;
    let div = append(&mut document, body, "div")?;

    let author = sheet(":root { color: rgb(11, 22, 33); }");
    let map = RenderTree::build_with_sheets(&document, &[author]);

    // `:root` selects the document element; descendants receive the color by inheritance,
    // not by matching the pseudo-class.
    assert_eq!(color(style(&map, html)?, "color"), Some([11, 22, 33, 255]));
    assert_eq!(color(style(&map, div)?, "color"), Some([11, 22, 33, 255]));
    Ok(())
}

#[test]
fn attribute_and_class_selectors_use_dom_projection() -> TestResult {
    let (mut document, _, body) = page()?;
    let attr = append(&mut document, body, "div")?;
    set(&mut document, attr, "data-kind", "box")?;
    let classes = append(&mut document, body, "div")?;
    set(&mut document, classes, "class", "alpha   beta")?;
    let identified = append(&mut document, body, "div")?;
    set(&mut document, identified, "id", "target")?;

    let author = sheet(
        "[data-kind=\"box\"] { color: rgb(4, 5, 6); }
         .alpha.beta { background-color: rgb(7, 8, 9); }
         #target { color: rgb(10, 11, 12); }",
    );
    let map = RenderTree::build_with_sheets(&document, &[author]);

    assert_eq!(color(style(&map, attr)?, "color"), Some([4, 5, 6, 255]));
    assert_eq!(
        color(style(&map, classes)?, "background-color"),
        Some([7, 8, 9, 255])
    );
    assert_eq!(
        color(style(&map, identified)?, "color"),
        Some([10, 11, 12, 255])
    );
    Ok(())
}

#[test]
fn media_environment_selects_matching_rules() -> TestResult {
    let (mut document, _, body) = page()?;
    let div = append(&mut document, body, "div")?;
    let author = sheet(
        "@media (min-width: 1000px) { div { color: rgb(1, 1, 1); } }
         @media (max-width: 500px) { div { color: rgb(2, 2, 2); } }",
    );

    let wide = RenderTree::build_with_sheets(&document, std::slice::from_ref(&author));
    assert_eq!(color(style(&wide, div)?, "color"), Some([1, 1, 1, 255]));

    let narrow_media = MediaEnvironment {
        width: 320.0,
        height: 600.0,
        ..MediaEnvironment::default()
    };
    let narrow = RenderTree::build_with_sheets_and_media(&document, &[author], narrow_media);
    assert_eq!(color(style(&narrow, div)?, "color"), Some([2, 2, 2, 255]));
    Ok(())
}

#[test]
fn link_state_comes_from_href() -> TestResult {
    let (mut document, _, body) = page()?;
    let linked = append(&mut document, body, "a")?;
    set(&mut document, linked, "href", "/docs")?;
    let plain = append(&mut document, body, "a")?;

    let map = RenderTree::build(&document);

    // WHATWG HTML §15.3.2–15.3.4 styles `:root` with `CanvasText` (black in light mode)
    // and `a:any-link` blue; an anchor without `href` matches neither `:link` nor
    // `:any-link` and inherits `CanvasText`.
    assert_eq!(color(style(&map, linked)?, "color"), Some([0, 0, 238, 255]));
    assert_eq!(color(style(&map, plain)?, "color"), Some([0, 0, 0, 255]));
    Ok(())
}

#[test]
fn non_element_document_children_are_walked_but_not_styled() -> TestResult {
    let mut document = Document::new()?;
    let root = document.root();
    let doctype = document.create_document_type("html", "", "")?;
    document.append_child(root, doctype)?;
    let comment = document.create_comment("between doctype and root")?;
    document.append_child(root, comment)?;
    let html = append(&mut document, root, "html")?;
    let body = append(&mut document, html, "body")?;

    let map = RenderTree::build(&document);
    assert_eq!(map.len(), 2);
    assert!(map.style(html).is_some());
    assert!(map.style(body).is_some());
    assert!(map.style(doctype).is_none());
    assert!(map.style(comment).is_none());
    assert_eq!(map.traversal_errors(), 0);
    Ok(())
}

#[test]
fn open_shadow_roots_are_counted_not_resolved() -> TestResult {
    let (mut document, _, body) = page()?;
    let host = append(&mut document, body, "div")?;
    let shadow = document.attach_shadow(
        host,
        ShadowOptions {
            mode: ShadowRootMode::Open,
            delegates_focus: false,
            slot_assignment: SlotAssignmentMode::Named,
            clonable: false,
            serializable: false,
        },
    )?;
    let inner = document.create_element("span")?;
    document.append_child(shadow, inner)?;

    let map = RenderTree::build(&document);
    assert!(map.style(host).is_some());
    // A shadow root is not a light-tree child and the resolver has no host-context hook, so
    // its subtree is left unresolved and counted instead of silently styled as light DOM.
    assert!(map.style(inner).is_none());
    assert_eq!(map.shadow_roots_skipped(), 1);
    Ok(())
}

#[test]
fn map_accessor_and_style_lookup_agree() -> TestResult {
    let (mut document, html, body) = page()?;
    let div = append(&mut document, body, "div")?;

    let map = RenderTree::build(&document);
    assert_eq!(map.map().len(), map.len());
    for (node, stored) in map.map() {
        let lookup = map
            .style(*node)
            .ok_or_else(|| format!("map key {node:?} has no lookup"))?;
        assert!(Arc::ptr_eq(stored, lookup));
    }
    assert!(map.map().contains_key(&html));
    assert!(map.map().contains_key(&div));
    Ok(())
}

#[test]
fn document_controls_resolve_only_their_own_content_pseudo() -> TestResult {
    use ae_style::computed::BoxPseudo::{FileSelectorButton, Placeholder};

    let (mut document, _, body) = page()?;
    let input = append(&mut document, body, "input")?;
    set(&mut document, input, "placeholder", "Name")?;
    let textarea = append(&mut document, body, "textarea")?;
    set(&mut document, textarea, "placeholder", "Message")?;
    let file = append(&mut document, body, "input")?;
    set(&mut document, file, "type", "FiLe")?;
    let plain = append(&mut document, body, "input")?;
    let css = sheet(
        "input::placeholder { color:green }
         textarea { color:red }
         textarea::placeholder { color:inherit }
         ::file-selector-button { color:blue }",
    );
    let map = RenderTree::build_with_sheets(&document, &[css]);
    let ink = |node, pseudo| {
        map.pseudo_style(node, pseudo)
            .and_then(|style| color(style, "color"))
    };
    assert_eq!(ink(input, Placeholder), Some([0, 128, 0, 255]));
    assert_eq!(ink(textarea, Placeholder), Some([255, 0, 0, 255]));
    assert_eq!(ink(file, FileSelectorButton), Some([0, 0, 255, 255]));
    assert!(map.pseudo_style(file, Placeholder).is_none());
    assert!(map.pseudo_style(input, FileSelectorButton).is_none());
    assert!(map.pseudo_style(plain, Placeholder).is_none());
    Ok(())
}

#[test]
fn document_details_content_wraps_all_but_first_summary() -> TestResult {
    let (mut document, _, body) = page()?;
    let details = append(&mut document, body, "details")?;
    let content = append(&mut document, details, "div")?;
    let summary = append(&mut document, details, "summary")?;
    let second = append(&mut document, details, "summary")?;
    let css = sheet("details { color:red } details::details-content { color:green }");
    let map = RenderTree::build_with_sheets(&document, &[css]);
    assert_eq!(
        color(style(&map, summary)?, "color"),
        Some([255, 0, 0, 255])
    );
    for node in [content, second] {
        assert_eq!(color(style(&map, node)?, "color"), Some([0, 128, 0, 255]));
    }
    Ok(())
}
