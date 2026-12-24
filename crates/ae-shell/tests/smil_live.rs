//! Live shell viewport SMIL advancement and hit testing.

use ae_dom::Document;
use ae_raster::Point;
use ae_shell::ViewportRenderer;
use ae_shell_headless::render::RenderOptions;

#[test]
fn live_smil_root_transform_advances_between_frames() -> Result<(), String> {
    let mut doc = Document::new().map_err(|err| err.to_string())?;
    doc.set_document_html(
        r#"<!doctype html><style>body{margin:0}svg{display:block}</style><body>
        <svg width="20" height="10"><animateTransform attributeName="transform" type="translate"
        begin="0s" dur="100ms" from="0 0" to="20 0"/>
        <rect width="10" height="10" fill="green"/></svg></body>"#,
    )
    .map_err(|err| err.to_string())?;
    doc.set_transition_time_ms(0.0);
    let options = RenderOptions::new(80.0);
    let mut renderer = ViewportRenderer::new();
    let first = renderer.render_document_view(&doc, &options)?;
    assert!(
        first.has_active_animations,
        "a running SMIL animation marks the live frame active"
    );
    doc.set_transition_time_ms(50.0);
    let second = renderer.render_document_view(&doc, &options)?;
    assert!(
        first.image.pixels != second.image.pixels,
        "live shell frame must advance a running SMIL root transform"
    );
    Ok(())
}

#[test]
fn live_smil_root_transform_hit_test_moves_between_frames() -> Result<(), String> {
    let mut doc = Document::new().map_err(|err| err.to_string())?;
    doc.set_document_html(
        r#"<!doctype html><style>body{margin:0}svg{display:block}</style><body>
        <svg id="s" width="20" height="10"><animateTransform attributeName="transform" type="translate"
        begin="0s" dur="100ms" from="0 0" to="40 0"/>
        <rect id="r" width="10" height="10" fill="green"/></svg></body>"#,
    )
    .map_err(|err| err.to_string())?;
    let svg = doc
        .get_element_by_id("s")
        .map_err(|err| err.to_string())?
        .ok_or_else(|| "missing svg".to_owned())?;
    let rect = doc
        .get_element_by_id("r")
        .map_err(|err| err.to_string())?
        .ok_or_else(|| "missing rect".to_owned())?;
    let options = RenderOptions::new(80.0);
    let mut renderer = ViewportRenderer::new();
    doc.set_transition_time_ms(0.0);
    let _ = renderer.render_document_view(&doc, &options)?;
    doc.set_transition_time_ms(50.0);
    let _ = renderer.render_document_view(&doc, &options)?;
    let (scene, _, _) = renderer
        .cached_hit_test_scene()
        .ok_or_else(|| "no hit test scene".to_owned())?;
    let props = renderer
        .live_hit_test_properties()
        .ok_or_else(|| "no hit properties".to_owned())?;
    let moved = scene
        .hit_test_point_with(Point { x: 25.0, y: 5.0 }, props)
        .map_err(|err| err.to_string())?
        .map(|hit| hit.dom_node);
    let old = scene
        .hit_test_point_with(Point { x: 5.0, y: 5.0 }, props)
        .map_err(|err| err.to_string())?
        .map(|hit| hit.dom_node);
    assert!(
        moved == Some(svg) || moved == Some(rect),
        "advanced root transform must move the hit-test target, got {moved:?}"
    );
    assert!(
        old != Some(svg) && old != Some(rect),
        "hit testing must update when the SMIL transform advances, got {old:?}"
    );
    Ok(())
}

#[test]
fn live_smil_text_fill_advances_between_frames() -> Result<(), String> {
    let mut doc = Document::new().map_err(|err| err.to_string())?;
    doc.set_document_html(
        r##"<!doctype html><style>body{margin:0}svg{display:block}</style><body>
        <svg width="40" height="20"><text x="2" y="16" font-size="14" fill="#ff0000">H
        <animate attributeName="fill" begin="0s" dur="100ms"
        from="#ff0000" to="#00ff00"/></text></svg></body>"##,
    )
    .map_err(|err| err.to_string())?;
    let options = RenderOptions::new(80.0);
    let mut renderer = ViewportRenderer::new();
    doc.set_transition_time_ms(0.0);
    let first = renderer.render_document_view(&doc, &options)?;
    doc.set_transition_time_ms(75.0);
    let second = renderer.render_document_view(&doc, &options)?;
    let excess = |frame: &ae_raster::Image, red: bool| -> i32 {
        frame
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| {
                let r = i32::from(px[0]);
                let g = i32::from(px[1]);
                if red { r - g } else { g - r }
            })
            .max()
            .unwrap_or(0)
    };
    assert!(
        excess(&first.image, true) > 120,
        "initial text fill must be red, got excess {}",
        excess(&first.image, true)
    );
    assert!(
        excess(&second.image, false) > 80,
        "animated text fill must advance toward green, got excess {}",
        excess(&second.image, false)
    );
    assert!(
        first.image.pixels != second.image.pixels,
        "live shell frame must advance a running SMIL text animation"
    );
    Ok(())
}

#[test]
fn live_smil_root_transform_is_hit_testable_at_new_position() -> Result<(), String> {
    let mut doc = Document::new().map_err(|err| err.to_string())?;
    doc.set_document_html(
        r#"<!doctype html><style>body{margin:0}svg{display:block}</style><body>
        <svg id="s" width="20" height="10"><animateTransform attributeName="transform" type="translate"
        begin="-1s" dur="1s" from="0 0" to="30 0" fill="freeze"/>
        <rect id="r" width="10" height="10" fill="green"/></svg></body>"#,
    )
    .map_err(|err| err.to_string())?;
    let svg = doc
        .get_element_by_id("s")
        .map_err(|err| err.to_string())?
        .ok_or_else(|| "missing svg".to_owned())?;
    let rect = doc
        .get_element_by_id("r")
        .map_err(|err| err.to_string())?
        .ok_or_else(|| "missing rect".to_owned())?;
    doc.set_transition_time_ms(0.0);
    let options = RenderOptions::new(80.0);
    let mut renderer = ViewportRenderer::new();
    let _ = renderer.render_document_view(&doc, &options)?;
    let (scene, _, _) = renderer
        .cached_hit_test_scene()
        .ok_or_else(|| "no hit test scene".to_owned())?;
    let props = renderer
        .live_hit_test_properties()
        .ok_or_else(|| "no hit properties".to_owned())?;
    let moved = scene
        .hit_test_point_with(Point { x: 35.0, y: 5.0 }, props)
        .map_err(|err| err.to_string())?;
    let old = scene
        .hit_test_point_with(Point { x: 5.0, y: 5.0 }, props)
        .map_err(|err| err.to_string())?;
    let moved_node = moved.map(|hit| hit.dom_node);
    let old_node = old.map(|hit| hit.dom_node);
    assert!(
        moved_node == Some(svg) || moved_node == Some(rect),
        "translated content must be hit at its painted position, got {moved_node:?}"
    );
    assert!(
        old_node != Some(svg) && old_node != Some(rect),
        "original position must no longer hit the translated svg/rect, got {old_node:?}"
    );
    Ok(())
}

#[test]
fn live_smil_root_size_animation_advances_between_frames() -> Result<(), String> {
    let mut doc = Document::new().map_err(|err| err.to_string())?;
    doc.set_document_html(
        r#"<!doctype html><style>body{margin:0}svg{display:block}</style><body>
        <svg width="20" height="10"><animate attributeName="width" begin="0s" dur="100ms"
        from="20" to="40"/><rect width="100%" height="10" fill="green"/></svg></body>"#,
    )
    .map_err(|err| err.to_string())?;
    doc.set_transition_time_ms(0.0);
    let options = RenderOptions::new(80.0);
    let mut renderer = ViewportRenderer::new();
    let _ = renderer.render_document_view(&doc, &options)?;
    doc.set_transition_time_ms(50.0);
    let frame = renderer.render_document_view(&doc, &options)?;
    let pixel = |x: u32| {
        let index = usize::try_from((5 * frame.image.width + x) * 4).unwrap_or(0);
        [
            frame.image.pixels[index],
            frame.image.pixels[index + 1],
            frame.image.pixels[index + 2],
        ]
    };
    assert_eq!(
        pixel(25),
        [0, 128, 0],
        "half-way width 30 must paint at x=25"
    );
    assert_eq!(
        pixel(35),
        [255, 255, 255],
        "width 30 must not paint at x=35"
    );
    Ok(())
}

#[test]
fn live_smil_root_size_animation_changes_the_box() -> Result<(), String> {
    let mut doc = Document::new().map_err(|err| err.to_string())?;
    doc.set_document_html(
        r#"<!doctype html><style>body{margin:0}svg{display:block}</style><body>
        <svg width="20" height="10"><animate attributeName="width" begin="-1s" dur="1s"
        from="20" to="40" fill="freeze"/><rect width="100%" height="10" fill="green"/></svg></body>"#,
    )
    .map_err(|err| err.to_string())?;
    doc.set_transition_time_ms(0.0);
    let options = RenderOptions::new(80.0);
    let mut renderer = ViewportRenderer::new();
    let frame = renderer.render_document_view(&doc, &options)?;
    let at = |x: u32| {
        frame.image.pixels[usize::try_from((5 * frame.image.width + x) * 4 + 1).unwrap_or(0)]
    };
    assert!(
        at(30) > 100,
        "animated width 40 must paint at x=30; pixel is {}",
        at(30)
    );
    Ok(())
}
