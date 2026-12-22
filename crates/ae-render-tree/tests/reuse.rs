//! A cascade that reuses the page's last one computes what a fresh one computes.
//!
//! Every step of a small page's life is cascaded twice: once with the
//! [`CascadeCache`] the whole page shares, once from nothing. Reuse is a matter of
//! cost, so the two have to agree on every style of every element.

use std::collections::HashMap;
use std::error::Error;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::media::MediaEnvironment;
use ae_css::stylesheet::Stylesheet;
use ae_dom::{Document, DomError, ShadowOptions, ShadowRootMode, SlotAssignmentMode};
use ae_render_tree::{CascadeCache, RenderTree, ScopedBuildOptions, StyleMap};
use ae_style::ContainerBox;

type TestResult = Result<(), Box<dyn Error>>;

/// One page: its document, its sheets and what its cascades hand on.
struct Page {
    document: Document,
    sheets: Vec<Arc<Stylesheet>>,
    shadow_sheets: HashMap<NodeSlot, Vec<Arc<Stylesheet>>>,
    media: MediaEnvironment,
    cache: CascadeCache,
}

impl Page {
    fn new(css: &[&str]) -> Result<(Self, NodeSlot), DomError> {
        let mut document = Document::new()?;
        let html = append(&mut document, None, "html", "")?;
        let body = append(&mut document, Some(html), "body", "")?;
        let page = Self {
            document,
            sheets: css.iter().map(|css| Stylesheet::parse(css)).collect(),
            shadow_sheets: HashMap::new(),
            media: MediaEnvironment::default(),
            cache: CascadeCache::default(),
        };
        Ok((page, body))
    }

    fn append(&mut self, parent: NodeSlot, tag: &str, class: &str) -> Result<NodeSlot, DomError> {
        append(&mut self.document, Some(parent), tag, class)
    }

    /// Cascades with the page's cache and from nothing, and compares the two.
    fn cascade(&mut self, step: &str, options: &ScopedBuildOptions) -> Result<StyleMap, String> {
        let reused = RenderTree::build_scoped_reusing(
            &self.document,
            &self.sheets,
            &self.shadow_sheets,
            &self.media,
            options.clone(),
            &mut self.cache,
        )
        .map_err(|error| format!("{step}: {error}"))?;
        let fresh = RenderTree::build_scoped_with_options(
            &self.document,
            &self.sheets,
            &self.shadow_sheets,
            &self.media,
            options.clone(),
        )
        .map_err(|error| format!("{step}: {error}"))?;
        assert_same_styles(step, &reused, &fresh)?;
        Ok(reused)
    }

    fn step(&mut self, step: &str) -> Result<StyleMap, String> {
        self.cascade(step, &ScopedBuildOptions::default())
    }
}

fn append(
    document: &mut Document,
    parent: Option<NodeSlot>,
    tag: &str,
    class: &str,
) -> Result<NodeSlot, DomError> {
    let node = document.create_element(tag)?;
    if !class.is_empty() {
        document.set_attribute(node, "class", class)?;
    }
    let parent = parent.unwrap_or_else(|| document.root());
    document.append_child(parent, node)
}

fn container_box(inline_size: f64) -> ContainerBox {
    ContainerBox {
        names: Vec::new(),
        inline_size,
        block_size: None,
    }
}

fn assert_same_styles(step: &str, reused: &StyleMap, fresh: &StyleMap) -> Result<(), String> {
    if reused.len() != fresh.len() {
        return Err(format!("{step}: {} != {}", reused.len(), fresh.len()));
    }
    for node in fresh.style_nodes() {
        let styles = |map: &StyleMap| {
            [
                map.style(node).cloned(),
                map.first_line(node).cloned(),
                map.first_letter(node).cloned(),
                map.before(node).cloned(),
                map.after(node).cloned(),
                map.other_pseudo(node, "::marker").cloned(),
                map.cssom_style(node, Some("::before")),
                map.cssom_style(node, Some("::after")),
            ]
        };
        if styles(reused) != styles(fresh) {
            return Err(format!("{step}: styles of {node:?} differ"));
        }
        if reused.assigned_nodes(node) != fresh.assigned_nodes(node) {
            return Err(format!("{step}: slots of {node:?} differ"));
        }
    }
    Ok(())
}

const PAGE: &str = "
    html { font-size: 10px; --gap: 4px }
    .card { display: flex; color: rgb(1, 2, 3); padding: var(--gap) }
    .card > .title { font-size: 2em }
    .card.on .title { color: red }
    .row ~ .row .title { font-weight: 700 }
    .outer .row + .row > span { letter-spacing: 1px }
    .title::before { content: 'x'; color: green }
    .title::first-line { color: blue }
    li::marker { color: purple }
    a:visited { color: orange }
    a:link { color: teal }
    @media (min-width: 600px) { .title { line-height: 2 } }
";

#[test]
fn a_changing_page_gets_the_styles_of_a_fresh_cascade() -> TestResult {
    let (mut page, body) = Page::new(&[PAGE])?;
    let outer = page.append(body, "div", "outer")?;
    let mut rows = Vec::new();
    for index in 0..12 {
        let row = page.append(
            outer,
            "div",
            if index % 3 == 0 { "card row" } else { "row" },
        )?;
        page.append(row, "span", "title")?;
        let list = page.append(row, "ul", "")?;
        page.append(list, "li", "")?;
        let link = page.append(row, "a", "")?;
        page.document
            .set_attribute(link, "href", "https://x.test/")?;
        rows.push(row);
    }
    page.step("first")?;
    page.step("unchanged")?;

    page.document
        .set_attribute(rows[3], "class", "card on row")?;
    page.step("class added")?;
    page.document.set_attribute(rows[3], "class", "card row")?;
    page.step("class removed")?;
    page.document
        .set_attribute(rows[6], "style", "--gap: 9px; font-size: 3em")?;
    page.step("inline style")?;
    page.document.remove_child(outer, rows[0])?;
    page.step("sibling removed")?;
    let late = page.append(outer, "div", "card row")?;
    page.append(late, "span", "title")?;
    page.step("row added")?;

    page.sheets.push(Stylesheet::parse(
        ".row .title { color: navy } .outer { --gap: 1px }",
    ));
    page.step("sheet added")?;
    page.sheets
        .insert(0, Stylesheet::parse("span { color: olive !important }"));
    page.step("sheet inserted before the others")?;
    page.sheets.remove(1);
    page.step("sheet removed")?;

    for width in [1600.0, 320.0] {
        page.media.width = width;
        page.step("viewport resized")?;
    }
    Ok(())
}

#[test]
fn a_selector_reaches_ancestors_only_through_its_ancestor_combinators() -> TestResult {
    // `.lead` is a sibling here, never an ancestor, and `.wrap` is an ancestor of
    // both siblings: skipping rules by ancestor must keep every one of these.
    let (mut page, body) = Page::new(&["
        .lead + .item { color: rgb(1, 1, 1) }
        .wrap .lead ~ .item b { color: rgb(2, 2, 2) }
        .wrap > .lead + .item > i { color: rgb(3, 3, 3) }
        .missing .item u { color: rgb(4, 4, 4) }
        :is(.missing, .wrap) .item s { color: rgb(5, 5, 5) }
    "])?;
    let wrap = page.append(body, "div", "wrap")?;
    page.append(wrap, "p", "lead")?;
    let item = page.append(wrap, "p", "item")?;
    let children: Vec<NodeSlot> = ["b", "i", "u", "s"]
        .iter()
        .map(|tag| page.append(item, tag, ""))
        .collect::<Result<_, _>>()?;
    let map = page.step("siblings")?;
    let color = |node| {
        map.style(node)
            .and_then(|style| style.get("color"))
            .cloned()
    };
    let inherited = color(item);
    assert_ne!(inherited, color(wrap), "a sibling combinator matches");
    assert_ne!(color(children[0]), inherited, "past a sibling combinator");
    assert_ne!(color(children[1]), inherited, "past a child combinator");
    assert_eq!(color(children[2]), inherited, "no such ancestor");
    assert_ne!(color(children[3]), inherited, "past a selector list");
    Ok(())
}

#[test]
fn animations_and_containers_follow_the_inputs_of_each_cascade() -> TestResult {
    let (mut page, body) = Page::new(&["
        @keyframes fade { from { opacity: 0 } to { opacity: 1 } }
        .fade { animation: fade 1s linear }
        .box { container-type: inline-size }
        @container (min-width: 300px) { .in { color: red } }
        a:visited { color: orange }
    "])?;
    page.append(body, "p", "fade")?;
    let container = page.append(body, "div", "box")?;
    let inside = page.append(container, "span", "in")?;
    let link = page.append(body, "a", "")?;
    page.document
        .set_attribute(link, "href", "https://x.test/")?;

    for (step, animation_time_ms) in [("start", 0.0), ("middle", 500.0), ("back", 250.0)] {
        let options = ScopedBuildOptions {
            animation_time_ms,
            ..ScopedBuildOptions::default()
        };
        page.cascade(step, &options)?;
    }
    for suppress_visited in [true, false, true] {
        let options = ScopedBuildOptions {
            suppress_visited,
            ..ScopedBuildOptions::default()
        };
        page.cascade("visited", &options)?;
    }
    let mut colors = Vec::new();
    for width in [200.0, 400.0, 200.0] {
        let options = ScopedBuildOptions {
            container_boxes: HashMap::from([(container, container_box(width))]),
            ..ScopedBuildOptions::default()
        };
        let map = page.cascade("container", &options)?;
        colors.push(
            map.style(inside)
                .and_then(|style| style.get("color"))
                .cloned(),
        );
    }
    assert_ne!(colors[0], colors[1], "the container query answered");
    assert_eq!(colors[0], colors[2], "and answered again");
    Ok(())
}

#[test]
fn shadow_trees_keep_their_own_rules_between_cascades() -> TestResult {
    let (mut page, body) = Page::new(&["
        .wrap p { color: rgb(9, 9, 9) }
        x-card::part(label) { color: green }
    "])?;
    let host = page.append(body, "x-card", "")?;
    let light = page.append(host, "p", "")?;
    let shadow = page.document.attach_shadow(
        host,
        ShadowOptions {
            mode: ShadowRootMode::Open,
            delegates_focus: false,
            slot_assignment: SlotAssignmentMode::Named,
            clonable: false,
            serializable: false,
        },
    )?;
    let wrap = page.append(shadow, "div", "wrap")?;
    let label = page.append(wrap, "span", "")?;
    page.document.set_attribute(label, "part", "label")?;
    page.append(wrap, "slot", "")?;
    page.shadow_sheets.insert(
        host,
        vec![Stylesheet::parse(
            ".wrap ::slotted(p) { font-weight: 700 }
             .wrap span { font-weight: 700 } :host(.big) .wrap { font-size: 40px }",
        )],
    );
    let map = page.step("first")?;
    let bold = map.style(label).and_then(|style| style.get("font-weight"));
    assert_eq!(
        map.style(light).and_then(|style| style.get("font-weight")),
        bold,
        "`.wrap` is an ancestor of the slot, not of the slotted element"
    );
    page.document.set_attribute(host, "class", "big")?;
    page.step("host class")?;
    page.shadow_sheets
        .insert(host, vec![Stylesheet::parse(".wrap { color: red }")]);
    page.step("shadow sheet replaced")?;
    page.document.remove_child(body, host)?;
    page.step("host removed")?;
    Ok(())
}

#[test]
fn unchanged_elements_keep_their_style_between_cascades() -> TestResult {
    let (mut page, body) = Page::new(&[".flex { display: flex } .flex span { color: red }"])?;
    let flex = page.append(body, "div", "flex")?;
    // A flex item is blockified, which rewrites the style the cascade shares.
    let item = page.append(flex, "span", "")?;
    let other = page.append(body, "p", "")?;
    let first = page.step("first")?;
    page.document.set_attribute(other, "style", "color: blue")?;
    let second = page.step("second")?;
    for node in [flex, item] {
        let (Some(before), Some(after)) = (first.style(node), second.style(node)) else {
            return Err("no style".into());
        };
        assert!(Arc::ptr_eq(before, after), "{node:?} was not reused");
    }
    assert_ne!(first.style(other), second.style(other));
    Ok(())
}
