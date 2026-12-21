//! A budgeted render must let a post-load hydration task finish when its DOM
//! mutations stay scoped to the changed subtrees.
//!
//! Spec: WHATWG HTML §4.13.7 (custom element reactions) and §8.1.7.2 (tasks).

use std::time::Duration;

use ae_codec::decode_png;
use ae_shell_headless::render::{RenderOptions, render_html};

const FIXTURE: &str = include_str!("pages/hydration-custom-elements.html");

#[test]
fn budgeted_hydration_mutations_complete_without_rescanning_the_document()
-> Result<(), Box<dyn std::error::Error>> {
    let mut options = RenderOptions::new(320.0);
    options.viewport_height = 800.0;
    options.animation_pump_budget = Some(Duration::from_secs(2));
    let page = render_html(FIXTURE, &options)?;
    assert!(
        page.console_messages
            .iter()
            .any(|line| line.ends_with("HYDRATED")),
        "hydration task did not finish: {:?}",
        page.console_messages
    );
    let image = decode_png(&page.png)?;
    assert_eq!(image.width(), 320);
    assert!(image.height() >= 800);
    let pixel = image
        .rgba()
        .get((10 * 320 + 10) * 4..(10 * 320 + 10) * 4 + 4);
    let pixel = pixel.ok_or("row pixel missing")?;
    assert!(
        pixel[1] > 150 && pixel[0] < 80 && pixel[2] < 80,
        "hydrated rows must replace the red skeleton, got {pixel:?}"
    );
    Ok(())
}
