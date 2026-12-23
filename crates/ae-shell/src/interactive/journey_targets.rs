//! Finding a visible link or text input to aim a journey step at.
//!
//! No shipped path calls these yet, so they build for the tests that pin their
//! behaviour only.

use ae_base::NodeSlot;
use ae_dom::{Document, DomError};
use ae_paint::{HitTestScene, PaintPropertyTrees};
use ae_raster::Point;
use ae_render_tree::StyleMap;
use ae_runtime::dom::paint_scene;
use ae_shell_headless::render::{LiveRenderCache, RenderOptions, layout_live_document};
use ae_style::PropertyValue;

use super::InteractionError;
use super::geometry::{ClickNavigation, is_unsafe_journey_href, normalized_pathname, url_origin};

const TEXT_NODE: u16 = 3;

/// Returns `true` when `ancestor` is `candidate` or an inclusive flat-tree
/// ancestor of `candidate` (climbing across `ShadowRoot` boundaries via
/// `shadow_host`).
///
/// Spec: WHATWG DOM §4.2.2 (shadow-including / flat tree).
fn is_ancestor_or_self(
    document: &Document,
    ancestor: NodeSlot,
    mut candidate: NodeSlot,
) -> Result<bool, DomError> {
    for _ in 0..256 {
        if candidate == ancestor {
            return Ok(true);
        }
        if let Some(parent) = document.parent(candidate)? {
            candidate = parent;
        } else if let Some(host) = document.shadow_host(candidate)? {
            candidate = host;
        } else {
            return Ok(false);
        }
    }
    Ok(false)
}

/// Returns `true` for HTML tags whose text is never rendered to the user.
fn is_non_rendered_tag(document: &Document, slot: NodeSlot) -> bool {
    let Ok(1) = document.node_type(slot) else {
        return false;
    };
    let Ok(name) = document.element_local_name(slot) else {
        return false;
    };
    matches!(
        name.to_ascii_lowercase().as_str(),
        "head" | "title" | "script" | "style" | "noscript" | "template"
    )
}

/// Returns `true` when `slot` is non-rendered in the live cascade.
///
/// Spec: WHATWG HTML §15.3.1 & CSS Display 3 §2.6 — the `[hidden]` attribute
/// maps to a UA-origin `display: none` rule, which author `display` rules
/// (such as `.d-flex` / `.d-block` / custom elements) may override. Checking
/// computed `display: none` when styles are available skips truly hidden
/// subtrees while preserving rendered elements whose author CSS overrides
/// `[hidden]`.
fn is_non_rendered_in_layout(document: &Document, styles: &StyleMap, slot: NodeSlot) -> bool {
    if is_non_rendered_tag(document, slot) {
        return true;
    }
    let Ok(1) = document.node_type(slot) else {
        return false;
    };
    if let Some(style) = styles.style(slot) {
        if let Some(PropertyValue::Keyword(kw)) = style.get("display") {
            return kw.eq_ignore_ascii_case("none");
        }
        return false;
    }
    document.attribute(slot, "hidden").ok().flatten().is_some()
}

/// Collects visible text from `document`, skipping non-rendered subtrees
/// (`head`, `script`, `style`, `noscript`, `template`, `title`, and computed
/// `display: none` / `[hidden]` elements).
fn collect_visible_text(
    document: &Document,
    styles: Option<&StyleMap>,
) -> Result<String, DomError> {
    let mut out = String::new();
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        let skipped = match styles {
            Some(map) => is_non_rendered_in_layout(document, map, slot),
            None => {
                is_non_rendered_tag(document, slot)
                    || (document.node_type(slot).ok() == Some(1)
                        && document.attribute(slot, "hidden").ok().flatten().is_some())
            }
        };
        if skipped {
            continue;
        }
        if document.node_type(slot)? == TEXT_NODE {
            let trimmed = document.character_data(slot)?.trim();
            if !trimmed.is_empty() {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(trimmed);
            }
            continue;
        }
        push_children_reversed(document, slot, &mut stack)?;
    }
    Ok(out)
}

/// Whether an `<a>` element is marked as a paid/ad link (`rel="sponsored"`,
/// WHATWG HTML §4.6.7.15) or as pointing to the active page itself
/// (`aria-current="page"`, WAI-ARIA 1.2 §6.6).
fn is_non_navigational_journey_anchor(
    document: &Document,
    slot: NodeSlot,
) -> Result<bool, DomError> {
    if let Some(rel) = document.attribute(slot, "rel")?
        && rel
            .split_ascii_whitespace()
            .any(|token| token.eq_ignore_ascii_case("sponsored"))
    {
        return Ok(true);
    }
    if let Some(current) = document.attribute(slot, "aria-current")?
        && current.trim().eq_ignore_ascii_case("page")
    {
        return Ok(true);
    }
    Ok(false)
}

/// Whether an `<a>` element carries an active/current-page navigation class
/// (common in documentation sidebars such as mdBook, Sphinx, and Bootstrap where
/// a link like `title-page.html` aliases the current index URL). Such links are
/// deprioritized behind non-active distinct-path links rather than skipped outright.
fn is_active_navigation_anchor(document: &Document, slot: NodeSlot) -> Result<bool, DomError> {
    if let Some(classes) = document.attribute(slot, "class")?
        && classes.split_ascii_whitespace().any(|token| {
            token.eq_ignore_ascii_case("active")
                || token.eq_ignore_ascii_case("current")
                || token.eq_ignore_ascii_case("is-active")
        })
    {
        return Ok(true);
    }
    Ok(false)
}

/// The first visible same-origin (or allowed-origin) link against a hit-test
/// scene, preferring one that leads to another path.
#[allow(clippy::too_many_arguments)]
fn find_visible_same_origin_link_point_with_scene(
    scene: &HitTestScene,
    properties: &PaintPropertyTrees,
    styles: Option<&StyleMap>,
    document: &Document,
    frame_url: &str,
    viewport: (u32, u32),
    scroll: (i32, i32),
    scroll_baked: bool,
    allowed_origins: &[String],
) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
    let default_origin = url_origin(frame_url);
    let current_no_hash = frame_url.split('#').next().unwrap_or(frame_url);
    let current_path = normalized_pathname(frame_url);
    let vw = f64::from(viewport.0);
    let vh = f64::from(viewport.1);
    let (sx, sy) = if scroll_baked {
        (0.0, 0.0)
    } else {
        (f64::from(scroll.0), f64::from(scroll.1))
    };
    let mut fallback_distinct_path: Option<(f32, f32, String, String)> = None;
    let mut fallback_new_tab: Option<(f32, f32, String, String)> = None;
    let mut fallback_same_path: Option<(f32, f32, String, String)> = None;

    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if styles.map_or_else(
            || is_non_rendered_tag(document, slot),
            |map| is_non_rendered_in_layout(document, map, slot),
        ) {
            continue;
        }
        if document.node_type(slot)? == 1
            && document.element_local_name(slot)? == "a"
            && let Some(raw_href) = document.attribute(slot, "href")?
            && let Some(nav) = super::resolve_click_navigation(
                frame_url,
                raw_href,
                document.attribute(slot, "target")?,
            )
        {
            let opens_new_tab = matches!(nav, ClickNavigation::NewTab(_));
            let resolved = match nav {
                ClickNavigation::Load(url)
                | ClickNavigation::Fragment(url)
                | ClickNavigation::NewTab(url)
                | ClickNavigation::Post { url, .. } => url,
            };
            let target_no_hash = resolved.split('#').next().unwrap_or(&resolved);
            let target_lower = resolved.to_ascii_lowercase();
            let origin_ok = url_origin(&resolved).is_some_and(|origin| {
                if allowed_origins.is_empty() {
                    default_origin
                        .as_deref()
                        .is_some_and(|cur| cur.eq_ignore_ascii_case(&origin))
                } else {
                    allowed_origins
                        .iter()
                        .any(|allowed| allowed.eq_ignore_ascii_case(&origin))
                }
            });
            if origin_ok
                && target_no_hash != current_no_hash
                && !is_unsafe_journey_href(&target_lower)
                && !is_non_navigational_journey_anchor(document, slot)?
            {
                let text = document.text_content(slot).unwrap_or_default();
                let text_trimmed = text.split_whitespace().collect::<Vec<_>>().join(" ");
                let target_path = normalized_pathname(&resolved);
                let distinct_path = current_path.is_some() && target_path != current_path;
                if let Some((vx, vy)) = clickable_slot_point_with_scene(
                    scene,
                    properties,
                    document,
                    slot,
                    (vw, vh),
                    (sx, sy),
                )? {
                    let is_active_nav = is_active_navigation_anchor(document, slot)?;
                    if distinct_path && !text_trimmed.is_empty() && !is_active_nav && !opens_new_tab
                    {
                        return Ok(Some((vx, vy, resolved, text_trimmed)));
                    }
                    if distinct_path && !opens_new_tab && fallback_distinct_path.is_none() {
                        fallback_distinct_path = Some((vx, vy, resolved, text_trimmed));
                    } else if distinct_path && opens_new_tab && fallback_new_tab.is_none() {
                        fallback_new_tab = Some((vx, vy, resolved, text_trimmed));
                    } else if !distinct_path && fallback_same_path.is_none() {
                        fallback_same_path = Some((vx, vy, resolved, text_trimmed));
                    }
                }
            }
        }
        push_children_reversed(document, slot, &mut stack)?;
    }
    Ok(fallback_distinct_path
        .or(fallback_new_tab)
        .or(fallback_same_path))
}

/// The first visible text input against a hit-test scene.
#[allow(clippy::too_many_arguments)]
fn find_visible_text_input_point_with_scene(
    scene: &HitTestScene,
    properties: &PaintPropertyTrees,
    styles: Option<&StyleMap>,
    document: &Document,
    viewport: (u32, u32),
    scroll: (i32, i32),
    scroll_baked: bool,
) -> Result<Option<(f32, f32, String)>, InteractionError> {
    let vw = f64::from(viewport.0);
    let vh = f64::from(viewport.1);
    let (sx, sy) = if scroll_baked {
        (0.0, 0.0)
    } else {
        (f64::from(scroll.0), f64::from(scroll.1))
    };

    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if styles.map_or_else(
            || is_non_rendered_tag(document, slot),
            |map| is_non_rendered_in_layout(document, map, slot),
        ) {
            continue;
        }
        if document.node_type(slot)? == 1 && document.attribute(slot, "disabled")?.is_none() {
            let name = document.element_local_name(slot)?;
            let is_text_input = name == "textarea"
                || (name == "input"
                    && matches!(
                        document
                            .attribute(slot, "type")?
                            .map_or("text", |t| t)
                            .to_ascii_lowercase()
                            .as_str(),
                        "" | "text" | "search" | "url" | "email" | "tel"
                    ));
            if is_text_input
                && let Some((vx, vy)) = clickable_slot_point_with_scene(
                    scene,
                    properties,
                    document,
                    slot,
                    (vw, vh),
                    (sx, sy),
                )?
            {
                let label = document
                    .attribute(slot, "id")?
                    .or(document.attribute(slot, "name")?)
                    .unwrap_or(name)
                    .to_owned();
                return Ok(Some((vx, vy, label)));
            }
        }
        push_children_reversed(document, slot, &mut stack)?;
    }
    Ok(None)
}

fn clickable_slot_point_with_scene(
    scene: &HitTestScene,
    properties: &PaintPropertyTrees,
    document: &Document,
    slot: NodeSlot,
    viewport: (f64, f64),
    scroll: (f64, f64),
) -> Result<Option<(f32, f32)>, InteractionError> {
    let (vw, vh) = viewport;
    let (sx, sy) = scroll;
    let mut rects = scene
        .visual_rects_of_with(slot, properties)
        .map_err(|err| InteractionError::Render(err.to_string()))?;
    if !rects
        .iter()
        .any(|r| (r.x1 - r.x0) >= 2.0 && (r.y1 - r.y0) >= 2.0)
    {
        for region in &scene.regions {
            if region.visibility_hidden || region.pointer_events_none {
                continue;
            }
            if is_ancestor_or_self(document, slot, region.dom_node)?
                && let Some(r) = ae_paint::region_visual_rect(region, properties)
                    .map_err(|err| InteractionError::Render(err.to_string()))?
                && (r.x1 - r.x0) >= 2.0
                && (r.y1 - r.y0) >= 2.0
            {
                rects.push(r);
            }
        }
    }
    for rect in rects {
        let left = f64::from(rect.x0).max(sx + 2.0);
        let top = f64::from(rect.y0).max(sy + 2.0);
        let right = f64::from(rect.x1).min(sx + vw - 2.0);
        let bottom = f64::from(rect.y1).min(sy + vh - 2.0);
        let vis_w = right - left;
        let vis_h = bottom - top;
        if vis_w < 2.0 || vis_h < 2.0 {
            continue;
        }
        let probes = [
            (left + vis_w * 0.5, top + vis_h * 0.5),
            (left + vis_w * 0.25, top + vis_h * 0.5),
            (left + vis_w * 0.75, top + vis_h * 0.5),
            (left + vis_w * 0.5, top + vis_h * 0.25),
            (left + vis_w * 0.5, top + vis_h * 0.75),
            (
                left + 4.0_f64.min(vis_w * 0.5),
                top + 4.0_f64.min(vis_h * 0.5),
            ),
        ];
        for (cx, cy) in probes {
            #[allow(clippy::cast_possible_truncation)]
            let point = Point {
                x: cx as f32,
                y: cy as f32,
            };
            let hit = scene
                .hit_test_point_with(point, properties)
                .map_err(|err| InteractionError::Render(err.to_string()))?;
            if let Some(hit) = hit
                && is_ancestor_or_self(document, slot, hit.dom_node)?
            {
                #[allow(clippy::cast_possible_truncation)]
                return Ok(Some(((cx - sx) as f32, (cy - sy) as f32)));
            }
        }
    }
    Ok(None)
}

/// Pushes the flat-tree children of `slot` onto `stack` in reverse order so
/// DFS visits them in rendered document order (including attached Shadow DOM
/// subtrees and `<slot>` projections).
///
/// Spec: WHATWG DOM §4.2.2 (flat tree / slot assignment).
fn push_children_reversed(
    document: &Document,
    slot: NodeSlot,
    stack: &mut Vec<NodeSlot>,
) -> Result<(), DomError> {
    if document.node_type(slot)? == 1 {
        if let Some(shadow) = document.shadow_root_for_rendering(slot)? {
            stack.push(shadow);
            return Ok(());
        }
        if document.element_local_name(slot)? == "slot" {
            let assigned = document.slot_assigned_nodes(slot, false)?;
            if !assigned.is_empty() {
                for node in assigned.into_iter().rev() {
                    stack.push(node);
                }
                return Ok(());
            }
        }
    }
    let mut child = document.first_child(slot)?;
    let mut children = Vec::new();
    while let Some(node) = child {
        children.push(node);
        child = document.next_sibling(node)?;
    }
    for node in children.into_iter().rev() {
        stack.push(node);
    }
    Ok(())
}

/// The first visible link matching `query` against a hit-test scene.
#[allow(clippy::too_many_arguments)]
fn find_visible_link_point_with_scene(
    scene: &HitTestScene,
    properties: &PaintPropertyTrees,
    styles: Option<&StyleMap>,
    document: &Document,
    frame_url: &str,
    viewport: (u32, u32),
    scroll: (i32, i32),
    scroll_baked: bool,
    query: &str,
) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
    let needle = query.trim().to_ascii_lowercase();
    let vw = f64::from(viewport.0);
    let vh = f64::from(viewport.1);
    let (sx, sy) = if scroll_baked {
        (0.0, 0.0)
    } else {
        (f64::from(scroll.0), f64::from(scroll.1))
    };

    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if styles.map_or_else(
            || is_non_rendered_tag(document, slot),
            |map| is_non_rendered_in_layout(document, map, slot),
        ) {
            continue;
        }
        if document.node_type(slot)? == 1
            && document.element_local_name(slot)? == "a"
            && let Some(raw_href) = document.attribute(slot, "href")?
            && let Some(nav) = super::resolve_click_navigation(frame_url, raw_href, None)
        {
            let resolved = match nav {
                ClickNavigation::Load(url)
                | ClickNavigation::Fragment(url)
                | ClickNavigation::NewTab(url)
                | ClickNavigation::Post { url, .. } => url,
            };
            let text = document.text_content(slot).unwrap_or_default();
            let text_trimmed = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let matches = needle.is_empty()
                || text_trimmed.to_ascii_lowercase().contains(&needle)
                || resolved.to_ascii_lowercase().contains(&needle);
            if matches
                && let Some((vx, vy)) = clickable_slot_point_with_scene(
                    scene,
                    properties,
                    document,
                    slot,
                    (vw, vh),
                    (sx, sy),
                )?
            {
                return Ok(Some((vx, vy, resolved, text_trimmed)));
            }
        }
        push_children_reversed(document, slot, &mut stack)?;
    }
    Ok(None)
}

/// A document laid out and hit-tested the way the live paths do it.
struct Laid {
    styles: StyleMap,
    hit_test: HitTestScene,
}

fn lay_out(
    document: &Document,
    width: f64,
    height: f64,
) -> Result<Laid, Box<dyn std::error::Error>> {
    let mut options = RenderOptions::new(width);
    options.viewport_height = height;
    options.system_fonts = false;
    let (styles, root) = layout_live_document(document, &options, &mut LiveRenderCache::default())?;
    let hit_test = paint_scene::hit_test_scene(document, &styles, &root)?;
    Ok(Laid { styles, hit_test })
}

fn hit(laid: &Laid, x: f32, y: f32) -> Result<Option<NodeSlot>, Box<dyn std::error::Error>> {
    let region = laid.hit_test.hit_test_point(Point { x, y })?;
    Ok(region.map(|region| region.dom_node))
}

fn link_point(
    laid: &Laid,
    document: &Document,
    frame_url: &str,
    viewport: (u32, u32),
    query: &str,
) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
    find_visible_link_point_with_scene(
        &laid.hit_test,
        &laid.hit_test.properties,
        Some(&laid.styles),
        document,
        frame_url,
        viewport,
        (0, 0),
        false,
        query,
    )
}

fn same_origin_link_point(
    laid: &Laid,
    document: &Document,
    frame_url: &str,
    viewport: (u32, u32),
) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
    find_visible_same_origin_link_point_with_scene(
        &laid.hit_test,
        &laid.hit_test.properties,
        Some(&laid.styles),
        document,
        frame_url,
        viewport,
        (0, 0),
        false,
        &[],
    )
}

#[test]
fn find_visible_link_tracks_transform_and_skips_overflow_clipped_link()
-> Result<(), Box<dyn std::error::Error>> {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0; }
        #clipbox { width: 120px; height: 30px; overflow: hidden; }
        .spacer { height: 60px; }
        #hidden-link { display: block; width: 100px; height: 24px; }
        #shifted-link {
            display: block;
            position: absolute;
            left: 10px;
            top: 40px;
            width: 80px;
            height: 24px;
            transform: translate(110px, 30px);
        }
    </style></head><body>
        <div id="clipbox">
            <div class="spacer"></div>
            <a id="hidden-link" href="/clipped">Clipped</a>
        </div>
        <a id="shifted-link" href="/moved">Moved</a>
    </body></html>"#;

    let mut doc = Document::new()?;
    doc.set_document_html(html)?;
    let laid = lay_out(&doc, 320.0, 200.0)?;

    // Clipped link lies outside `#clipbox` height=30px and must NOT be clickable.
    let clipped = link_point(&laid, &doc, "https://example.test/", (320, 200), "clipped")?;
    assert!(clipped.is_none(), "clipped link should not be reported");

    // Transformed link moves from (10,40)..(90,64) to (120,70)..(200,94).
    let (vx, vy, href, _) = link_point(&laid, &doc, "https://example.test/", (320, 200), "moved")?
        .ok_or("transformed link not found")?;
    assert_eq!(href, "https://example.test/moved");
    assert!(
        (120.0..=200.0).contains(&vx) && (70.0..=94.0).contains(&vy),
        "expected transformed click point in [120,200]x[70,94], got ({vx}, {vy})"
    );
    Ok(())
}

#[test]
fn shadow_dom_text_input_link_and_visible_text_are_discoverable_and_clickable()
-> Result<(), Box<dyn std::error::Error>> {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0; }
        #host { display: block; width: 320px; }
    </style></head><body>
        <div id="host">
            <template shadowrootmode="open">
                <style>
                    input { display: block; width: 200px; height: 28px; }
                    a { display: block; width: 180px; height: 24px; }
                </style>
                <input id="shadow-search" type="search" placeholder="Search">
                <a id="shadow-link" href="/watch?v=1">Watch Video</a>
                <slot></slot>
            </template>
            <p>Slotted Light Text</p>
        </div>
    </body></html>"#;

    let mut doc = Document::new()?;
    doc.set_document_html(html)?;
    let laid = lay_out(&doc, 360.0, 240.0)?;

    let visible = collect_visible_text(&doc, Some(&laid.styles))?;
    assert!(
        visible.contains("Watch Video") && visible.contains("Slotted Light Text"),
        "flat-tree visible text missing shadow/slotted content: {visible:?}"
    );

    let (ix, iy, label) = find_visible_text_input_point_with_scene(
        &laid.hit_test,
        &laid.hit_test.properties,
        Some(&laid.styles),
        &doc,
        (360, 240),
        (0, 0),
        false,
    )?
    .ok_or("shadow DOM <input> not found")?;
    assert_eq!(label, "shadow-search");
    let hit_input = hit(&laid, ix, iy)?.ok_or("hit-test missed shadow DOM <input>")?;
    assert_eq!(doc.element_local_name(hit_input)?, "input");

    let (lx, ly, href, link_text) =
        same_origin_link_point(&laid, &doc, "https://example.test/", (360, 240))?
            .ok_or("shadow DOM <a> not found")?;
    assert_eq!(href, "https://example.test/watch?v=1");
    assert_eq!(link_text, "Watch Video");
    let hit_link = hit(&laid, lx, ly)?.ok_or("hit-test missed shadow DOM <a>")?;
    assert_eq!(doc.element_local_name(hit_link)?, "a");
    Ok(())
}

#[test]
fn same_origin_link_skips_account_login_and_edit_utility_urls()
-> Result<(), Box<dyn std::error::Error>> {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0; }
        a { display: block; width: 200px; height: 24px; }
    </style></head><body>
        <a href="/w/index.php?title=Special:CreateAccount&amp;returnto=Web_browser">Create account</a>
        <a href="/w/index.php?title=Special:UserLogin&amp;returnto=Web_browser">Log in</a>
        <a href="/w/index.php?title=Web_browser&amp;action=edit">Edit</a>
        <a href="/wiki/World_Wide_Web">World Wide Web</a>
    </body></html>"#;

    let mut doc = Document::new()?;
    doc.set_document_html(html)?;
    let laid = lay_out(&doc, 360.0, 240.0)?;
    let (_, _, href, label) = same_origin_link_point(
        &laid,
        &doc,
        "https://en.example.test/wiki/Web_browser",
        (360, 240),
    )?
    .ok_or("content link not found")?;
    assert_eq!(href, "https://en.example.test/wiki/World_Wide_Web");
    assert_eq!(label, "World Wide Web");
    Ok(())
}

#[test]
fn same_origin_link_skips_binary_and_pdf_downloads() -> Result<(), Box<dyn std::error::Error>> {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0; }
        a { display: block; width: 200px; height: 24px; }
    </style></head><body>
        <a href="/reports/annual.pdf">Annual Report PDF</a>
        <a href="/reports/letter.pdf?v=2">Letter PDF</a>
        <a href="/files/archive.tar.gz">Archive</a>
        <a href="/docs/pdf-viewer">PDF Viewer Guide</a>
    </body></html>"#;

    let mut doc = Document::new()?;
    doc.set_document_html(html)?;
    let laid = lay_out(&doc, 360.0, 240.0)?;
    let (_, _, href, label) =
        same_origin_link_point(&laid, &doc, "https://example.test/", (360, 240))?
            .ok_or("HTML content link not found")?;
    assert_eq!(href, "https://example.test/docs/pdf-viewer");
    assert_eq!(label, "PDF Viewer Guide");
    Ok(())
}

#[test]
fn same_origin_link_skips_sponsored_ad_clicks_and_aria_current_page()
-> Result<(), Box<dyn std::error::Error>> {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0; }
        a { display: block; width: 200px; height: 24px; }
    </style></head><body>
        <a href="/pong/click?code=abc123">Sponsor Banner</a>
        <a href="/partner-offer" rel="noopener sponsored">Sponsored Offer</a>
        <a href="/book/title-page.html" aria-current="page">Title Page</a>
        <a href="/book/intro.html" class="active">Active Chapter</a>
        <a href="/en-US/advertising" target="_blank">Ad Info</a>
        <a href="/docs/css">CSS Reference</a>
    </body></html>"#;

    let mut doc = Document::new()?;
    doc.set_document_html(html)?;
    let laid = lay_out(&doc, 360.0, 240.0)?;
    let (_, _, href, label) =
        same_origin_link_point(&laid, &doc, "https://example.test/book/", (360, 240))?
            .ok_or("real navigation link not found")?;
    assert_eq!(href, "https://example.test/docs/css");
    assert_eq!(label, "CSS Reference");
    Ok(())
}
