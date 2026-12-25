//! Live-page style resolution must exercise the incremental style updater and
//! fall back honestly when delta history is unavailable.

use ae_dom::Document;
use ae_page::render::{
    LiveRenderCache, RenderOptions, layout_live_document, resolve_live_document_styles,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn live_document_styles_update_incrementally_and_fallback_on_disabled_recording() -> TestResult {
    let mut doc = Document::new()?;
    doc.set_document_html(
        "<!doctype html><style>\
         .base { color: rgb(10, 20, 30); }\
         .changed { border-top-width: 4px; }\
         </style><body><div id='target' class='base'>text</div></body>",
    )?;
    let target = doc
        .get_element_by_id("target")?
        .ok_or("target element missing")?;
    doc.set_delta_recording(true);
    doc.set_transition_time_ms(0.0);

    let options = RenderOptions::new(400.0);
    let mut cache = LiveRenderCache::new();

    let cold = resolve_live_document_styles(&doc, &options, &mut cache)?;
    let cold_stats = cache
        .last_incremental_style_stats()
        .ok_or("cold style stats missing")?;
    assert!(cold_stats.full_rebuild, "cold build: {cold_stats:?}");
    assert_eq!(cold_stats.restyled, cold.style_nodes().count());
    let node_count = cold.style_nodes().count();

    // Inactive animation clocks still advance across live frames; without
    // active animations or transitions the incremental path stays valid.
    doc.set_transition_time_ms(500.0);
    doc.set_attribute(target, "class", "base changed")?;
    let updated = resolve_live_document_styles(&doc, &options, &mut cache)?;
    let stats = cache
        .last_incremental_style_stats()
        .ok_or("incremental style stats missing")?;
    assert!(
        !stats.full_rebuild,
        "live class mutation must use incremental updater: {stats:?}"
    );
    assert_eq!(
        stats.restyled, 1,
        "only the class target restyles: {stats:?}"
    );
    assert_eq!(
        stats.reused,
        node_count - 1,
        "unchanged elements keep their computed styles: {stats:?}"
    );
    let border = updated
        .style(target)
        .and_then(|style| style.get("border-top-width"))
        .map(|value| format!("{value:?}"))
        .unwrap_or_default();
    assert!(border.contains('4'), "changed class applies: {border}");

    let (laid_styles, root) = layout_live_document(&doc, &options, &mut cache)?;
    let layout_stats = cache
        .last_incremental_style_stats()
        .ok_or("layout style stats missing")?;
    assert!(
        !layout_stats.full_rebuild,
        "unchanged layout reuses style map: {layout_stats:?}"
    );
    assert_eq!(layout_stats.restyled, 0);
    assert!(laid_styles.style(target).is_some());
    assert!(root.rect.height > 0.0);

    // Turning recording off loses the delta window; the next resolve must
    // rebuild fully and still observe the live attribute change.
    doc.set_delta_recording(false);
    doc.set_attribute(target, "class", "base")?;
    let reverted = resolve_live_document_styles(&doc, &options, &mut cache)?;
    let fallback = cache
        .last_incremental_style_stats()
        .ok_or("fallback style stats missing")?;
    assert!(
        fallback.full_rebuild,
        "disabled recording must report a full rebuild: {fallback:?}"
    );
    assert!(reverted.style(target).is_some());
    Ok(())
}

#[test]
fn live_document_with_transition_declarations_falls_back_to_full_rebuild() -> TestResult {
    let mut doc = Document::new()?;
    doc.set_document_html(
        "<!doctype html><style>\
         .box { color: rgb(1, 2, 3); }\
         .hot { transition: opacity 1s; color: rgb(4, 5, 6); }\
         </style><body><div id='target' class='box'>text</div></body>",
    )?;
    let target = doc
        .get_element_by_id("target")?
        .ok_or("target element missing")?;
    doc.set_delta_recording(true);
    let options = RenderOptions::new(400.0);
    let mut cache = LiveRenderCache::new();
    let _ = resolve_live_document_styles(&doc, &options, &mut cache)?;
    doc.set_attribute(target, "class", "box hot")?;
    let updated = resolve_live_document_styles(&doc, &options, &mut cache)?;
    let stats = cache
        .last_incremental_style_stats()
        .ok_or("fallback stats missing")?;
    assert!(
        stats.full_rebuild,
        "pages with transition declarations must not skip transition diffing: {stats:?}"
    );
    let color = updated
        .style(target)
        .and_then(|style| style.get("color"))
        .map(|value| format!("{value:?}"))
        .unwrap_or_default();
    assert!(
        color.contains('4') && color.contains('5') && color.contains('6'),
        "changed class color applies after full rebuild: {color}"
    );
    Ok(())
}
