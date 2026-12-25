//! End-to-end root font-metric measurement from authored @font-face faces.

use std::path::PathBuf;

use ae_dom::Document;
use ae_layout::Fragment;
use ae_page::render::{
    LiveRenderCache, RenderOptions, layout_live_document, resolve_live_document_styles,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn near(label: &str, actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 0.02,
        "{label}: {actual} != {expected}"
    );
}

fn find_fragment<'a>(fragment: &'a Fragment, slot: ae_base::NodeSlot) -> Option<&'a Fragment> {
    if fragment.node == Some(slot) {
        return Some(fragment);
    }
    fragment
        .children
        .iter()
        .find_map(|child| find_fragment(child, slot))
}

#[test]
fn root_relative_cascade_and_layout_use_measured_webfont_metrics() -> TestResult {
    let resources = PathBuf::from(env!("AUX_CORPORA_DIR")).join("wpt/css/css-values/resources");
    let mut doc = Document::new()?;
    doc.set_document_html(
        r#"<!doctype html><style>
        @font-face { font-family: "ExTest"; src: url("ExTest.woff") format("woff"); }
        @font-face { font-family: "ChTestShortZero"; src: url("ChTestShortZero.woff") format("woff"); }
        @font-face { font-family: "IcTestHalfWidth"; src: url("IcTestHalfWidth.woff2") format("woff2"); }
        html, body { margin: 0; padding: 0; }
        html {
          font-family: "ExTest", "ChTestShortZero", "IcTestHalfWidth";
          font-size: 100px;
        }
        #child {
          display: block;
          font-size: 2rex;
          width: 3rcap;
          height: 4rch;
          border-top: 5ric solid rgb(0, 0, 0);
          padding-top: 2rex;
        }
        </style><body><div id="child"></div></body>"#,
    )?;
    let child = doc.get_element_by_id("child")?.ok_or("child missing")?;
    let html = {
        let mut node = doc.first_child(doc.root())?;
        while let Some(slot) = node {
            if doc.node_type(slot)? == 1 {
                break;
            }
            node = doc.next_sibling(slot)?;
        }
        node.ok_or("document element missing")?
    };
    let mut options = RenderOptions::new(800.0);
    options.document_dir = Some(resources);
    let mut cache = LiveRenderCache::new();

    let styles = resolve_live_document_styles(&doc, &options, &mut cache)?;
    let metrics = styles
        .style(html)
        .and_then(|style| style.root_metrics())
        .ok_or("root metrics were not measured for the root style")?;
    near("rex ratio", metrics.x_height.unwrap_or_default(), 0.125);
    near("rcap ratio", metrics.cap_height.unwrap_or_default(), 0.5);
    near("rch ratio", metrics.ch_advance.unwrap_or_default(), 1.0);
    near("ric ratio", metrics.ic_advance.unwrap_or_default(), 0.5);
    let font_size = styles.style(child).and_then(|style| style.font_size_px());
    near("child font-size 2rex", font_size.unwrap_or_default(), 25.0);

    let (_styles, fragment) = layout_live_document(&doc, &options, &mut cache)?;
    let box_fragment = find_fragment(&fragment, child).ok_or("child box missing")?;
    near("child 3rcap width", box_fragment.rect.width, 150.0);
    near(
        "child 4rch height + 2rex padding + 5ric border",
        box_fragment.rect.height,
        675.0,
    );
    near("child 5ric border-top", box_fragment.border.top, 250.0);
    Ok(())
}

#[test]
fn paint_box_shadow_offset_uses_measured_root_metrics() -> TestResult {
    use ae_page::render::render_live_document_view;

    let resources = PathBuf::from(env!("AUX_CORPORA_DIR")).join("wpt/css/css-values/resources");
    let mut doc = Document::new()?;
    doc.set_document_html(
        r#"<!doctype html><style>
        @font-face { font-family: "ExTest"; src: url("ExTest.woff") format("woff"); }
        @font-face { font-family: "ChTestShortZero"; src: url("ChTestShortZero.woff") format("woff"); }
        html, body { margin: 0; padding: 0; }
        html { font-family: "ExTest", "ChTestShortZero"; font-size: 100px; }
        #box {
          width: 10px;
          height: 10px;
          background: rgb(0, 0, 255);
          box-shadow: 2rch 0 0 0 rgb(255, 0, 0);
        }
        </style><body><div id="box"></div></body>"#,
    )?;
    let mut options = RenderOptions::new(400.0);
    options.viewport_height = 100.0;
    options.document_dir = Some(resources);
    let frame = render_live_document_view(&doc, &options)?;
    let pixel = |x: usize, y: usize| -> [u8; 4] {
        let at = (y * frame.image.width as usize + x) * 4;
        [
            frame.image.pixels[at],
            frame.image.pixels[at + 1],
            frame.image.pixels[at + 2],
            frame.image.pixels[at + 3],
        ]
    };
    assert_eq!(pixel(5, 5), [0, 0, 255, 255], "blue box paints at origin");
    assert_eq!(
        pixel(205, 5),
        [255, 0, 0, 255],
        "2rch box-shadow offset must use measured ch advance (200px)"
    );
    assert_eq!(
        pixel(105, 5),
        [255, 255, 255, 255],
        "fallback 0.5 ch offset (100px) must not paint"
    );
    Ok(())
}
