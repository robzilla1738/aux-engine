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

/// Spec: WHATWG HTML §15.4.1 and CSSOM View §6. A frame's document is measured
/// in the frame's own viewport, so it reports what the same content reports in
/// a box of that size.
#[test]
fn nested_document_metrics_use_the_frame_viewport() -> Result<(), Box<dyn std::error::Error>> {
    let content = format!(
        "<div id=s style='height:50px;overflow:auto;font-size:16px'>{}</div>\
         <div id=half style='width:50vw;height:50vh'></div>",
        "word ".repeat(200)
    );
    let measure =
        "[s.clientWidth, s.clientHeight, s.scrollHeight, (s.scrollTop = 1e9, s.scrollTop)]";
    let primary = render_html(
        &format!(
            "<!doctype html><body style='margin:0'><div style='width:100px'>{content}</div>\
             <script>console.log({measure}.join())</script>"
        ),
        &RenderOptions::new(400.0),
    )?;
    let framed = render_html(
        &format!(
            "<!doctype html><body style='margin:0'>\
             <iframe id=f style='border:5px solid;padding:3px;width:100px;height:80px' \
             srcdoc=\"<!doctype html><body style='margin:0'>{content}\"></iframe>\
             <script>var d = f.contentDocument, s = d.getElementById('s'), \
             h = d.getElementById('half');\
             console.log({measure}.join());\
             console.log(h.clientWidth + 'x' + h.clientHeight)</script>"
        ),
        &RenderOptions::new(400.0),
    )?;
    assert_eq!(primary.diagnostics.script_errors, 0);
    assert_eq!(framed.diagnostics.script_errors, 0);
    assert_eq!(
        framed.console_messages.first(),
        primary.console_messages.first()
    );
    assert!(
        primary
            .console_messages
            .first()
            .is_some_and(|line| line.contains("100,50,")),
        "{:?}",
        primary.console_messages
    );
    assert_eq!(
        framed.console_messages.get(1).map(String::as_str),
        Some("Log: 50x40")
    );
    Ok(())
}

fn count_green(png: &[u8]) -> Result<usize, Box<dyn std::error::Error>> {
    let decoded = ae_codec::decode_png(png)?;
    Ok(decoded
        .rgba()
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|&&pixel| pixel == [0, 128, 0, 255])
        .count())
}

/// Spec: CSS Overflow 3 §3 (the canvas is the viewport). A frame's picture is
/// its viewport however tall the nested document is, even in a full-page
/// capture of the containing page.
#[test]
fn a_huge_nested_document_paints_its_viewport_only() -> Result<(), Box<dyn std::error::Error>> {
    let page = render_html(
        "<!doctype html><body style='margin:0'>\
         <iframe style='width:20px;height:20px;border:none' \
         srcdoc=\"<!doctype html><style>html{height:10000000px;width:10000000px}</style>\
         <body style='margin:0;background:green'></body>\"></iframe>",
        &RenderOptions::new(30.0),
    )?;
    assert_eq!(count_green(&page.png)?, 400);
    Ok(())
}

/// A frame is scrolled by its own offset, never by the containing page's.
#[test]
fn scrolling_the_page_does_not_scroll_its_frames() -> Result<(), Box<dyn std::error::Error>> {
    let options = RenderOptions {
        scroll: Some((0, 10)),
        viewport_height: 30.0,
        ..RenderOptions::new(30.0)
    };
    let page = render_html(
        "<!doctype html><body style='margin:0'><div style='height:10px'></div>\
         <iframe style='display:block;width:20px;height:20px;border:none' \
         srcdoc=\"<!doctype html><body style='margin:0'>\
         <div style='height:10px;background:green'></div>\"></iframe>\
         <div style='height:100px'></div>",
        &options,
    )?;
    assert_eq!(count_green(&page.png)?, 200);
    Ok(())
}

/// Spec: CSSOM View §6. Rects follow element scrolling, a frame's root element
/// reports the frame's viewport, and a `body` whose overflow went to the
/// viewport does not scroll.
#[test]
fn scrolled_rects_and_frame_root_metrics_are_reported() -> Result<(), Box<dyn std::error::Error>> {
    let page = render_html(
        "<!doctype html><body style='margin:0'>\
         <div id=s style='width:100px;height:20px;overflow:auto'>\
         <div style='width:300px;height:20px'><span id=w style='display:inline-block;width:200px;height:10px'></span>\
         <span id=t style='display:inline-block;width:50px;height:10px'></span></div></div>\
         <iframe id=f style='border:0;width:120px;height:90px' \
         srcdoc=\"<!doctype html><body style='margin:0;overflow:hidden'><div style='width:500px;height:400px'></div>\"></iframe>\
         <script>\
         s.scrollLeft = 150;\
         const r = t.getBoundingClientRect();\
         const at = document.elementFromPoint(r.left + 1, r.top + 1);\
         console.log([r.left < 100, at === t].join());\
         const d = f.contentDocument;\
         d.body.scrollTop = 50;\
         console.log([d.documentElement.clientWidth, d.documentElement.clientHeight, d.body.scrollTop].join());\
         </script>",
        &RenderOptions::new(400.0),
    )?;
    assert_eq!(page.diagnostics.script_errors, 0);
    assert_eq!(page.console_messages, ["Log: true,true", "Log: 120,90,0"]);
    Ok(())
}
