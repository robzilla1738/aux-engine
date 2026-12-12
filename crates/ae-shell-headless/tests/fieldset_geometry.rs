//! WHATWG HTML §15.3.12. Measure the same fieldset fragments that paint
//! the border gap, including anonymous content inside a flex fieldset.

use ae_shell_headless::render::{RenderOptions, render_html};

type Result = std::result::Result<(), Box<dyn std::error::Error>>;

const STYLE: &str = r"
<!doctype html><style>
body, fieldset, legend { margin:0; padding:0 }
fieldset { width:100px; padding:8px; border:4px solid black; position:relative }
legend { width:20px; height:20px }
div { width:20px; height:10px; background:green }
</style>";

#[test]
fn legend_uses_normal_block_margins_and_direction_for_layout_and_paint() -> Result {
    for (fieldset, legend, x) in [
        ("", "margin-left:auto;margin-right:auto", 52usize),
        ("", "margin-left:auto;margin-right:5px", 87),
        ("direction:rtl", "", 92),
        ("direction:rtl", "margin-right:3px", 89),
        ("", "justify-self:center", 52),
    ] {
        let page = render_html(
            &format!(
                r#"{STYLE}<fieldset style="{fieldset}"><legend id="title" style="{legend}"></legend><div></div></fieldset>
                <script>
                const box = document.getElementById('title');
                if (box.getBoundingClientRect().left !== {x}) throw 1;
                if (box.offsetLeft !== {x} - 4 || box.offsetWidth !== 20) throw 2;
                </script>"#
            ),
            &RenderOptions::new(124.0),
        )?;
        assert_eq!(page.diagnostics.script_errors, 0, "{fieldset} {legend}");
        let image = ae_codec::decode_png(&page.png)?;
        let pixel = |position: usize| {
            let index = (9 * 124 + position) * 4;
            &image.rgba()[index..index + 4]
        };
        assert_eq!(pixel(x - 1), [0, 0, 0, 255]);
        assert_eq!(pixel(x), [255, 255, 255, 255]);
        assert_eq!(pixel(x + 19), [255, 255, 255, 255]);
        assert_eq!(pixel(x + 20), [0, 0, 0, 255]);
    }
    Ok(())
}

#[test]
fn flex_fieldset_content_fills_definite_height_after_legend_spill() -> Result {
    let page = render_html(
        &format!(
            r#"{STYLE}
        <fieldset id="box" style="display:flex;height:90px;align-items:flex-end;justify-content:space-between">
            <div id="a"></div><legend id="title"></legend><div id="b"></div>
        </fieldset>
        <script>
        const el = id => document.getElementById(id);
        const rect = id => el(id).getBoundingClientRect();
        if (rect('box').height !== 114 || rect('title').top !== 0) throw 1;
        if (rect('a').left !== 12 || rect('b').left !== 92) throw 2;
        if (rect('a').top !== 92 || rect('b').top !== 92) throw 3;
        if (el('box').getClientRects().length !== 1) throw 4;
        el('a').style.height = '50%';
        if (rect('a').height !== 37 || rect('a').top !== 65) throw 5;
        el('title').style.display = 'none';
        if (rect('a').height !== 45 || rect('a').top !== 57) throw 6;
        el('title').style.display = 'block';
        el('box').style.height = '1px';
        if (rect('box').height !== 40 || rect('a').height !== 0) throw 7;
        </script>"#
        ),
        &RenderOptions::new(124.0),
    )?;
    assert_eq!(page.diagnostics.script_errors, 0);
    Ok(())
}

#[test]
fn distributed_flex_alignment_keeps_gaps_and_auto_margin_precedence() -> Result {
    let page = render_html(
        &format!(
            r#"{STYLE}
        <fieldset id="box" style="display:flex;gap:10px;justify-content:space-around">
            <div id="a"></div><div id="b"></div>
        </fieldset>
        <script>
        const el = id => document.getElementById(id);
        const left = id => el(id).getBoundingClientRect().left;
        if (left('a') !== 24.5 || left('b') !== 79.5) throw 1;
        el('box').style.justifyContent = 'space-evenly';
        if (Math.abs(left('a') - (12 + 50/3)) > 0.01) throw 2;
        el('a').style.marginLeft = 'auto';
        if (left('a') !== 62 || left('b') !== 92) throw 3;
        </script>"#
        ),
        &RenderOptions::new(124.0),
    )?;
    assert_eq!(page.diagnostics.script_errors, 0);
    Ok(())
}
