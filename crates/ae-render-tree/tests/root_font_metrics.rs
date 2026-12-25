#![forbid(unsafe_code)]

//! Cascade font-size resolution of root-relative units against measured root
//! font metrics (CSS Values 4 §6.1.1).

use std::collections::HashMap;
use std::sync::Arc;

use ae_css::media::MediaEnvironment;
use ae_css::stylesheet::Stylesheet;
use ae_css::values::RootFontMetrics;
use ae_dom::{Document, DomError};
use ae_render_tree::{CascadeCache, RenderTree, ScopedBuildOptions};

type Setup = (
    Document,
    Vec<Arc<Stylesheet>>,
    MediaEnvironment,
    ae_base::NodeSlot,
);

fn setup() -> Result<Setup, DomError> {
    let sheets = vec![Stylesheet::parse(
        "html { font-size: 100px; } \
         div { font-size: 2rex; width: 3rcap; } \
         div.hot { color: rgb(1, 2, 3); }",
    )];
    let media = MediaEnvironment::default();
    let mut doc = Document::new()?;
    let root = doc.root();
    let html = doc.create_element("html")?;
    doc.append_child(root, html)?;
    let body = doc.create_element("body")?;
    doc.append_child(html, body)?;
    let div = doc.create_element("div")?;
    doc.append_child(body, div)?;
    doc.set_delta_recording(true);
    Ok((doc, sheets, media, div))
}

#[test]
fn cascade_font_size_uses_measured_root_metrics() -> Result<(), DomError> {
    let (doc, sheets, media, div) = setup()?;
    let empty = HashMap::new();
    let metrics = RootFontMetrics {
        x_height: Some(0.125),
        cap_height: Some(0.5),
        ch_advance: Some(0.75),
        ic_advance: Some(0.25),
    };
    let mut cache = CascadeCache::default();
    let map = RenderTree::build_scoped_reusing(
        &doc,
        &sheets,
        &empty,
        &media,
        ScopedBuildOptions {
            root_metrics: Some(metrics),
            ..ScopedBuildOptions::default()
        },
        &mut cache,
    )?;
    let size = map
        .style(div)
        .and_then(|style| style.font_size_px())
        .unwrap_or_default();
    assert!(
        (size - 25.0).abs() < 0.01,
        "2rex at 100px x-height 12.5% must be 25px, got {size}"
    );
    let style = map.style(div).ok_or(DomError::InvalidState)?;
    assert_eq!(style.root_metrics(), Some(metrics));
    assert_eq!(
        style.cssom_property_value("width", 100.0, (800.0, 600.0)),
        "150px",
        "CSSOM serialization of 3rcap uses measured cap height"
    );

    // Without measured metrics the fallback 0.5 x-height ratio applies.
    let mut fallback_cache = CascadeCache::default();
    let fallback = RenderTree::build_scoped_reusing(
        &doc,
        &sheets,
        &empty,
        &media,
        ScopedBuildOptions::default(),
        &mut fallback_cache,
    )?;
    let fallback_size = fallback
        .style(div)
        .and_then(|style| style.font_size_px())
        .unwrap_or_default();
    assert!(
        (fallback_size - 100.0).abs() < 0.01,
        "unmeasured fallback 2rex at 100px must be 100px, got {fallback_size}"
    );
    assert_eq!(
        fallback
            .style(div)
            .ok_or(DomError::InvalidState)?
            .cssom_property_value("width", 100.0, (800.0, 600.0)),
        "210px",
        "unmeasured fallback 3rcap at 100px must use the 0.7 ratio"
    );
    Ok(())
}

#[test]
fn incremental_update_rebuilds_when_root_metrics_change() -> Result<(), DomError> {
    let (mut doc, sheets, media, div) = setup()?;
    let empty = HashMap::new();
    let first = RootFontMetrics {
        x_height: Some(0.125),
        cap_height: Some(0.5),
        ch_advance: Some(0.75),
        ic_advance: Some(0.25),
    };
    let second = RootFontMetrics {
        x_height: Some(0.2),
        cap_height: Some(0.6),
        ch_advance: Some(0.8),
        ic_advance: Some(0.3),
    };
    let mut cache = CascadeCache::default();
    let mut map = RenderTree::build_scoped_reusing(
        &doc,
        &sheets,
        &empty,
        &media,
        ScopedBuildOptions {
            root_metrics: Some(first),
            ..ScopedBuildOptions::default()
        },
        &mut cache,
    )?;
    let _ = doc.take_deltas();
    doc.set_attribute(div, "class", "hot")?;
    let deltas = doc.take_deltas();
    let stats = RenderTree::update_scoped_from_deltas(
        &doc,
        &deltas,
        &mut map,
        &sheets,
        &empty,
        &media,
        ScopedBuildOptions {
            root_metrics: Some(first),
            ..ScopedBuildOptions::default()
        },
        &mut cache,
    )?;
    assert!(!stats.full_rebuild);
    assert_eq!(stats.restyled, 1);
    assert_eq!(
        map.style(div).and_then(|style| style.font_size_px()),
        Some(25.0)
    );

    doc.remove_attribute(div, "class")?;
    let deltas = doc.take_deltas();
    let stats = RenderTree::update_scoped_from_deltas(
        &doc,
        &deltas,
        &mut map,
        &sheets,
        &empty,
        &media,
        ScopedBuildOptions {
            root_metrics: Some(second),
            ..ScopedBuildOptions::default()
        },
        &mut cache,
    )?;
    assert!(
        stats.full_rebuild,
        "changed root metrics must not reuse styles computed with old metrics"
    );
    assert_eq!(
        map.style(div).and_then(|style| style.font_size_px()),
        Some(40.0)
    );
    assert_eq!(
        map.style(div).and_then(|style| style.root_metrics()),
        Some(second)
    );
    Ok(())
}
