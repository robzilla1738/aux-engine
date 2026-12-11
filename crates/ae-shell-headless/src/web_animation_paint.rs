//! Pixel check that a paused `backgroundColor` animation copies through
//! `getComputedStyle` onto the same pixels as the equivalent `color-mix`.

use std::error::Error;

use ae_codec::decode_png;

use crate::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn Error>>;

fn pixel(rgba: &[u8], width: u32, x: u32, y: u32) -> Result<[u8; 4], String> {
    let x = usize::try_from(x).map_err(|_| "x overflow".to_owned())?;
    let y = usize::try_from(y).map_err(|_| "y overflow".to_owned())?;
    let width = usize::try_from(width).map_err(|_| "width overflow".to_owned())?;
    let index = y
        .checked_mul(width)
        .and_then(|row| row.checked_add(x))
        .and_then(|offset| offset.checked_mul(4))
        .ok_or_else(|| "pixel index overflow".to_owned())?;
    let bytes = rgba
        .get(index..index + 4)
        .ok_or_else(|| format!("pixel {x},{y} is outside the canvas"))?;
    Ok([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Rows in column `x` whose pixel is not the white canvas.
fn content_bands(rgba: &[u8], width: u32, height: u32, x: u32) -> Result<Vec<(u32, u32)>, String> {
    let mut bands = Vec::new();
    let mut start = None;
    for y in 0..height {
        let [red, green, blue, _] = pixel(rgba, width, x, y)?;
        let ink = red < 255 || green < 255 || blue < 255;
        match (ink, start) {
            (true, None) => start = Some(y),
            (false, Some(band)) => {
                bands.push((band, y));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(band) = start {
        bands.push((band, height));
    }
    Ok(bands)
}

#[test]
fn paused_background_animation_matches_color_mix_pixels() -> TestResult {
    let html = r#"<!doctype html>
<style>
html, body { margin: 0; padding: 0; }
.bar { width: 40px; height: 20px; margin: 0 0 4px 0; display: block; }
</style>
<div class="bar" id="mix" style="background-color: color-mix(in srgb, blue, red)"></div>
<div class="bar" id="half"></div>
<div class="bar" id="blue" style="background-color: blue"></div>
<div class="bar" id="from"></div>
<div class="bar" id="red" style="background-color: red"></div>
<div class="bar" id="to"></div>
<div class="bar" id="cc" style="background-color: color-mix(in srgb, red, white)"></div>
<div class="bar" id="ccout"></div>
<div class="bar" id="blackmix" style="background-color: color-mix(in srgb, black, white)"></div>
<div class="bar" id="ccblack"></div>
<script>
function paint(target, from, to, progress, color) {
  const ref = document.createElement('div');
  if (color) ref.style.color = color;
  const anim = ref.animate({ backgroundColor: [from, to] }, { duration: 1000 });
  anim.pause();
  anim.currentTime = progress * 1000;
  document.getElementById(target).style.backgroundColor = getComputedStyle(ref).backgroundColor;
}
paint('half', 'blue', 'red', 0.5);
paint('from', 'blue', 'red', 0);
paint('to', 'blue', 'red', 1);
paint('ccout', 'currentColor', 'white', 0.5, 'red');
paint('ccblack', 'currentColor', 'white', 0.5);
</script>"#;
    let page = render_html(html, &RenderOptions::new(80.0))?;
    if page.diagnostics.script_errors != 0 {
        return Err(format!(
            "script errors: {} (executed {})",
            page.diagnostics.script_errors, page.diagnostics.scripts_executed
        )
        .into());
    }
    let image = decode_png(&page.png)?;
    let bands = content_bands(image.rgba(), image.width(), image.height(), 10)?;
    if bands.len() != 10 {
        return Err(format!("expected 10 bars, saw {} ({bands:?})", bands.len()).into());
    }
    let center = |band: (u32, u32)| -> Result<[u8; 4], String> {
        let mid = band.0 + (band.1 - band.0) / 2;
        pixel(image.rgba(), image.width(), 10, mid)
    };
    let pairs = [(0, 1), (2, 3), (4, 5), (6, 7), (8, 9)];
    for (left, right) in pairs {
        let a = center(bands[left])?;
        let b = center(bands[right])?;
        if a != b {
            return Err(format!("bar {left} {a:?} != bar {right} {b:?}").into());
        }
    }
    let blue = center(bands[2])?;
    let red = center(bands[4])?;
    if blue == red {
        return Err(format!("blue and red collapsed to {blue:?}").into());
    }
    Ok(())
}
