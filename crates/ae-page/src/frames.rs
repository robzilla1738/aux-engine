//! Nested browsing context discovery, loading, intrinsics, and rasterization.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_dom::{Document, DomError};
use ae_layout::Fragment;
use ae_raster::LinearColor;
use ae_render_tree::StyleMap;
use ae_style::PropertyValue;

use crate::load::open_loader;
use crate::load::page_loader::SubdocumentLoad;
use crate::paint::rasterize_document_image;
use crate::render::{PageRenderCaches, PageView, RenderError, RenderOptions};
use crate::script::{prepare_document_loop, publish_window_named_elements};

const MAX_FRAME_DEPTH: usize = 8;
pub(crate) const FRAME_INTRINSIC_WIDTH: u32 = 300;
pub(crate) const FRAME_INTRINSIC_HEIGHT: u32 = 150;

#[derive(Clone)]
pub(crate) struct LoadedFrame {
    document_dir: Option<PathBuf>,
    document_url: Option<String>,
    document: ae_runtime::dom::DocumentRef,
    nested_frames: HashMap<NodeSlot, LoadedFrame>,
}
pub(crate) fn fire_frame_loads(
    event_loop: &mut ae_runtime::EventLoop,
    slots: Vec<NodeSlot>,
    errors: &mut Vec<String>,
) {
    for slot in slots {
        let connected = event_loop
            .window()
            .document()
            .is_some_and(|doc| doc.is_connected(slot).unwrap_or(false));
        if !connected {
            continue;
        }
        publish_window_named_elements(event_loop.window(), errors);
        if let Err(error) = event_loop.window().fire_element_load(slot) {
            errors.push(error.to_string());
        }
    }
}

/// Spec: WHATWG HTML §4.8.5 & §7.5.1 (`about:blank` / `about:srcdoc` built-in empty document).
pub(crate) fn is_about_blank_url(raw: &str) -> bool {
    let base = raw.split(['?', '#']).next().unwrap_or("").trim();
    base.eq_ignore_ascii_case("about:blank") || base.eq_ignore_ascii_case("about:srcdoc")
}

/// Extracts one nested-frame candidate (`(source_key, optional_inline_html)`)
/// for an HTML `<iframe>` or `<object>` element (WHATWG HTML §4.8.5 & §7.5.1).
fn nested_frame_candidate(
    document: &Document,
    slot: NodeSlot,
) -> Result<Option<(String, Option<String>)>, DomError> {
    match document.element_local_name(slot)? {
        "iframe" => {
            if let Some(source) = document
                .attribute(slot, "srcdoc")?
                .filter(|source| !source.is_empty())
            {
                return Ok(Some((format!("srcdoc\0{source}"), Some(source.to_owned()))));
            }
            if let Some(src) = document
                .attribute(slot, "src")?
                .map(str::trim)
                .filter(|source| !source.is_empty())
            {
                let inline = is_about_blank_url(src)
                    .then(|| "<!doctype html><html><head></head><body></body></html>".to_owned());
                return Ok(Some((src.to_owned(), inline)));
            }
            Ok(None)
        }
        "object" => Ok(document
            .attribute(slot, "data")?
            .map(str::trim)
            .filter(|source| !source.is_empty())
            .map(|source| (source.to_owned(), None))),
        _ => Ok(None),
    }
}

/// Discovers connected HTML `iframe[src]` and `object[data]` elements and attaches
/// their parsed child documents without reloading an unchanged source URL.
pub(crate) fn sync_nested_frames(
    window: &mut ae_runtime::WindowProxy,
    base: &RenderOptions,
    view: &Rc<PageView>,
    depth: usize,
) -> Result<Vec<NodeSlot>, RenderError> {
    if depth >= MAX_FRAME_DEPTH {
        return Ok(Vec::new());
    }
    let candidates = {
        let Some(document) = window.document() else {
            return Ok(Vec::new());
        };
        let mut list = Vec::new();
        document
            .visit_shadow_including_elements(|slot, _| {
                if document.element_namespace_uri(slot)? != Some("http://www.w3.org/1999/xhtml") {
                    return Ok(());
                }
                if let Some((source, inline)) = nested_frame_candidate(&document, slot)? {
                    list.push((slot, source, inline));
                }
                Ok(())
            })
            .map_err(RenderError::Html)?;
        list
    };
    let mut newly_loaded = Vec::new();
    for (slot, source, inline_html) in candidates {
        if window.has_nested_source(slot, &source) {
            continue;
        }
        let sub = if let Some(html) = inline_html {
            Some(SubdocumentLoad {
                html,
                document_dir: base.document_dir.clone(),
                document_url: base.document_url.clone(),
            })
        } else {
            view.opened
                .borrow()
                .as_page_ref()
                .and_then(|loader| loader.read_subdocument(&source))
        };
        let Some(sub) = sub else {
            continue;
        };
        let mut child_base = base.clone();
        child_base.document_dir.clone_from(&sub.document_dir);
        child_base.document_url.clone_from(&sub.document_url);
        let child_view = Rc::new(PageView::new(child_base.clone(), open_loader(&child_base)?));
        let (mut child_loop, _) =
            prepare_document_loop(&sub.html, &child_base, &child_view, depth + 1)?;
        let Some(child_doc) = child_loop.window().document_ref() else {
            continue;
        };
        let (_, loaded) = window
            .attach_nested_document(slot, &source, Rc::clone(&child_doc))
            .map_err(RenderError::Script)?;
        view.post_load
            .borrow_mut()
            .absorb_frame(frame_label(&source), &child_view.post_load.borrow());
        let nested_frames = child_view.frames.borrow().clone();
        view.frames.borrow_mut().insert(
            slot,
            LoadedFrame {
                document_dir: sub.document_dir,
                document_url: sub.document_url,
                document: child_doc,
                nested_frames,
            },
        );
        if loaded {
            newly_loaded.push(slot);
        }
    }
    Ok(newly_loaded)
}

/// Short name of a nested frame for reports; an inline document has no URL.
pub(crate) fn frame_label(source: &str) -> &str {
    if source.starts_with("srcdoc\0") {
        "srcdoc"
    } else {
        source
    }
}
pub(crate) fn insert_connected_frame_intrinsics(
    document: &Document,
    frames: &HashMap<NodeSlot, LoadedFrame>,
    intrinsic: &mut HashMap<NodeSlot, (u32, u32)>,
) {
    for &slot in frames.keys() {
        if document.is_connected(slot).unwrap_or(false) {
            intrinsic
                .entry(slot)
                .or_insert((FRAME_INTRINSIC_WIDTH, FRAME_INTRINSIC_HEIGHT));
        }
    }
}
fn collect_frame_viewports(
    root: &Fragment,
    styles: &StyleMap,
    frames: &HashMap<NodeSlot, LoadedFrame>,
    out: &mut Vec<(NodeSlot, f64, f64)>,
) {
    let mut stack = vec![root];
    while let Some(fragment) = stack.pop() {
        if let Some(slot) = fragment.node
            && frames.contains_key(&slot)
        {
            let pad = |prop: &str| match styles.style(slot).and_then(|s| s.get(prop)) {
                Some(PropertyValue::LengthPercentage(
                    ae_css::values::LengthPercentage::Length(val, unit),
                )) => unit.to_px_absolute(*val).unwrap_or(0.0).max(0.0),
                _ => 0.0,
            };
            let w = (fragment.rect.width
                - fragment.border.left
                - fragment.border.right
                - pad("padding-left")
                - pad("padding-right"))
            .max(0.0);
            let h = (fragment.rect.height
                - fragment.border.top
                - fragment.border.bottom
                - pad("padding-top")
                - pad("padding-bottom"))
            .max(0.0);
            out.push((slot, w, h));
        }
        for child in fragment.children.iter().rev() {
            stack.push(child);
        }
    }
}

pub(crate) fn rasterize_nested_frames(
    root: &Fragment,
    styles: &StyleMap,
    base: &RenderOptions,
    frames: &HashMap<NodeSlot, LoadedFrame>,
) -> Result<HashMap<NodeSlot, Arc<ae_raster::scene::Image>>, RenderError> {
    if frames.is_empty() {
        return Ok(HashMap::new());
    }
    let mut viewports = Vec::new();
    collect_frame_viewports(root, styles, frames, &mut viewports);
    let mut out = HashMap::new();
    for (slot, content_w, content_h) in viewports {
        if content_w < 1.0 || content_h < 1.0 {
            continue;
        }
        let Some(frame) = frames.get(&slot) else {
            continue;
        };
        let mut child_options = base.clone();
        child_options.viewport_width = content_w;
        child_options.viewport_height = content_h;
        child_options.canvas_covers_viewport = true;
        child_options.background = LinearColor::TRANSPARENT;
        child_options.document_dir.clone_from(&frame.document_dir);
        child_options.document_url.clone_from(&frame.document_url);
        let mut child_loader = open_loader(&child_options)?;
        let child_doc = frame
            .document
            .try_borrow()
            .map_err(|_| RenderError::Html(DomError::InvalidState))?;
        let mut child_caches = PageRenderCaches::default();
        let (image, _, _, _) = rasterize_document_image(
            &child_doc,
            &child_options,
            child_loader.as_page(),
            &frame.nested_frames,
            &mut child_caches,
        )?;
        out.insert(slot, Arc::new(image));
    }
    Ok(out)
}
