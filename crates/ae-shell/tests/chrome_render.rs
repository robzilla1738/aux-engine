//! The native window's chrome renders cleanly in light mode, dark mode, and
//! 2x Retina through the engine pipeline + vector icon overlay.

use ae_codec::decode_png;
use ae_raster::Image;
use ae_shell::window_chrome::{
    CHROME_HEIGHT, CHROME_HEIGHT_PX, ChromeState, ChromeTab, ThemeMode, chrome_html,
    chrome_html_scaled, paint_chrome_overlays,
};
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

fn render_scaled(state: &ChromeState, dpr: f64) -> Result<Raster, Box<dyn std::error::Error>> {
    let html = chrome_html_scaled(state, dpr);
    let mut options = RenderOptions::new(state.width * dpr);
    options.viewport_height = state.total_height() * dpr;
    options.canvas_covers_viewport = true;
    let page = render_html(&html, &options)?;
    assert_eq!(page.diagnostics.script_errors, 0);
    let decoded = decode_png(&page.png)?;
    let mut img = Image::new(decoded.width(), decoded.height(), decoded.rgba().to_vec())?;
    paint_chrome_overlays(&mut img, state, dpr);
    Ok(Raster {
        width: img.width,
        pixels: img.pixels,
    })
}

fn state(active: usize) -> ChromeState {
    ChromeState {
        width: 960.0,
        tabs: vec![ChromeTab::simple("First"), ChromeTab::simple("Second")],
        active,
        address: "https://example.com/".to_owned(),
        can_go_back: true,
        can_go_forward: false,
        ..ChromeState::default()
    }
}

#[test]
fn active_tab_address_bar_and_toolbar_paint() -> TestResult {
    let chrome = render_scaled(&state(0), 1.0)?;
    assert_eq!(
        (chrome.width, chrome.pixels.len()),
        (960, 960 * (CHROME_HEIGHT_PX as usize) * 4)
    );
    let white = [255, 255, 255, 255];
    let strip = [0xeb, 0xeb, 0xf0, 255];
    // Tab 0 (starting at traffic-light inset x=78) is active white.
    assert!(
        chrome.count((84, 8, 170, 22), white) > 1_500,
        "the active tab is white"
    );
    // Tab 1 (right of tab 0) is transparent over the strip tint.
    assert!(
        chrome.count((284, 8, 170, 22), strip) > 1_500,
        "the inactive tab shows the strip tint"
    );
    // Omnibox spans toolbar in white with dark URL glyphs inside.
    assert!(
        chrome.count((130, 46, 760, 22), white) > 8_000,
        "the address bar is white across its width"
    );
    assert!(
        (140..500).any(|x| (46..68).any(|y| chrome.pixel(x, y)[0] < 120)),
        "the URL text paints inside the address bar"
    );
    // Vector back arrow draws dark ink in the back button region.
    assert!(
        (16..36).any(|x| (48..68).any(|y| chrome.pixel(x, y)[0] < 80)),
        "back vector icon paints inside back button"
    );
    Ok(())
}

#[test]
fn switching_the_active_tab_and_dark_theme_change_pixels() -> TestResult {
    let first = render_scaled(&state(0), 1.0)?;
    let second = render_scaled(&state(1), 1.0)?;
    assert_ne!(first.pixels, second.pixels);

    let mut dark_state = state(0);
    dark_state.theme = ThemeMode::Dark;
    let dark = render_scaled(&dark_state, 2.0)?;
    assert_eq!(
        (dark.width, dark.pixels.len()),
        (1920, 1920 * ((CHROME_HEIGHT_PX as usize) * 2) * 4)
    );
    // Dark strip background is #1c1c1f.
    assert!(dark.count((10, 10, 40, 20), [0x1c, 0x1c, 0x1f, 255]) > 400);
    // Sanity check legacy 1x chrome_html wrapper still works.
    assert!((CHROME_HEIGHT - f64::from(CHROME_HEIGHT_PX)).abs() < f64::EPSILON);
    assert!(chrome_html(&state(0)).contains("https://"));
    Ok(())
}
