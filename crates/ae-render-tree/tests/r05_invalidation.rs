#![forbid(unsafe_code)]

//! Gate G2 tests for `R05` selector-derived style invalidation:
//! 1. One class change in a 10,000-element tree restyles only affected elements.
//! 2. Randomized DOM/class/id/attr/state/sibling/`:has()`/`@scope` mutations match
//!    a full fresh cascade on every single step.
//! 3. Inheritance pruning and root `rem` propagation.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::media::MediaEnvironment;
use ae_css::stylesheet::Stylesheet;
use ae_dom::{Document, DomError};
use ae_render_tree::{
    CascadeCache, IncrementalStyleStats, RenderTree, ScopedBuildOptions, StyleMap,
};
use ae_style::ComputedStyle;

fn snapshot_style(style: &ComputedStyle) -> String {
    let mut props: Vec<(&'static str, String)> = style
        .properties
        .iter()
        .map(|(k, v)| (k, format!("{v:?}")))
        .collect();
    props.sort_by_key(|(k, _)| *k);
    let mut custom: Vec<(&str, String)> = style
        .custom_properties
        .iter()
        .map(|(k, v)| (k.as_str(), format!("{v:?}")))
        .collect();
    custom.sort_by_key(|(k, _)| *k);
    format!(
        "p={props:?}|c={custom:?}|pre={:?}|dark={}|ci={}|ord={:?}|rev={}|rfs={:?}|rlh={:?}",
        style.pre_blockified_display,
        style.dark_color_scheme,
        style.color_from_inherit,
        style.list_ordinal,
        style.reversed_list,
        style.root_font_size_px,
        style.root_line_height_px
    )
}

fn snapshot_map(map: &StyleMap) -> BTreeMap<(usize, u32), String> {
    let mut out = BTreeMap::new();
    for slot in map.style_nodes() {
        let Some(style) = map.style(slot) else {
            continue;
        };
        let mut entry = snapshot_style(style);
        for (label, pseudo) in [
            ("|::before=", map.before(slot)),
            ("|::after=", map.after(slot)),
            ("|::first-line=", map.first_line(slot)),
            ("|::first-letter=", map.first_letter(slot)),
        ] {
            if let Some(p) = pseudo {
                entry.push_str(label);
                entry.push_str(&snapshot_style(p));
            }
        }
        out.insert((slot.index(), slot.generation()), entry);
    }
    out
}

fn assert_maps_equal(actual: &StyleMap, expected: &StyleMap, context: &str) {
    let a = snapshot_map(actual);
    let e = snapshot_map(expected);
    let mut details = Vec::new();
    if a != e {
        for (slot, ev) in &e {
            match a.get(slot) {
                None => details.push(format!("missing {slot:?}: expected {ev}")),
                Some(av) if av != ev => {
                    details.push(format!(
                        "mismatch {slot:?}:\n  actual:   {av}\n  expected: {ev}"
                    ));
                }
                Some(_) => {}
            }
            if details.len() >= 3 {
                break;
            }
        }
        for slot in a.keys() {
            if !e.contains_key(slot) {
                details.push(format!("extra {slot:?}"));
                if details.len() >= 4 {
                    break;
                }
            }
        }
    }
    assert!(
        details.is_empty(),
        "incremental style diverged from full cascade ({context}):\n{}",
        details.join("\n")
    );
}

fn apply_step(
    doc: &mut Document,
    map: &mut StyleMap,
    sheets: &[Arc<Stylesheet>],
    media: &MediaEnvironment,
    cache: &mut CascadeCache,
) -> Result<IncrementalStyleStats, DomError> {
    let deltas = doc.take_deltas();
    RenderTree::update_scoped_from_deltas(
        doc,
        &deltas,
        map,
        sheets,
        &HashMap::new(),
        media,
        ScopedBuildOptions::default(),
        cache,
    )
}

struct Seeded10k {
    plain_target: NodeSlot,
    card_target: NodeSlot,
    highlight_section: NodeSlot,
    trigger_el: NodeSlot,
    flag_child: NodeSlot,
    flag_sib: NodeSlot,
}

fn build_10k_tree(doc: &mut Document) -> Result<Seeded10k, DomError> {
    let root = doc.root();
    let html = doc.create_element("html")?;
    doc.append_child(root, html)?;
    let body = doc.create_element("body")?;
    doc.append_child(html, body)?;

    let mut plain_target = None;
    let mut card_target = None;
    let mut highlight_section = None;
    let mut trigger_el = None;
    let mut flag_child = None;
    let mut flag_sib = None;

    for s in 0..200 {
        let section = doc.create_element("section")?;
        doc.append_child(body, section)?;
        if s == 42 {
            highlight_section = Some(section);
            for _ in 0..2 {
                let lbl = doc.create_element("span")?;
                doc.set_attribute(lbl, "class", "label")?;
                doc.append_child(section, lbl)?;
            }
            let card = doc.create_element("div")?;
            doc.set_attribute(card, "class", "card")?;
            doc.append_child(section, card)?;
            card_target = Some(card);

            let trig = doc.create_element("div")?;
            doc.append_child(section, trig)?;
            let next = doc.create_element("div")?;
            doc.set_attribute(next, "class", "next")?;
            doc.append_child(section, next)?;
            trigger_el = Some(trig);

            let anchor = doc.create_element("div")?;
            doc.set_attribute(anchor, "class", "anchor")?;
            let f = doc.create_element("span")?;
            doc.append_child(anchor, f)?;
            doc.append_child(section, anchor)?;
            flag_child = Some(f);

            let anchor_sib = doc.create_element("div")?;
            doc.set_attribute(anchor_sib, "class", "anchor-sib")?;
            let fs = doc.create_element("div")?;
            doc.append_child(section, anchor_sib)?;
            doc.append_child(section, fs)?;
            flag_sib = Some(fs);
        }
        let fillers = if s == 42 { 41 } else { 49 };
        for i in 0..fillers {
            let el = doc.create_element("div")?;
            doc.set_attribute(el, "class", "item")?;
            doc.append_child(section, el)?;
            if s == 100 && i == 25 {
                plain_target = Some(el);
            }
        }
    }

    let (
        Some(plain_target),
        Some(card_target),
        Some(highlight_section),
        Some(trigger_el),
        Some(flag_child),
        Some(flag_sib),
    ) = (
        plain_target,
        card_target,
        highlight_section,
        trigger_el,
        flag_child,
        flag_sib,
    )
    else {
        return Err(DomError::InvalidNode);
    };
    Ok(Seeded10k {
        plain_target,
        card_target,
        highlight_section,
        trigger_el,
        flag_child,
        flag_sib,
    })
}

#[test]
fn one_class_change_in_10000_elements_restyles_only_affected_elements() -> Result<(), DomError> {
    let css = r"
        .item { color: black; }
        .card.active { color: rgb(255, 0, 0); }
        .highlight .label { font-weight: bold; }
        .trigger + .next { color: rgb(0, 128, 0); }
        .anchor:has(> .flag) { border-top-width: 2px; }
        .anchor-sib:has(+ .flag-sib) { border-bottom-width: 2px; }
        .never-present { color: rgb(1, 2, 3); }
    ";
    let sheets = vec![Stylesheet::parse(css)];
    let media = MediaEnvironment::default();
    let empty_shadow = HashMap::new();
    let mut doc = Document::new()?;
    let seeded = build_10k_tree(&mut doc)?;

    doc.set_delta_recording(true);
    let mut cache = CascadeCache::default();
    let mut map = RenderTree::build_scoped_reusing(
        &doc,
        &sheets,
        &empty_shadow,
        &media,
        ScopedBuildOptions::default(),
        &mut cache,
    )?;
    assert!(map.style_nodes().count() >= 10_000);
    let _ = doc.take_deltas();

    let cases = [
        (seeded.plain_target, "item unused-toggle", 0, "unused"),
        (seeded.card_target, "card active", 1, "card.active"),
        (seeded.highlight_section, "highlight", 2, "highlight .label"),
        (seeded.trigger_el, "trigger", 1, "trigger + next"),
        (seeded.flag_child, "flag", 1, "anchor:has(> .flag)"),
        (
            seeded.flag_sib,
            "flag-sib",
            1,
            "anchor-sib:has(+ .flag-sib)",
        ),
    ];
    for (slot, class_val, expected_restyled, label) in cases {
        doc.set_attribute(slot, "class", class_val)?;
        let stats = apply_step(&mut doc, &mut map, &sheets, &media, &mut cache)?;
        assert!(!stats.full_rebuild, "{label}");
        assert_eq!(stats.restyled, expected_restyled, "{label}");
        assert!(stats.reused >= 10_000, "{label}");
        let full = RenderTree::build_scoped(&doc, &sheets, &empty_shadow, &media)?;
        assert_maps_equal(&map, &full, label);
    }
    Ok(())
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn pick(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % (n as u64)).unwrap_or(0)
    }
}

const FUZZ_CSS: &str = r#"
    html { font-size: 16px; }
    html.big { font-size: 20px; }
    .a { color: rgb(10, 20, 30); --accent: red; }
    .b { background-color: rgb(240, 240, 240); }
    .a .c { padding-left: 2rem; color: var(--accent); }
    .a > .b { border-left-width: 3px; }
    #hero { font-weight: bold; }
    #alt { font-style: italic; }
    [data-k] { margin-top: 2px; }
    [data-k="v1"] { margin-bottom: 4px; }
    [data-k~="tok"] { margin-right: 6px; }
    [class*="a"] { outline-width: 1px; }
    :link { text-decoration-line: underline; }
    :disabled { opacity: 0.5; }
    :hover { background-color: rgb(255, 255, 0); }
    :empty { min-height: 5px; }
    :dir(rtl) { direction: rtl; }
    :lang(fr) { quotes: "«" "»"; }
    .a + .b { border-top-width: 4px; }
    .a ~ .c { border-bottom-width: 5px; }
    .a + .b + .c { padding-top: 7px; }
    .a + .b .c { padding-right: 9px; }
    li:first-child { margin-left: 1px; }
    li:last-child { margin-left: 2px; }
    li:only-child { margin-left: 3px; }
    li:nth-child(2n of .item) { letter-spacing: 1px; }
    li:nth-last-child(2) { word-spacing: 2px; }
    .gate:has(.flag) { color: rgb(120, 0, 120); }
    .gate:has(> .flag) .c { border-right-width: 6px; }
    .gate:has(+ .b) { padding-bottom: 8px; }
    .gate:has(~ .c) { margin-left: 11px; }
    .gate:has(+ .b .flag) { padding-bottom: 12px; }
    .gate:has(> .a + .b) { border-right-width: 10px; }
    .gate:has(> .b:not(.c)) { border-top-width: 13px; }
    :is(.a, .b).c { font-size: 14px; }
    .flex { display: flex; }
    .contents { display: contents; }
    .wide { width: 200px; }
    .child { width: inherit; }
    .gate:has(> :not(.skip)) { border-top-width: 5px; }
    .gate:has(.flag) .c { border-right-width: 6px; }
    .flex .contents > span { color: rgb(0, 90, 180); }
    :has(> .flag) + .c { border-left-width: 9px; }
    :has(> .flag) .c { border-left-width: 9px; }
    .gate:has(> .a + .b) .c { outline-width: 2px; }
    .a::before { content: "x"; color: rgb(1, 2, 3); }
    @scope (.gate) to (.limit) {
        .scoped { color: rgb(0, 150, 0); }
    }
"#;

const FUZZ_TAGS: [&str; 6] = ["div", "span", "li", "a", "button", "p"];
const FUZZ_CLASSES: [&str; 20] = [
    "",
    "a",
    "b",
    "c",
    "a b",
    "b c",
    "a b c",
    "flag",
    "gate",
    "limit",
    "scoped",
    "item",
    "flex",
    "big",
    "a flag item",
    "contents",
    "wide",
    "child",
    "skip",
    "contents child",
];

fn mutate_fuzz_dom(
    doc: &mut Document,
    rng: &mut Rng,
    elements: &mut Vec<NodeSlot>,
    texts: &mut Vec<NodeSlot>,
) -> Result<(), DomError> {
    let ids = ["", "hero", "alt", "other"];
    let data_vals = ["", "v1", "tok", "v1 tok", "v2"];
    let inline_styles = [
        "",
        "color: rgb(9, 8, 7);",
        "display: block;",
        "--accent: blue;",
    ];
    let el = elements[rng.pick(elements.len())];
    let html = elements[0];
    let body = elements[1];
    match rng.pick(14) {
        0 | 1 => {
            let _ = doc.set_attribute(el, "class", FUZZ_CLASSES[rng.pick(FUZZ_CLASSES.len())]);
        }
        2 => {
            let _ = doc.remove_attribute(el, "class");
        }
        3 => {
            let val = ids[rng.pick(ids.len())];
            let _ = if val.is_empty() {
                doc.remove_attribute(el, "id")
            } else {
                doc.set_attribute(el, "id", val)
            };
        }
        4 => {
            let val = data_vals[rng.pick(data_vals.len())];
            let _ = if val.is_empty() {
                doc.remove_attribute(el, "data-k")
            } else {
                doc.set_attribute(el, "data-k", val)
            };
        }
        5 => {
            let st = inline_styles[rng.pick(inline_styles.len())];
            let _ = if st.is_empty() {
                doc.remove_attribute(el, "style")
            } else {
                doc.set_attribute(el, "style", st)
            };
        }
        6 => {
            let _ = if rng.pick(2) == 0 {
                doc.set_attribute(el, "href", "https://example.test/")
            } else {
                doc.remove_attribute(el, "href")
            };
        }
        7 => {
            let _ = if rng.pick(2) == 0 {
                doc.set_attribute(el, "disabled", "")
            } else {
                doc.remove_attribute(el, "disabled")
            };
        }
        8 => match rng.pick(3) {
            0 => {
                let _ = doc.set_attribute(el, "dir", "rtl");
            }
            1 => {
                let _ = doc.set_attribute(el, "lang", "fr");
            }
            _ => {
                let _ = doc.remove_attribute(el, "dir");
                let _ = doc.remove_attribute(el, "lang");
            }
        },
        9 => doc.set_hovered_element((rng.pick(2) == 0).then_some(el)),
        10 if el != html && el != body => {
            let new_parent = elements[1 + rng.pick(elements.len() - 1)];
            let _ = doc.append_child(new_parent, el);
        }
        11 => {
            let child = doc.create_element(FUZZ_TAGS[rng.pick(FUZZ_TAGS.len())])?;
            let _ = doc.set_attribute(child, "class", FUZZ_CLASSES[rng.pick(FUZZ_CLASSES.len())]);
            if doc.append_child(el, child).is_ok() {
                elements.push(child);
            }
        }
        12 if !texts.is_empty() => {
            let t = texts[rng.pick(texts.len())];
            let len = doc.node_length(t).unwrap_or(0);
            let _ = doc.replace_data(t, 0, len, if rng.pick(2) == 0 { "" } else { "text" });
        }
        _ => {
            let t = doc.create_text(if rng.pick(2) == 0 { "" } else { "hi" })?;
            if doc.append_child(el, t).is_ok() {
                texts.push(t);
            }
        }
    }
    Ok(())
}

#[test]
fn randomized_mutations_match_full_cascade_every_step() -> Result<(), DomError> {
    let sheets = vec![Stylesheet::parse(FUZZ_CSS)];
    let media = MediaEnvironment::default();
    let empty_shadow = HashMap::new();
    let mut doc = Document::new()?;
    let root = doc.root();
    let html = doc.create_element("html")?;
    doc.append_child(root, html)?;
    let body = doc.create_element("body")?;
    doc.append_child(html, body)?;

    let mut elements = vec![html, body];
    let mut texts = Vec::new();
    let mut rng = Rng(0x505E_F022_1234_5678);
    for i in 0..24 {
        let el = doc.create_element(FUZZ_TAGS[i % FUZZ_TAGS.len()])?;
        let parent = if i < 6 {
            body
        } else {
            elements[1 + rng.pick(elements.len() - 1)]
        };
        doc.append_child(parent, el)?;
        elements.push(el);
    }

    doc.set_delta_recording(true);
    let mut cache = CascadeCache::default();
    let mut map = RenderTree::build_scoped_reusing(
        &doc,
        &sheets,
        &empty_shadow,
        &media,
        ScopedBuildOptions::default(),
        &mut cache,
    )?;
    let _ = doc.take_deltas();

    let mut incremental_steps = 0_usize;
    for step in 0..900 {
        mutate_fuzz_dom(&mut doc, &mut rng, &mut elements, &mut texts)?;
        let deltas = doc.take_deltas();
        let stats = RenderTree::update_scoped_from_deltas(
            &doc,
            &deltas,
            &mut map,
            &sheets,
            &empty_shadow,
            &media,
            ScopedBuildOptions::default(),
            &mut cache,
        )?;
        if !stats.full_rebuild {
            incremental_steps += 1;
        }
        let full = RenderTree::build_scoped(&doc, &sheets, &empty_shadow, &media)?;
        assert_maps_equal(&map, &full, &format!("step {step} deltas={deltas:?}"));
    }
    assert!(
        incremental_steps >= 860,
        "expected almost all fuzz steps to run incrementally, got {incremental_steps}/900"
    );
    Ok(())
}

#[test]
fn inherited_color_stops_at_override_and_root_rem_propagates() -> Result<(), DomError> {
    let css = r"
        html { font-size: 16px; }
        html.large { font-size: 24px; }
        .parent.red { color: rgb(255, 0, 0); }
        .override { color: rgb(0, 0, 255); font-size: 12px; }
        .child { padding-left: 2rem; }
    ";
    let sheets = vec![Stylesheet::parse(css)];
    let media = MediaEnvironment::default();
    let empty_shadow = HashMap::new();
    let mut doc = Document::new()?;
    let root = doc.root();
    let html = doc.create_element("html")?;
    doc.append_child(root, html)?;
    let body = doc.create_element("body")?;
    doc.append_child(html, body)?;
    let parent = doc.create_element("div")?;
    doc.set_attribute(parent, "class", "parent")?;
    doc.append_child(body, parent)?;
    let over = doc.create_element("div")?;
    doc.set_attribute(over, "class", "override")?;
    doc.append_child(parent, over)?;
    let leaf = doc.create_element("span")?;
    doc.set_attribute(leaf, "class", "child")?;
    doc.append_child(over, leaf)?;

    doc.set_delta_recording(true);
    let mut cache = CascadeCache::default();
    let mut map = RenderTree::build_scoped_reusing(
        &doc,
        &sheets,
        &empty_shadow,
        &media,
        ScopedBuildOptions::default(),
        &mut cache,
    )?;
    let _ = doc.take_deltas();

    doc.set_attribute(parent, "class", "parent red")?;
    let stats = apply_step(&mut doc, &mut map, &sheets, &media, &mut cache)?;
    assert_eq!(stats.restyled, 2, "must stop at .override before leaf");
    let full = RenderTree::build_scoped(&doc, &sheets, &empty_shadow, &media)?;
    assert_maps_equal(&map, &full, "inherited color stop");

    doc.set_attribute(html, "class", "large")?;
    let stats = apply_step(&mut doc, &mut map, &sheets, &media, &mut cache)?;
    assert_eq!(stats.restyled, map.style_nodes().count());
    let full = RenderTree::build_scoped(&doc, &sheets, &empty_shadow, &media)?;
    assert_maps_equal(&map, &full, "root rem change");
    Ok(())
}

type Skeleton = (Document, Vec<Arc<Stylesheet>>, CascadeCache, StyleMap);

fn new_document_with_skeleton(css: &str) -> Result<Skeleton, DomError> {
    let sheets = vec![Stylesheet::parse(css)];
    let media = MediaEnvironment::default();
    let empty = HashMap::new();
    let mut doc = Document::new()?;
    let root = doc.root();
    let html = doc.create_element("html")?;
    doc.append_child(root, html)?;
    let body = doc.create_element("body")?;
    doc.append_child(html, body)?;
    doc.set_delta_recording(true);
    let mut cache = CascadeCache::default();
    let map = RenderTree::build_scoped_reusing(
        &doc,
        &sheets,
        &empty,
        &media,
        ScopedBuildOptions::default(),
        &mut cache,
    )?;
    let _ = doc.take_deltas();
    Ok((doc, sheets, cache, map))
}

fn step_and_compare(
    doc: &mut Document,
    map: &mut StyleMap,
    sheets: &[Arc<Stylesheet>],
    cache: &mut CascadeCache,
    label: &str,
) -> Result<IncrementalStyleStats, DomError> {
    let empty = HashMap::new();
    let media = MediaEnvironment::default();
    let deltas = doc.take_deltas();
    let stats = RenderTree::update_scoped_from_deltas(
        doc,
        &deltas,
        map,
        sheets,
        &empty,
        &media,
        ScopedBuildOptions::default(),
        cache,
    )?;
    let full = RenderTree::build_scoped(doc, sheets, &empty, &media)?;
    assert_maps_equal(map, &full, label);
    Ok(stats)
}

#[test]
fn has_descendant_removal_restyles_descendant_subject() -> Result<(), DomError> {
    let (mut doc, sheets, mut cache, mut map) =
        new_document_with_skeleton(".gate:has(.flag) .c { border-right-width: 6px; }")?;
    let body = doc
        .first_child(doc.root())?
        .and_then(|html| doc.last_child(html).ok().flatten());
    let body = body.ok_or(DomError::InvalidState)?;
    let gate = doc.create_element("div")?;
    doc.set_attribute(gate, "class", "gate")?;
    doc.append_child(body, gate)?;
    let flag = doc.create_element("div")?;
    doc.set_attribute(flag, "class", "flag")?;
    doc.append_child(gate, flag)?;
    let subject = doc.create_element("div")?;
    doc.set_attribute(subject, "class", "c")?;
    doc.append_child(gate, subject)?;
    let stats = step_and_compare(&mut doc, &mut map, &sheets, &mut cache, "has insertion")?;
    assert!(!stats.full_rebuild);
    doc.remove_child(gate, flag)?;
    let stats = step_and_compare(
        &mut doc,
        &mut map,
        &sheets,
        &mut cache,
        "has descendant removal",
    )?;
    assert!(!stats.full_rebuild);
    assert!(
        map.style(subject)
            .and_then(|style| style.get("border-right-width"))
            .is_none_or(|value| !format!("{value:?}").contains('6')),
        "subject must lose the :has descendant rule"
    );
    Ok(())
}

#[test]
fn has_negated_child_insertion_restyles_anchor() -> Result<(), DomError> {
    let (mut doc, sheets, mut cache, mut map) =
        new_document_with_skeleton(".gate:has(> :not(.skip)) { border-top-width: 5px; }")?;
    let body = doc
        .first_child(doc.root())?
        .and_then(|html| doc.last_child(html).ok().flatten());
    let body = body.ok_or(DomError::InvalidState)?;
    let gate = doc.create_element("div")?;
    doc.set_attribute(gate, "class", "gate")?;
    doc.append_child(body, gate)?;
    let _ = step_and_compare(&mut doc, &mut map, &sheets, &mut cache, "initial gate")?;
    let child = doc.create_element("div")?;
    doc.set_attribute(child, "class", "x")?;
    doc.append_child(gate, child)?;
    let stats = step_and_compare(
        &mut doc,
        &mut map,
        &sheets,
        &mut cache,
        "has negated insertion",
    )?;
    assert!(!stats.full_rebuild);
    let value = map
        .style(gate)
        .and_then(|style| style.get("border-top-width"))
        .map(|value| format!("{value:?}"))
        .unwrap_or_default();
    assert!(
        value.contains('5'),
        "anchor must receive :has rule: {value}"
    );
    Ok(())
}

#[test]
fn inherited_non_inherited_property_restyles_child() -> Result<(), DomError> {
    let (mut doc, sheets, mut cache, mut map) =
        new_document_with_skeleton(".wide { width: 200px; } .child { width: inherit; }")?;
    let body = doc
        .first_child(doc.root())?
        .and_then(|html| doc.last_child(html).ok().flatten());
    let body = body.ok_or(DomError::InvalidState)?;
    let parent = doc.create_element("div")?;
    doc.append_child(body, parent)?;
    let child = doc.create_element("div")?;
    doc.set_attribute(child, "class", "child")?;
    doc.append_child(parent, child)?;
    let _ = step_and_compare(&mut doc, &mut map, &sheets, &mut cache, "initial child")?;
    doc.set_attribute(parent, "class", "wide")?;
    let stats = step_and_compare(
        &mut doc,
        &mut map,
        &sheets,
        &mut cache,
        "parent width inherit",
    )?;
    assert!(!stats.full_rebuild);
    assert_eq!(stats.restyled, 2, "parent and inherit-dependent child");
    Ok(())
}

#[test]
fn flex_blockification_propagates_through_display_contents() -> Result<(), DomError> {
    let (mut doc, sheets, mut cache, mut map) =
        new_document_with_skeleton(".flex { display: flex; } .contents { display: contents; }")?;
    let body = doc
        .first_child(doc.root())?
        .and_then(|html| doc.last_child(html).ok().flatten());
    let body = body.ok_or(DomError::InvalidState)?;
    let wrapper = doc.create_element("div")?;
    doc.append_child(body, wrapper)?;
    let contents = doc.create_element("div")?;
    doc.set_attribute(contents, "class", "contents")?;
    doc.append_child(wrapper, contents)?;
    let span = doc.create_element("span")?;
    doc.append_child(contents, span)?;
    let _ = step_and_compare(&mut doc, &mut map, &sheets, &mut cache, "initial contents")?;
    doc.set_attribute(wrapper, "class", "flex")?;
    let stats = step_and_compare(
        &mut doc,
        &mut map,
        &sheets,
        &mut cache,
        "flex through contents",
    )?;
    assert!(!stats.full_rebuild);
    let display = map
        .style(span)
        .and_then(|style| style.get("display"))
        .map(|value| format!("{value:?}"))
        .unwrap_or_default();
    assert!(
        display.contains("block"),
        "grandchild must blockify: {display}"
    );
    Ok(())
}

#[test]
fn lang_ancestor_attribute_restyles_descendant() -> Result<(), DomError> {
    let (mut doc, sheets, mut cache, mut map) =
        new_document_with_skeleton("span:lang(fr) { color: rgb(1, 2, 3); }")?;
    let body = doc
        .first_child(doc.root())?
        .and_then(|html| doc.last_child(html).ok().flatten());
    let body = body.ok_or(DomError::InvalidState)?;
    let div = doc.create_element("div")?;
    doc.append_child(body, div)?;
    let span = doc.create_element("span")?;
    doc.append_child(div, span)?;
    let _ = step_and_compare(&mut doc, &mut map, &sheets, &mut cache, "initial lang")?;
    doc.set_attribute(div, "lang", "fr")?;
    let stats = step_and_compare(&mut doc, &mut map, &sheets, &mut cache, "ancestor lang")?;
    assert!(!stats.full_rebuild);
    // The div inherits its changed --ae-content-language custom property, so
    // the div and its dependent span both recascade.
    assert_eq!(stats.restyled, 2);
    let color = map
        .style(span)
        .and_then(|style| style.get("color"))
        .map(|value| format!("{value:?}"))
        .unwrap_or_default();
    assert!(
        color.contains('1') && color.contains('2'),
        "lang color: {color}"
    );
    Ok(())
}

#[test]
fn inserted_list_item_updates_following_ordinates() -> Result<(), DomError> {
    let (mut doc, sheets, mut cache, mut map) =
        new_document_with_skeleton("li { color: rgb(7, 8, 9); }")?;
    let body = doc
        .first_child(doc.root())?
        .and_then(|html| doc.last_child(html).ok().flatten());
    let body = body.ok_or(DomError::InvalidState)?;
    let ol = doc.create_element("ol")?;
    doc.append_child(body, ol)?;
    let first = doc.create_element("li")?;
    doc.append_child(ol, first)?;
    let second = doc.create_element("li")?;
    doc.append_child(ol, second)?;
    let _ = step_and_compare(&mut doc, &mut map, &sheets, &mut cache, "initial list")?;
    let inserted = doc.create_element("li")?;
    doc.insert_before(ol, inserted, first)?;
    let stats = step_and_compare(&mut doc, &mut map, &sheets, &mut cache, "insert list item")?;
    assert!(!stats.full_rebuild);
    assert!(map.style(inserted).is_some());
    Ok(())
}

#[test]
fn unfiltered_has_anchor_removal_restyles_descendant() -> Result<(), DomError> {
    let (mut doc, sheets, mut cache, mut map) =
        new_document_with_skeleton(":has(> .flag) .c { border-left-width: 9px; }")?;
    let body = doc
        .first_child(doc.root())?
        .and_then(|html| doc.last_child(html).ok().flatten());
    let body = body.ok_or(DomError::InvalidState)?;
    let wrap = doc.create_element("div")?;
    doc.append_child(body, wrap)?;
    let c = doc.create_element("div")?;
    doc.set_attribute(c, "class", "c")?;
    doc.append_child(wrap, c)?;
    let _ = step_and_compare(
        &mut doc,
        &mut map,
        &sheets,
        &mut cache,
        "initial unfiltered",
    )?;
    let flag = doc.create_element("div")?;
    doc.set_attribute(flag, "class", "flag")?;
    doc.append_child(wrap, flag)?;
    let stats = step_and_compare(
        &mut doc,
        &mut map,
        &sheets,
        &mut cache,
        "unfiltered insertion",
    )?;
    assert!(!stats.full_rebuild);
    let width = |map: &StyleMap| {
        map.style(c)
            .and_then(|style| style.get("border-left-width"))
            .map(|value| format!("{value:?}"))
            .unwrap_or_default()
    };
    assert!(
        width(&map).contains('9'),
        "descendant gains rule: {}",
        width(&map)
    );
    doc.remove_child(wrap, flag)?;
    let stats = step_and_compare(
        &mut doc,
        &mut map,
        &sheets,
        &mut cache,
        "unfiltered removal",
    )?;
    assert!(!stats.full_rebuild);
    assert!(
        !width(&map).contains('9'),
        "plain :has() anchor removal must restyle descendant: {}",
        width(&map)
    );
    Ok(())
}
