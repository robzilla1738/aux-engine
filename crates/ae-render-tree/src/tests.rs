//! Differential proof that snapshotting each element's DOM facts changes no computed value.
//!
//! Every test here resolves a document twice — once through the production projection
//! ([`crate::element::DomElement`], which snapshots each slot into a `FactCache`) and once
//! through [`crate::oracle::UncachedElement`], the pre-snapshot projection kept
//! verbatim — and requires the two [`StyleMap`]s to agree on every slot, on the traversal
//! counters, and therefore on every computed property.

use std::error::Error;
use std::sync::Arc;
use std::time::Instant;

use ae_base::NodeSlot;
use ae_css::media::MediaEnvironment;
use ae_css::stylesheet::Stylesheet;
use ae_dom::{Document, DomError, ShadowOptions, ShadowRootMode, SlotAssignmentMode};

use crate::RenderTree;

type TestResult = Result<(), Box<dyn Error>>;

const TAGS: [&str; 8] = ["div", "span", "p", "section", "li", "a", "em", "strong"];

/// Fringe tags used by the spine generator, matching the timing harness shape.
const LEAF_TAGS: [&str; 5] = ["div", "span", "p", "section", "li"];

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

fn open_shadow() -> ShadowOptions {
    ShadowOptions {
        mode: ShadowRootMode::Open,
        delegates_focus: false,
        slot_assignment: SlotAssignmentMode::Named,
        clonable: false,
        serializable: false,
    }
}

#[test]
fn shadow_part_rules_cross_outward_and_win_normal_cascade_context() -> TestResult {
    use ae_css::color::Rgba;
    use ae_style::PropertyValue;

    let mut document = Document::new()?;
    let root = document.root();
    let host = append(&mut document, root, "x-c")?;
    let shadow = document.attach_shadow(host, open_shadow())?;
    let part = append(&mut document, shadow, "span")?;
    document.set_attribute(part, "part", "partp")?;

    let document_sheets = [Stylesheet::parse("x-c::part(partp) { color: green }")];
    let shadow_sheets =
        std::collections::HashMap::from([(host, vec![Stylesheet::parse("span { color: red }")])]);
    let media = MediaEnvironment::default();
    let styles = RenderTree::build_scoped(&document, &document_sheets, &shadow_sheets, &media)?;
    assert_eq!(
        styles.style(part).and_then(|style| style.get("color")),
        Some(&PropertyValue::Color(Rgba::from_u8(0, 128, 0, 255)))
    );
    Ok(())
}

#[test]
fn forwarded_shadow_part_reaches_document_with_intersection_names() -> TestResult {
    use ae_css::color::Rgba;
    use ae_style::PropertyValue;

    let mut document = Document::new()?;
    let root = document.root();
    let outer = append(&mut document, root, "x-outer")?;
    let outer_shadow = document.attach_shadow(outer, open_shadow())?;
    let inner = append(&mut document, outer_shadow, "x-inner")?;
    document.set_attribute(inner, "exportparts", "label: forwarded, active")?;
    let inner_shadow = document.attach_shadow(inner, open_shadow())?;
    let part = append(&mut document, inner_shadow, "span")?;
    document.set_attribute(part, "part", "label active")?;

    let document_sheets = [
        Stylesheet::parse("x-outer::part(forwarded active) { color: green }"),
        Stylesheet::parse("x-outer::part(forwarded missing) { color: blue }"),
    ];
    let media = MediaEnvironment::default();
    let styles = RenderTree::build_scoped(
        &document,
        &document_sheets,
        &std::collections::HashMap::new(),
        &media,
    )?;
    assert_eq!(
        styles.style(part).and_then(|style| style.get("color")),
        Some(&PropertyValue::Color(Rgba::from_u8(0, 128, 0, 255)))
    );
    Ok(())
}

#[test]
fn style_query_computes_opaque_body_color_before_paint() -> TestResult {
    use ae_css::color::Rgba;
    use ae_style::PropertyValue;
    let mut document = Document::new()?;
    let root = document.root();
    let html = append(&mut document, root, "html")?;
    let body = append(&mut document, html, "body")?;
    let sheets = [Stylesheet::parse(
        r"
        @property --ink { syntax: '<color>'; inherits: true; initial-value: red }
        :root { --ink: contrast-color(#000) }
        body { background: red }
        @container style(--ink: white) { body { background: green } }
    ",
    )];
    for (base, expected) in [("#000", [0, 128, 0, 255]), ("#fff", [255, 0, 0, 255])] {
        document.set_attribute(html, "style", &format!("--ink: contrast-color({base})"))?;
        let media = MediaEnvironment::default();
        let flat = RenderTree::build_with_sheets(&document, &sheets);
        let scoped = RenderTree::build_scoped(
            &document,
            &sheets,
            &std::collections::HashMap::new(),
            &media,
        )?;
        for map in [flat, scoped] {
            let style = map.style(body).ok_or("missing body style")?;
            let [r, g, b, a] = expected;
            assert_eq!(
                style.get("background-color"),
                Some(&PropertyValue::Color(Rgba::from_u8(r, g, b, a))),
                "{base}"
            );
        }
    }
    Ok(())
}

/// Resolves `document` through both projections and fails on any disagreement.
fn assert_projections_agree(
    document: &Document,
    sheets: &[Arc<Stylesheet>],
    media: MediaEnvironment,
) {
    let cached = RenderTree::build_with_sheets_and_media(document, sheets, media.clone());
    let raw = RenderTree::build_uncached(document, sheets, media);
    let mut problems: Vec<String> = Vec::new();
    if cached.len() != raw.len() {
        problems.push(format!("length {} vs {}", cached.len(), raw.len()));
    }
    for (slot, style) in cached.map() {
        match raw.style(*slot) {
            Some(expected) if expected == style => {}
            Some(expected) => problems.push(format!(
                "value mismatch at {slot:?}: cached {style:?} vs raw {expected:?}"
            )),
            None => problems.push(format!("raw path has no style for {slot:?}")),
        }
    }
    for slot in raw.map().keys() {
        if cached.style(*slot).is_none() {
            problems.push(format!("cached path has no style for {slot:?}"));
        }
    }
    if cached.traversal_errors() != raw.traversal_errors() {
        problems.push(format!(
            "traversal errors {} vs {}",
            cached.traversal_errors(),
            raw.traversal_errors()
        ));
    }
    if cached.shadow_roots_skipped() != raw.shadow_roots_skipped() {
        problems.push(format!(
            "shadow roots {} vs {}",
            cached.shadow_roots_skipped(),
            raw.shadow_roots_skipped()
        ));
    }
    if cached.first_lines() != raw.first_lines() {
        problems.push(format!(
            "first-line styles {} vs {}",
            cached.first_lines().len(),
            raw.first_lines().len()
        ));
    }
    if cached.befores() != raw.befores() {
        problems.push(format!(
            "before styles {} vs {}",
            cached.befores().len(),
            raw.befores().len()
        ));
    }
    if cached.afters() != raw.afters() {
        problems.push(format!(
            "after styles {} vs {}",
            cached.afters().len(),
            raw.afters().len()
        ));
    }
    assert!(problems.is_empty(), "projections disagree: {problems:#?}");
}

/// Author sheet exercising type, class, id, attribute, descendant, child, state,
/// direction, language, and container matching.
fn feature_sheet() -> Arc<Stylesheet> {
    Stylesheet::parse(
        ":root { color: rgb(1, 2, 3); }
         html { font-size: 18px; }
         body.page { margin-top: 3px; }
         .page .item { padding-top: 4px; }
         #hero { background-color: rgb(9, 8, 7); }
         div > span { color: rgb(4, 4, 4); }
         [data-kind=\"box\"] { margin-bottom: 5px; }
         a:any-link { color: rgb(0, 0, 238); }
         p:dir(rtl) { text-align: right; }
         :lang(en) em { font-style: italic; }
         ol li { margin-inline-start: 6px; }
         [hidden] { display: none; }
         abbr[title] { text-decoration-line: underline; }
         @media (min-width: 1000px) { section { padding-top: 7px; } }
         @container (min-width: 10px) { p { color: rgb(6, 6, 6); } }
         @supports (display: grid) { main { display: block; } }",
    )
}

/// Hand-built document that touches every accessor of the projection.
fn feature_document() -> Result<Document, DomError> {
    let mut document = Document::new()?;
    let root = document.root();
    let html = append(&mut document, root, "html")?;
    document.set_attribute(html, "lang", "en")?;
    append(&mut document, html, "head")?;
    let body = append(&mut document, html, "body")?;
    document.set_attribute(body, "class", "page  wide")?;
    document.set_attribute(
        body,
        "style",
        "--brand: rgb(20, 30, 40); color: var(--brand)",
    )?;
    // Text and comments must not become styled nodes, but they do affect `:empty`.
    append_text(&mut document, body, "hello")?;
    let comment = document.create_comment("note")?;
    document.append_child(body, comment)?;

    let main = append(&mut document, body, "main")?;
    let hero = append(&mut document, main, "div")?;
    document.set_attribute(hero, "id", "hero")?;
    document.set_attribute(hero, "class", "item featured")?;
    document.set_attribute(hero, "data-kind", "box")?;
    document.set_attribute(hero, "dir", "rtl")?;
    append_text(&mut document, hero, "hero")?;
    append(&mut document, hero, "span")?;

    let paragraph = append(&mut document, main, "p")?;
    document.set_attribute(paragraph, "class", "item")?;
    let emphasis = append(&mut document, paragraph, "em")?;
    let link = append(&mut document, emphasis, "a")?;
    document.set_attribute(link, "href", "/docs")?;
    append(&mut document, emphasis, "a")?;

    let hidden = append(&mut document, main, "section")?;
    document.set_attribute(hidden, "hidden", "")?;
    let abbr = append(&mut document, hidden, "abbr")?;
    document.set_attribute(abbr, "title", "expanded")?;

    let list = append(&mut document, main, "ol")?;
    for index in 0..4 {
        let item = append(&mut document, list, "li")?;
        if index % 2 == 0 {
            document.set_attribute(item, "class", "item")?;
        }
        document.set_attribute(
            item,
            "style",
            if index == 1 {
                "padding-top: var(--brand)"
            } else {
                "padding-top: 1px"
            },
        )?;
    }

    // Foreign content: a namespaced element and a namespaced attribute. `xlink:href` must
    // answer `[href]` (local name) while reporting its own namespace.
    let svg = document.create_element_ns_uri(Some("http://www.w3.org/2000/svg"), "svg")?;
    document.append_child(main, svg)?;
    let image = document.create_element_ns_uri(Some("http://www.w3.org/2000/svg"), "image")?;
    document.append_child(svg, image)?;
    document.set_attribute_ns(
        image,
        Some("http://www.w3.org/1999/xlink"),
        "xlink:href",
        "/pixel.png",
    )?;
    document.set_attribute(image, "width", "10")?;

    // An open shadow root is counted and not traversed.
    let host = append(&mut document, main, "div")?;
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
    let shadow_child = document.create_element("span")?;
    document.append_child(shadow, shadow_child)?;

    Ok(document)
}

/// Small deterministic generator for trees the hand-built document does not cover.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
}

/// Builds a deterministic tree of `elements` elements with random attributes and shapes.
///
/// The generator picks an existing node as parent, so it produces chains, wide nodes, and
/// mixed depths in one tree rather than a single synthetic shape.
#[allow(clippy::cast_possible_truncation)]
fn generated_document(seed: u64, elements: usize) -> Result<Document, DomError> {
    let mut document = Document::new()?;
    let root = document.root();
    let mut lcg = Lcg(seed);
    let mut nodes: Vec<NodeSlot> = Vec::with_capacity(elements);
    let first = append(&mut document, root, "html")?;
    nodes.push(first);
    for _ in 1..elements {
        let parent = nodes[(lcg.next() as usize) % nodes.len()];
        let tag = TAGS[(lcg.next() % TAGS.len() as u64) as usize];
        let node = append(&mut document, parent, tag)?;
        match lcg.next() % 9 {
            0 => document.set_attribute(node, "class", "item")?,
            1 => document.set_attribute(node, "class", "item featured")?,
            2 => document.set_attribute(node, "id", "hero")?,
            3 => document.set_attribute(node, "data-kind", "box")?,
            4 => document.set_attribute(node, "dir", "rtl")?,
            5 => document.set_attribute(node, "lang", "fr")?,
            6 => document.set_attribute(node, "style", "color: rgb(1, 1, 1)")?,
            7 => document.set_attribute(node, "href", "/x")?,
            _ => {}
        }
        if lcg.next().is_multiple_of(5) {
            append_text(&mut document, node, "text")?;
        }
        nodes.push(node);
    }
    Ok(document)
}

#[test]
fn projections_agree_on_the_feature_document() -> TestResult {
    let document = feature_document()?;
    let sheets = [feature_sheet()];
    assert_projections_agree(&document, &[], MediaEnvironment::default());
    assert_projections_agree(&document, &sheets, MediaEnvironment::default());
    // Exercise a media branch and a second author sheet at once.
    let second = Stylesheet::parse("main section p { letter-spacing: 1px; }");
    assert_projections_agree(
        &document,
        &[Arc::clone(&sheets[0]), second],
        MediaEnvironment {
            width: 320.0,
            height: 600.0,
            ..MediaEnvironment::default()
        },
    );
    Ok(())
}

#[test]
fn projections_agree_on_generated_trees() -> TestResult {
    let sheets = [feature_sheet()];
    for (seed, elements) in [(1, 32), (2, 250), (3, 800)] {
        let document = generated_document(seed, elements)?;
        assert_projections_agree(&document, &[], MediaEnvironment::default());
        assert_projections_agree(&document, &sheets, MediaEnvironment::default());
    }
    Ok(())
}

#[test]
fn projections_agree_on_empty_and_single_element_documents() -> TestResult {
    let empty = Document::new()?;
    assert_projections_agree(&empty, &[], MediaEnvironment::default());
    let mut single = Document::new()?;
    let root = single.root();
    let html = append(&mut single, root, "html")?;
    let _ = html;
    assert_projections_agree(&single, &[], MediaEnvironment::default());
    Ok(())
}

/// Manual paired measurement: cached vs uncached projection on the same documents.
///
/// Ignored because it is a measurement, not a gate. Run with
/// `cargo test -p ae-render-tree --release --offline paired_cached -- --ignored --nocapture`
///
/// Each pair resolves the same document through both projections back to back, alternating
/// which path goes first, so machine drift inside a pair cancels out. The reported ratio is
/// the median of the per-pair ratios; the per-path numbers are medians over the samples.
#[test]
#[ignore = "manual measurement: paired cached vs uncached build timing"]
#[allow(clippy::print_stdout)]
#[allow(clippy::cast_precision_loss)]
fn paired_cached_versus_uncached_timing() -> TestResult {
    const PAIRS: usize = 9;
    for (elements, depth) in [
        (100, 5),
        (100, 20),
        (100, 50),
        (1_000, 5),
        (1_000, 20),
        (1_000, 50),
        (10_000, 5),
    ] {
        let document = spine_document(elements, depth)?;
        // Warm both paths once so allocator state is not part of the first sample.
        std::hint::black_box(RenderTree::build(&document));
        std::hint::black_box(RenderTree::build_uncached(
            &document,
            &[],
            MediaEnvironment::default(),
        ));
        let mut cached_samples = Vec::with_capacity(PAIRS);
        let mut raw_samples = Vec::with_capacity(PAIRS);
        let mut ratios = Vec::with_capacity(PAIRS);
        for pair in 0..PAIRS {
            let cached_first = pair % 2 == 0;
            let mut cached_ns = 0.0;
            let mut raw_ns = 0.0;
            for cached_pass in [cached_first, !cached_first] {
                let start = Instant::now();
                if cached_pass {
                    let cached = RenderTree::build(&document);
                    cached_ns = start.elapsed().as_secs_f64() * 1e9 / elements as f64;
                    std::hint::black_box(&cached);
                } else {
                    let raw =
                        RenderTree::build_uncached(&document, &[], MediaEnvironment::default());
                    raw_ns = start.elapsed().as_secs_f64() * 1e9 / elements as f64;
                    std::hint::black_box(&raw);
                }
            }
            cached_samples.push(cached_ns);
            raw_samples.push(raw_ns);
            ratios.push(raw_ns / cached_ns);
        }
        cached_samples.sort_by(f64::total_cmp);
        raw_samples.sort_by(f64::total_cmp);
        ratios.sort_by(f64::total_cmp);
        println!(
            "spine {elements:>6} elems  depth {depth:>2}  cached {:>11.1} ns/elem  \
             uncached {:>11.1} ns/elem  ratio {:>5.2}x  (min cached {:>11.1}, min uncached {:>11.1})",
            cached_samples[PAIRS / 2],
            raw_samples[PAIRS / 2],
            ratios[PAIRS / 2],
            cached_samples[0],
            raw_samples[0],
        );
    }
    Ok(())
}

/// Deterministic spine document: `depth` element levels, the rest of the elements as leaves
/// under the deepest spine node.
fn spine_document(elements: usize, depth: usize) -> Result<Document, DomError> {
    let mut document = Document::new()?;
    let root = document.root();
    let mut spine = append(&mut document, root, "html")?;
    for _ in 2..depth {
        spine = append(&mut document, spine, "div")?;
    }
    for index in 0..elements - (depth - 1) {
        let leaf = append(&mut document, spine, LEAF_TAGS[index % LEAF_TAGS.len()])?;
        if index % 3 == 0 {
            document.set_attribute(leaf, "class", "item")?;
        }
        if index % 7 == 0 {
            document.set_attribute(leaf, "class", "item featured")?;
        }
        if index % 11 == 0 {
            document.set_attribute(leaf, "data-kind", "box")?;
        }
    }
    Ok(document)
}
