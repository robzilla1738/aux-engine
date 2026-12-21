//! Accessibility of the render path: names, roles, and text survive parsing,
//! style resolution, layout, and paint recording.
//!
//! [`ae_a11y`] builds its tree from an explicit [`Snapshot`] projection of the
//! DOM, so the render pipeline never reads the accessibility tree. These tests
//! pin that separation:
//!
//! 1. The A12 golden render fixtures (`ae-shell-headless/tests/pages/`) and an
//!    equivalent document with real semantics are parsed by `ae-dom`'s HTML
//!    parser and projected onto a snapshot.
//! 2. The accessibility tree is built and its roles, names, and text checked:
//!    headings, links, and `img` `alt` keep their semantics, decoration-only
//!    spans invent no names, and decorated text is carried exactly once.
//! 3. The same document instance then runs the style-collection, cascade,
//!    layout, and display-list stages of `render_html`; the snapshot and the
//!    accessibility tree must be identical afterwards.
//!
//! The fixtures are read from the sibling crate rather than copied, so the
//! documents the renderer is golden-tested against are the ones pinned here.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ae_a11y::{
    AccessibleNode, Attribute, Role, Snapshot, SnapshotNode, accessibility_tree, panel_json,
};
use ae_base::NodeSlot;
use ae_css::media::MediaEnvironment;
use ae_dom::Document;
use ae_layout::{ConstraintSpace, Fragment, FragmentTree};
use ae_paint::{DisplayListBuilder, fragment_slot};
use ae_render_tree::{RenderTree, StyleMap};
use ae_runtime::dom::layout_tree::LayoutArena;
use ae_runtime::dom::stylesheets::{NoLoader, collect_stylesheets};
use ae_text::{FontSet, builtin_face};

type TestResult = Result<(), Box<dyn Error>>;

/// Layout viewport the A12 goldens render at (`golden_pages.rs`, `FIXTURE_WIDTH`).
const VIEWPORT: f64 = 240.0;

/// One A12 fixture with the exact page text the accessibility tree must carry.
const FIXTURES: [(&str, &str); 3] = [
    ("block.html", "Block flow Margins, borders, background."),
    (
        "inline.html",
        "Inline text the quick brown fox jumps over the lazy dog underline overline strike",
    ),
    ("flex-grid.html", "Flex and grid"),
];

/// A document with the A12 fixture structure plus real semantics.
///
/// No replaced elements: this layout revision rejects `img`
/// (`LayoutError::Unsupported` "element"), so the image rules are pinned
/// separately by [`ALT_TEXT`].
const SEMANTIC: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Semantic fixture</title>
<style>
  html, body { margin: 0; width: 240px; }
  body { font-size: 16px; line-height: 22px; }
  .title { margin: 0; font-size: 16px; line-height: 24px; }
  .wrapped { width: 180px; margin: 4px 0 0 0; }
  .decorations { margin: 6px 0 0 0; }
  .u { text-decoration-line: underline; }
  .o { text-decoration-line: overline; }
  .s { text-decoration-line: line-through; }
</style>
</head>
<body>
  <main>
    <h1 class="title">Inline text</h1>
    <nav aria-label="Primary"><a href="/docs">Documentation</a></nav>
    <p class="wrapped">the quick brown fox jumps over the <a href="/lazy">lazy dog</a></p>
    <p class="decorations"><span class="u">underline</span></p>
    <p class="decorations"><span class="o">overline</span></p>
    <p class="decorations"><span class="s">strike</span></p>
  </main>
</body>
</html>"#;

/// Image semantics: non-empty `alt` names the image, empty `alt` is
/// presentational (HTML-AAM rows `el-img`/`el-img-empty-alt`).
const ALT_TEXT: &str = r#"<!doctype html>
<html><head><title>Alt text</title></head>
<body>
  <h1>Images</h1>
  <img src="logo.png" alt="Aux Engine logo">
  <img src="rule.png" alt="">
  <img src="unknown.png">
</body></html>"#;

fn pages_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../ae-shell-headless/tests/pages")
}

fn fixture(name: &str) -> Result<String, Box<dyn Error>> {
    let path = pages_dir().join(name);
    let html =
        std::fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(html)
}

fn parse(html: &str) -> Result<Document, Box<dyn Error>> {
    let mut document = Document::new()?;
    document.set_document_html(html)?;
    Ok(document)
}

/// Project a parsed document onto the accessibility snapshot model.
///
/// Every element and text node keeps its document order, so snapshot ids are
/// the preorder position the tree builder expects. Comments, the doctype, and
/// the document node itself are structural and carry no accessibility
/// semantics, so their children attach to the nearest projected ancestor.
fn snapshot_of(document: &Document) -> Result<Snapshot, Box<dyn Error>> {
    let mut nodes: Vec<SnapshotNode> = Vec::new();
    let mut next_id: u32 = 1;
    let mut stack: Vec<(NodeSlot, Option<u32>)> = Vec::new();
    for child in children_of(document, document.root())?.into_iter().rev() {
        stack.push((child, None));
    }
    while let Some((node, parent)) = stack.pop() {
        let (local_name, text, attributes, id) = match document.node_type(node)? {
            1 => {
                let id = next_id;
                next_id = next_id.saturating_add(1);
                let attributes = document
                    .attribute_pairs_ns(node)?
                    .into_iter()
                    .map(|attribute| Attribute {
                        name: attribute.name,
                        value: attribute.value,
                    })
                    .collect();
                (
                    document.element_local_name(node)?.to_owned(),
                    String::new(),
                    attributes,
                    Some(id),
                )
            }
            3 => {
                let id = next_id;
                next_id = next_id.saturating_add(1);
                (
                    "#text".to_owned(),
                    document.text(node)?.to_owned(),
                    Vec::new(),
                    Some(id),
                )
            }
            _ => (String::new(), String::new(), Vec::new(), None),
        };
        let child_parent = match id {
            Some(id) => {
                nodes.push(SnapshotNode {
                    id,
                    parent,
                    local_name,
                    attributes,
                    text,
                });
                Some(id)
            }
            None => parent,
        };
        for child in children_of(document, node)?.into_iter().rev() {
            stack.push((child, child_parent));
        }
    }
    Ok(Snapshot::new(nodes)?)
}

fn children_of(document: &Document, node: NodeSlot) -> Result<Vec<NodeSlot>, Box<dyn Error>> {
    let mut children = Vec::new();
    let mut cursor = document.first_child(node)?;
    while let Some(child) = cursor {
        children.push(child);
        cursor = document.next_sibling(child)?;
    }
    Ok(children)
}

/// Measured coverage of one style, layout, and paint-recording pass.
#[derive(Debug, Default, PartialEq, Eq)]
struct Pass {
    sheets: usize,
    resolved_elements: usize,
    fragments: usize,
    keyed_fragments: usize,
    display_items: usize,
}

/// Run the `render_html` stages that can read the DOM: collect author sheets,
/// resolve the cascade, build and lay out the fragment tree, and record the
/// display list.
///
/// Rasterization is omitted because it consumes only the lowered scene: no
/// stage after the display list receives the document or the snapshot.
fn resolve_layout_and_paint(document: &Document) -> Result<Pass, Box<dyn Error>> {
    let media = MediaEnvironment {
        width: VIEWPORT,
        height: 768.0,
        device_width: VIEWPORT,
        device_height: 768.0,
        ..MediaEnvironment::default()
    };
    let collected = collect_stylesheets(document, &mut NoLoader)?;
    let sheets = collected.sheets_matching(&media);
    let styles = RenderTree::build_with_sheets_and_media(document, &sheets, media);
    let fonts = Arc::new(FontSet::new(vec![builtin_face()?]));
    let arena = LayoutArena::build(document, &styles, Arc::clone(&fonts))?;
    let laid = arena.layout(&ConstraintSpace::horizontal(VIEWPORT))?;
    let (paint_styles, keyed) = paint_styles(&laid.fragment_tree, &styles);
    let mut builder = DisplayListBuilder::new(&laid.fragment_tree, &paint_styles);
    let display_list = builder.build();
    Ok(Pass {
        sheets: sheets.len(),
        resolved_elements: styles.len(),
        fragments: fragment_count(&laid.fragment_tree.root),
        keyed_fragments: keyed,
        display_items: display_list.items.len(),
    })
}

/// Paint style side table keyed by fragment pre-order slot.
///
/// Text fragments carry no DOM slot, so they inherit the nearest ancestor
/// element's style, exactly like `ae_shell_headless::render`'s keying pass.
fn paint_styles(tree: &FragmentTree, cascade: &StyleMap) -> (ae_paint::StyleMap, usize) {
    let mut styles = ae_paint::StyleMap::new();
    let mut index = 0u32;
    key_fragment(&tree.root, None, cascade, &mut styles, &mut index);
    (styles, usize::try_from(index).unwrap_or(0))
}

fn key_fragment(
    fragment: &Fragment,
    inherited: Option<NodeSlot>,
    cascade: &StyleMap,
    styles: &mut ae_paint::StyleMap,
    index: &mut u32,
) {
    let slot = fragment_slot(*index);
    *index = index.saturating_add(1);
    let governing = fragment.node.or(inherited);
    if let Some(style) = governing.and_then(|node| cascade.style(node)) {
        styles.insert(slot, Arc::clone(style));
    }
    for child in &fragment.children {
        key_fragment(child, governing, cascade, styles, index);
    }
}

fn fragment_count(fragment: &Fragment) -> usize {
    let mut count = 1usize;
    for child in &fragment.children {
        count = count.saturating_add(fragment_count(child));
    }
    count
}

/// Preorder `(id, role, name)` outline of a tree.
fn outline(tree: &[AccessibleNode]) -> Vec<(u32, &'static str, String)> {
    let mut out = Vec::new();
    let mut stack: Vec<&AccessibleNode> = tree.iter().rev().collect();
    while let Some(node) = stack.pop() {
        out.push((node.id, node.role.name(), node.name.clone()));
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
    out
}

/// Preorder accessibility text of every node.
fn texts(tree: &[AccessibleNode]) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack: Vec<&AccessibleNode> = tree.iter().rev().collect();
    while let Some(node) = stack.pop() {
        out.push(node.text.clone());
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
    out
}

fn find_role(tree: &[AccessibleNode], role: Role) -> Option<&AccessibleNode> {
    let mut stack: Vec<&AccessibleNode> = tree.iter().rev().collect();
    while let Some(node) = stack.pop() {
        if node.role == role {
            return Some(node);
        }
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
    None
}

fn occurrences(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

#[test]
fn a12_fixtures_expose_one_document_object_with_their_page_text() -> TestResult {
    for (name, expected) in FIXTURES {
        let document = parse(&fixture(name)?)?;
        let tree = accessibility_tree(&snapshot_of(&document)?);
        assert_eq!(tree.len(), 1, "{name}: a parsed document exposes one root");
        let root = &tree[0];
        assert_eq!(root.role, Role::Document, "{name}: html maps to document");
        assert_eq!(
            root.name, "",
            "{name}: the document role takes no name from its contents"
        );
        // `p` is an explicit `paragraph` object (HTML-AAM), while generic
        // wrapper divs/spans stay flattened into their exposed ancestor.
        let flattened = texts(&tree).join(" ");
        assert_eq!(flattened, expected, "{name}: page text");
        assert!(
            outline(&tree)
                .iter()
                .all(|(_, role, _)| *role == "document" || *role == "paragraph"),
            "{name}: generic content stays flattened, got {:?}",
            outline(&tree)
        );
        // Text decoration must not duplicate the decorated words.
        for word in ["underline", "overline", "strike"] {
            assert!(
                occurrences(&flattened, word) <= 1,
                "{name}: {word:?} appears more than once in {:?}",
                flattened
            );
        }
        // Every fixture <title> ends in "fixture": metadata is not page text.
        assert!(
            !flattened.contains("fixture"),
            "{name}: the <title> text leaked into {:?}",
            flattened
        );
    }
    Ok(())
}

#[test]
fn style_layout_and_paint_recording_leave_the_tree_unchanged() -> TestResult {
    let semantic = SEMANTIC.to_owned();
    let mut documents = vec![("semantic", semantic)];
    for (name, _) in FIXTURES {
        documents.push((name, fixture(name)?));
    }
    for (name, html) in documents {
        let document = parse(&html)?;
        let before_snapshot = snapshot_of(&document)?;
        let before = accessibility_tree(&before_snapshot);
        assert_eq!(
            before.len(),
            1,
            "{name}: the document object is the single root: {before:?}"
        );
        let pass = resolve_layout_and_paint(&document)?;
        assert!(
            pass.sheets >= 1,
            "{name}: the author <style> reached the cascade: {pass:?}"
        );
        assert!(
            pass.resolved_elements >= 4,
            "{name}: every element resolved a style: {pass:?}"
        );
        assert!(
            pass.fragments >= 4 && pass.keyed_fragments == pass.fragments,
            "{name}: every fragment was laid out and keyed: {pass:?}"
        );
        assert!(
            pass.display_items >= 1,
            "{name}: the display list recorded work: {pass:?}"
        );
        let after_snapshot = snapshot_of(&document)?;
        let after = accessibility_tree(&after_snapshot);
        assert_eq!(
            after_snapshot.nodes(),
            before_snapshot.nodes(),
            "{name}: the render stages must not mutate the DOM"
        );
        assert_eq!(
            panel_json(&after),
            panel_json(&before),
            "{name}: style, layout, and paint recording must not change the tree"
        );
    }
    Ok(())
}

#[test]
fn semantic_document_keeps_roles_names_and_text() -> TestResult {
    let document = parse(SEMANTIC)?;
    let tree = accessibility_tree(&snapshot_of(&document)?);
    let root = tree.first().ok_or("semantic document has no root")?;
    assert_eq!(root.role, Role::Document);

    let main = find_role(&tree, Role::Main).ok_or("main landmark missing")?;
    assert_eq!(
        main.name, "",
        "a landmark without an author name must not invent one"
    );
    assert!(
        texts(&tree).join(" ").contains("lazy dog"),
        "inline link text remains present"
    );
    let paragraphs: Vec<&AccessibleNode> = {
        let mut found = Vec::new();
        let mut stack: Vec<&AccessibleNode> = tree.iter().rev().collect();
        while let Some(node) = stack.pop() {
            if node.role == Role::Paragraph {
                found.push(node);
            }
            for child in node.children.iter().rev() {
                stack.push(child);
            }
        }
        found
    };
    assert_eq!(paragraphs.len(), 4, "one paragraph per <p> element");
    assert!(
        paragraphs[0]
            .text
            .contains("the quick brown fox jumps over the"),
        "paragraph content stays on the paragraph: {paragraphs:?}"
    );
    assert_eq!(paragraphs[1].text, "underline", "decorated paragraph text");
    assert_eq!(paragraphs[2].text, "overline");
    assert_eq!(paragraphs[3].text, "strike");
    assert!(
        main.text.is_empty(),
        "object children do not repeat in main"
    );

    let heading = find_role(&tree, Role::Heading { level: 1 }).ok_or("heading missing")?;
    assert_eq!(heading.name, "Inline text");
    assert_eq!(
        heading.text, "Inline text",
        "the heading owns its own text and does not repeat it in main"
    );

    let navigation = find_role(&tree, Role::Navigation).ok_or("navigation missing")?;
    assert_eq!(navigation.name, "Primary");
    let links: Vec<&AccessibleNode> = {
        let mut links = Vec::new();
        let mut stack: Vec<&AccessibleNode> = tree.iter().rev().collect();
        while let Some(node) = stack.pop() {
            if node.role == Role::Link {
                links.push(node);
            }
            for child in node.children.iter().rev() {
                stack.push(child);
            }
        }
        links
    };
    let names: Vec<&str> = links.iter().map(|link| link.name.as_str()).collect();
    assert_eq!(
        names,
        ["Documentation", "lazy dog"],
        "both links keep their name from content"
    );
    assert_eq!(links[0].id, navigation.children[0].id);

    // Decoration-only spans are generic, so they expose no object and invent
    // no name; their words stay in the landmark's text exactly once.
    let flattened = texts(&tree).join(" ");
    for word in ["underline", "overline", "strike"] {
        assert_eq!(
            occurrences(&flattened, word),
            1,
            "{word:?} must appear exactly once across {:?}",
            taxonomy(&tree)
        );
        assert!(
            !outline(&tree).iter().any(|(_, _, name)| name == word),
            "{word:?} must not become an accessible name"
        );
    }
    Ok(())
}

#[test]
fn image_alt_text_is_the_name_and_empty_alt_is_presentational() -> TestResult {
    // HTML-AAM `el-img-empty-alt`: an empty (or whitespace-only) `alt` makes
    // the image presentational; a missing `alt` keeps the image object.
    let cases = [
        (
            r#"<img src="a.png" alt="Aux Engine logo">"#,
            vec!["Aux Engine logo"],
        ),
        (r#"<img src="a.png" alt="">"#, Vec::new()),
        (r#"<img src="a.png" alt="  ">"#, Vec::new()),
        (r#"<img src="a.png">"#, vec![""]),
    ];
    for (markup, expected) in cases {
        let html = format!("<!doctype html><html><body>{markup}</body></html>");
        let document = parse(&html)?;
        let tree = accessibility_tree(&snapshot_of(&document)?);
        let images: Vec<String> = outline(&tree)
            .into_iter()
            .filter(|(_, role, _)| *role == "image")
            .map(|(_, _, name)| name)
            .collect();
        assert_eq!(images, expected, "markup {markup}");
    }

    let document = parse(ALT_TEXT)?;
    let tree = accessibility_tree(&snapshot_of(&document)?);
    assert_eq!(
        outline(&tree)
            .into_iter()
            .filter(|(_, role, _)| *role == "image")
            .map(|(_, _, name)| name)
            .collect::<Vec<String>>(),
        ["Aux Engine logo", ""],
        "the named image and the alt-less image are exposed; the empty-alt one is not"
    );
    // The document title is metadata, never an accessible name.
    assert!(
        !outline(&tree).iter().any(|(_, _, name)| name == "Alt text"),
        "head/title text must not reach the tree: {:?}",
        taxonomy(&tree)
    );
    Ok(())
}

#[test]
fn metadata_and_script_text_never_reach_text_or_names() -> TestResult {
    let html = "<!doctype html><html><head><title>Fixture title</title>\
                <style>h1 { color: red }</style></head>\
                <body><h1>Save<style>.x { color: blue }</style>\
                <script>var stolen = 1;</script></h1>\
                <p>Body<script>steal()</script> text</p></body></html>";
    let document = parse(html)?;
    let tree = accessibility_tree(&snapshot_of(&document)?);
    let heading = find_role(&tree, Role::Heading { level: 1 }).ok_or("heading missing")?;
    assert_eq!(
        heading.name, "Save",
        "stylesheet and script source must not join a name"
    );
    assert_eq!(heading.text, "Save");
    let root = tree.first().ok_or("document missing")?;
    assert_eq!(root.role, Role::Document);
    let paragraph = find_role(&tree, Role::Paragraph).ok_or("paragraph missing")?;
    assert_eq!(
        paragraph.text, "Body text",
        "head, style, script, and title text are not page text"
    );
    Ok(())
}

/// `(role, name)` pairs for assertion messages.
fn taxonomy(tree: &[AccessibleNode]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut stack: Vec<&AccessibleNode> = tree.iter().rev().collect();
    while let Some(node) = stack.pop() {
        out.push((node.role.name().to_owned(), node.name.clone()));
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
    out
}
