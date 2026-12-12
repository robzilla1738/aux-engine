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
