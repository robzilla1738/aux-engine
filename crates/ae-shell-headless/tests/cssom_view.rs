//! Live CSSOM §7.2 and CSSOM View §§5–7 use the renderer's page environment.
use ae_shell_headless::render::{RenderOptions, render_html};
use std::path::PathBuf;

#[test]
fn linked_styles_and_layout_stay_live_during_script() -> Result<(), Box<dyn std::error::Error>> {
    let mut options = RenderOptions::new(96.0);
    options.document_dir = Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/pages"));
    let page = render_html(
        r#"<!doctype html>
        <link rel="stylesheet" href="view.css">
        <body style="margin:0"><div id="wrapper"><div id="child"></div></div>
        <script>
        const wrapperStyle = getComputedStyle(wrapper);
        if (wrapperStyle.display !== 'contents' || wrapper.offsetHeight !== 0) throw 1;
        if (child.offsetHeight !== 23 || child.offsetWidth !== 48) throw 2;
        if (document.elementFromPoint(47, 22) !== child) throw 3;
        wrapper.style.display = 'none';
        if (wrapperStyle.display !== 'none' || child.offsetHeight !== 0) throw 4;
        wrapper.style.display = '';
        if (wrapperStyle.display !== 'contents' || child.getBoundingClientRect().width !== 48) throw 5;
        child.style.backgroundColor = 'green';
        </script>"#,
        &options,
    )?;
    assert_eq!(page.diagnostics.script_errors, 0);
    let reference = render_html(
        "<!doctype html><body style='margin:0'><div style='background:green;width:48px;height:23px'></div>",
        &options,
    )?;
    assert_eq!(page.png, reference.png);
    Ok(())
}

/// WHATWG HTML §15.3.12. A transparent legend cuts a real gap in the
/// border. In-flow content follows it regardless of the original DOM order.
#[test]
fn fieldset_uses_the_first_in_flow_legend_after_flattening()
-> Result<(), Box<dyn std::error::Error>> {
    let page = render_html(
        r#"<!doctype html><style>
        body, fieldset, legend {margin:0;padding:0}
        fieldset {border:2px solid black}
        legend {width:20px;height:10px}
        #main {height:6px;background:green}
        </style>
        <fieldset><div id="main"></div><legend style="display:none"></legend>
        <div style="display:contents"><legend id="title"></legend></div></fieldset>
        <script>
        if (document.getElementById('title').getBoundingClientRect().top !== 0) throw 1;
        if (document.getElementById('main').getBoundingClientRect().top !== 10) throw 2;
        </script>"#,
        &RenderOptions::new(96.0),
    )?;
    assert_eq!(page.diagnostics.script_errors, 0);
    let image = ae_codec::decode_png(&page.png)?;
    let pixel = |x: usize, y: usize| {
        let start = (y * 96 + x) * 4;
        &image.rgba()[start..start + 4]
    };
    assert_eq!(image.width(), 96);
    assert_eq!(image.height(), 18);
    assert_eq!(pixel(10, 4), [255, 255, 255, 255]);
    assert_eq!(pixel(30, 4), [0, 0, 0, 255]);
    assert_eq!(pixel(30, 10), [0, 128, 0, 255]);
    assert_eq!(pixel(10, 17), [0, 0, 0, 255]);
    Ok(())
}

#[test]
fn scroll_top_inside_an_iframe_document_changes_pixels() -> Result<(), Box<dyn std::error::Error>> {
    // CSSOM View §6.5: element scroll offsets apply in every live document,
    // not only the primary one. The iframe's scroller shows red at offset 0
    // and green after `scrollTop = 20`.
    let options = RenderOptions {
        viewport_height: 30.0,
        canvas_covers_viewport: true,
        ..RenderOptions::new(30.0)
    };
    let html = "<!doctype html><body style='margin:0'>\
        <iframe id='f' srcdoc=\"<!doctype html><body style='margin:0'>\
        <div id='scroller' style='width:20px;height:20px;overflow:hidden'>\
        <div style='width:20px;height:20px;background:red'></div>\
        <div style='width:20px;height:20px;background:green'></div>\
        </div>\" style='width:22px;height:22px;border:none'></iframe>\
        <script>\
        var s = f.contentWindow.document.getElementById('scroller');\
        s.scrollTop = 20;\
        if (s.scrollTop !== 20) throw 1;\
        </script>";
    let page = render_html(html, &options)?;
    assert_eq!(page.diagnostics.script_errors, 0);
    let rgba = ae_codec::decode_png(&page.png)?;
    let green = rgba
        .rgba()
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|&&p| p == [0, 128, 0, 255])
        .count();
    let red = rgba
        .rgba()
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|&&p| p == [255, 0, 0, 255])
        .count();
    assert_eq!(red, 0, "the scrolled-away red row must leave the viewport");
    assert_eq!(green, 400, "the green row must scroll into view");
    Ok(())
}

/// Spec: CSS Position 3 §3.5 and CSSOM View §5. A fixed box stays put under
/// document scroll, and the rest moves with it.
#[test]
fn element_from_point_sees_fixed_and_scrolled_boxes_where_they_paint()
-> Result<(), Box<dyn std::error::Error>> {
    let mut embed = ae_embed::Embed::empty()?;
    embed.load_html(
        r#"<!doctype html><body style="margin:0">
        <div id="bar" style="position:fixed;left:0;top:0;width:100px;height:20px"></div>
        <div style="height:100px"></div>
        <div id="low" style="width:100px;height:50px"></div>
        <div style="height:2000px"></div>"#,
    )?;
    embed.with_document_mut(|document| {
        document.set_scroll_offset(0, 80);
        Ok(())
    })?;
    assert_eq!(
        embed.eval_js(
            "[document.elementFromPoint(10, 10).id, document.elementFromPoint(10, 45).id].join()"
        )?,
        "bar,low"
    );
    Ok(())
}
