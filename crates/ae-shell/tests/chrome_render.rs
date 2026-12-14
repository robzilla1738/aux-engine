//! The native window's chrome renders correctly through the engine pipeline.
//!
//! The chrome is an HTML document rasterized by `ae-shell-headless` and
//! composited above the page, so these checks can run without a window server.

use ae_codec::decode_png;
use ae_shell::window_chrome::{CHROME_HEIGHT, ChromeState, ChromeTab, chrome_html};
use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Raster {
    width: u32,
    pixels: Vec<u8>,
}

impl Raster {
    fn count(&self, rect: (u32, u32, u32, u32), color: [u8; 4]) -> usize {
        let (left, top, width, height) = rect;
        let mut total = 0;
        for y in top..top + height {
            for x in left..left + width {
                if self.pixel(x, y) == color {
                    total += 1;
                }
            }
        }
        total
    }

    fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let index = usize::try_from(y).unwrap_or(0) * usize::try_from(self.width).unwrap_or(0)
            + usize::try_from(x).unwrap_or(0);
        let start = index.saturating_mul(4);
        let chunk = self
            .pixels
            .get(start..start.saturating_add(4))
            .unwrap_or(&[0, 0, 0, 0]);
        [chunk[0], chunk[1], chunk[2], chunk[3]]
    }
}

fn render(state: &ChromeState) -> Result<Raster, Box<dyn std::error::Error>> {
    let html = chrome_html(state);
    let mut options = RenderOptions::new(state.width);
    options.viewport_height = CHROME_HEIGHT;
    options.canvas_covers_viewport = true;
    let page = render_html(&html, &options)?;
    assert_eq!(page.diagnostics.script_errors, 0);
    let image = decode_png(&page.png)?;
    Ok(Raster {
        width: image.width(),
        pixels: image.rgba().to_vec(),
    })
}

fn state(active: usize) -> ChromeState {
    ChromeState {
        width: 800.0,
        tabs: vec![
            ChromeTab {
                title: "First".to_owned(),
                has_error: false,
            },
            ChromeTab {
                title: "Second".to_owned(),
                has_error: false,
            },
        ],
        active,
        address: "https://example.com/".to_owned(),
        editing: false,
        status: String::new(),
        can_go_back: true,
        can_go_forward: false,
    }
}

#[test]
fn active_tab_address_bar_and_toolbar_paint() -> TestResult {
    let chrome = render(&state(0))?;
    assert_eq!((chrome.width, chrome.pixels.len()), (800, 800 * 74 * 4));
    let white = [255, 255, 255, 255];
    let strip = [0xf4, 0xf4, 0xf5, 255];
    // Tab 0 is active: most of its 174x26 pill is white. Tab 1 is transparent
    // over the page tint.
    assert!(
        chrome.count((10, 4, 160, 22), white) > 1_500,
        "the active tab is white"
    );
    assert!(
        chrome.count((190, 4, 160, 22), strip) > 1_500,
        "the inactive tab shows the page tint"
    );
    // The address bar spans the toolbar in white with dark URL glyphs inside.
    assert!(
        chrome.count((120, 40, 660, 26), white) > 8_000,
        "the address bar is white across its width"
    );
    assert!(
        (130..500).any(|x| (42..64).any(|y| chrome.pixel(x, y)[0] < 120)),
        "the URL text paints inside the address bar"
    );
    // The back/forward/reload buttons use the toolbar button grey.
    assert!(
        chrome.count((10, 41, 28, 28), [0xe9, 0xe9, 0xea, 255]) > 100,
        "the back button paints its capsule fill"
    );
    Ok(())
}

#[test]
fn switching_the_active_tab_moves_the_white_fill() -> TestResult {
    let first = render(&state(0))?;
    let second = render(&state(1))?;
    let white = [255, 255, 255, 255];
    assert!(first.count((10, 4, 160, 22), white) > 1_500);
    assert!(second.count((10, 4, 160, 22), white) < 500);
    assert!(second.count((190, 4, 160, 22), white) > 1_500);
    assert_ne!(first.pixels, second.pixels);
    Ok(())
}

#[test]
fn disabled_history_buttons_and_error_state_change_the_pixels() -> TestResult {
    let mut disabled = state(0);
    disabled.can_go_back = false;
    disabled.tabs[0].has_error = true;
    let base = render(&state(0))?;
    let changed = render(&disabled)?;
    assert_ne!(base.pixels, changed.pixels);
    Ok(())
}
