//! CSS `@keyframes` animations advance on the document timeline.
//!
//! Spec: CSS Animations 1 §4.9 — a running animation is timed by the document
//! timeline, so an offline snapshot paints what a browser shows after its
//! animation frames. Sampling every animation at the timeline origin left entry
//! animations at their first keyframe, which painted `opacity: 0` pages blank.

use ae_codec::Image;
use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The page: a 100x40 black block that fades in over one second.
const FADE_IN: &str = r#"<!doctype html>
<style>
html, body { margin: 0; padding: 0; background: #fff }
@keyframes fade { from { opacity: 0 } to { opacity: 1 } }
.a { width: 100px; height: 40px; background: #000; animation: fade 1000ms linear forwards }
</style>
<div class="a"></div>"#;

fn rgba_at(image: &Image, x: u32, y: u32) -> Result<[u8; 4], String> {
    let width = usize::try_from(image.width()).map_err(|_| "width overflow".to_owned())?;
    let index = usize::try_from(y)
        .ok()
        .and_then(|row| row.checked_mul(width))
        .and_then(|row| row.checked_add(usize::try_from(x).ok()?))
        .and_then(|pixel| pixel.checked_mul(4))
        .ok_or_else(|| format!("pixel {x},{y} index overflow"))?;
    let bytes = image
        .rgba()
        .get(index..index + 4)
        .ok_or_else(|| format!("pixel {x},{y} is outside the canvas"))?;
    Ok([bytes[0], bytes[1], bytes[2], bytes[3]])
}

#[test]
fn fade_in_paints_the_block_after_the_frame_pump() -> TestResult {
    let page = render_html(FADE_IN, &RenderOptions::new(160.0))?;
    let image = ae_codec::decode_png(&page.png)?;
    let mut painted = 0_usize;
    for y in 0..40 {
        for x in 0..100 {
            let [red, green, blue, _] = rgba_at(&image, x, y)?;
            if red < 255 || green < 255 || blue < 255 {
                painted += 1;
            }
        }
    }
    if painted != 4000 {
        return Err(format!("{painted} of 4000 block pixels are painted").into());
    }
    // 32 pumped frames at 60 Hz are ~533 ms of a 1000 ms fade, so the block
    // paints at ~53% opacity: neither the transparent start nor the opaque end.
    let [red, _, _, _] = rgba_at(&image, 50, 20)?;
    if red == 0 || red == 255 {
        return Err(format!("block center is {red}, expected an intermediate fade").into());
    }
    Ok(())
}
