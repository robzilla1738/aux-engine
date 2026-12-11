//! A canvas 2D fill is visible in the shipped headless renderer.
//!
//! The red square sits under the canvas. The script fills the bitmap with CSS
//! named green, `rgb(0, 128, 0)`, and the painter scales that bitmap to the
//! canvas border box.

use ae_codec::{Image, decode_png};
use ae_shell_headless::render::{RenderOptions, render_html};

#[test]
fn canvas_fill_paints_green_over_red() -> Result<(), Box<dyn std::error::Error>> {
    let html = "<!doctype html>\
        <style>html,body{margin:0;height:100px}</style>\
        <div style=\"position:absolute;top:0;left:0;width:100px;height:100px;\
            background:red\"></div>\
        <canvas id=\"c\" width=\"100\" height=\"100\" \
            style=\"position:absolute;top:0;left:0;width:100px;height:100px\"></canvas>\
        <script>\
        const c=document.getElementById('c');\
        const g=c.getContext('2d');\
        if (g !== c.getContext('2d')) throw new Error('identity');\
        if (c.getContext('webgl') !== null) throw new Error('webgl');\
        g.fillStyle='green';\
        g.fillRect(0,0,c.width,c.height);\
        </script>";
    let page = render_html(html, &RenderOptions::new(100.0))?;
    assert_eq!(page.diagnostics.scripts_executed, 1);
    assert_eq!(page.diagnostics.script_errors, 0);
    let image = decode_png(&page.png)?;
    let x = image.width() / 2;
    let y = image.height() / 2;
    let pixel = rgba_at(&image, x, y)?;
    assert_eq!(
        pixel,
        [0, 128, 0, 255],
        "center ({x},{y}) of {}x{} was {pixel:?}",
        image.width(),
        image.height()
    );
    Ok(())
}

#[test]
fn bare_canvas_id_fills_green() -> Result<(), Box<dyn std::error::Error>> {
    let html = "<!doctype html>\
        <style>html,body{margin:0}</style>\
        <div style=\"position:absolute;top:0;left:0;width:100px;height:100px;background:red\"></div>\
        <canvas id=\"canvas\" width=\"100\" height=\"100\" \
            style=\"position:absolute;top:0;left:0;width:100px;height:100px\"></canvas>\
        <script>\
        const g=canvas.getContext('2d');\
        g.fillStyle='green';\
        g.fillRect(0,0,canvas.width,canvas.height);\
        </script>";
    let page = render_html(html, &RenderOptions::new(100.0))?;
    let image = decode_png(&page.png)?;
    let pixel = rgba_at(&image, image.width() / 2, image.height() / 2)?;
    assert_eq!(
        (
            page.diagnostics.scripts_executed,
            page.diagnostics.script_errors,
            pixel
        ),
        (1, 0, [0, 128, 0, 255])
    );
    Ok(())
}

#[test]
fn relative_canvas_paints_above_an_earlier_absolute() -> Result<(), Box<dyn std::error::Error>> {
    let html = "<!doctype html>\
        <style>html,body{margin:0}</style>\
        <div style=\"position:absolute;top:0;left:0;width:80px;height:80px;background:red\"></div>\
        <canvas id=\"canvas\" width=\"80\" height=\"80\" \
            style=\"position:relative;width:80px;height:80px\"></canvas>\
        <script>\
        const g=canvas.getContext('2d');\
        g.fillStyle='#008000';\
        g.fillRect(0,0,canvas.width,canvas.height);\
        </script>";
    let page = render_html(html, &RenderOptions::new(80.0))?;
    assert_eq!(page.diagnostics.script_errors, 0);
    let image = decode_png(&page.png)?;
    let pixel = rgba_at(&image, 20, 20)?;
    assert_eq!(pixel, [0, 128, 0, 255], "center was {pixel:?}");
    Ok(())
}

#[test]
fn inline_span_background_covers_the_text() -> Result<(), Box<dyn std::error::Error>> {
    let html = "<!doctype html>\
        <style>html,body{margin:0} span{background-color:#ff0000;color:#ffffff;font-size:40px;line-height:1}</style>\
        <span>XXXX</span>";
    let page = render_html(html, &RenderOptions::new(200.0))?;
    let image = decode_png(&page.png)?;
    let pixel = rgba_at(&image, 1, 1)?;
    assert_eq!(pixel, [255, 0, 0, 255], "span background was {pixel:?}");
    Ok(())
}

#[test]
fn reversed_append_paints_the_last_child_on_top() -> Result<(), Box<dyn std::error::Error>> {
    let html = "<!doctype html>\
        <style>html,body{margin:0}\
        .box{position:relative;width:80px;height:80px}\
        .box>div{position:absolute;width:100%;height:100%}</style>\
        <script>\
        const host=document.createElement('div');\
        host.className='box';\
        const layers=['red','blue'].map(function(color){\
          const layer=document.createElement('div');\
          layer.style.backgroundColor=color;\
          return layer;\
        }).toReversed();\
        host.append(...layers);\
        document.body.append(host);\
        </script>";
    let page = render_html(html, &RenderOptions::new(80.0))?;
    assert_eq!(page.diagnostics.script_errors, 0);
    let image = decode_png(&page.png)?;
    let pixel = rgba_at(&image, 20, 20)?;
    assert_eq!(pixel, [255, 0, 0, 255], "top layer was {pixel:?}");
    Ok(())
}

#[test]
fn absolute_covers_a_later_static_box() -> Result<(), Box<dyn std::error::Error>> {
    let html = "<!doctype html>\
        <style>html,body{margin:0}</style>\
        <div style=\"position:absolute;top:0;left:0;width:80px;height:80px;background:red\"></div>\
        <div style=\"width:80px;height:80px;background:#008000\"></div>";
    let page = render_html(html, &RenderOptions::new(80.0))?;
    let image = decode_png(&page.png)?;
    let pixel = rgba_at(&image, 20, 20)?;
    assert_eq!(pixel, [255, 0, 0, 255], "center was {pixel:?}");
    Ok(())
}

fn rgba_at(image: &Image, x: u32, y: u32) -> Result<[u8; 4], String> {
    let width = usize::try_from(image.width()).map_err(|error| error.to_string())?;
    let px = usize::try_from(x).map_err(|error| error.to_string())?;
    let py = usize::try_from(y).map_err(|error| error.to_string())?;
    if px >= width || y >= image.height() {
        return Err(format!(
            "pixel {x},{y} is outside {}x{}",
            image.width(),
            image.height()
        ));
    }
    let index = py
        .checked_mul(width)
        .and_then(|row| row.checked_add(px))
        .and_then(|pixel| pixel.checked_mul(4))
        .ok_or_else(|| "pixel index overflow".to_owned())?;
    let rgba = image.rgba();
    let chunk = rgba
        .get(index..index + 4)
        .ok_or_else(|| "pixel bytes missing".to_owned())?;
    Ok([chunk[0], chunk[1], chunk[2], chunk[3]])
}
